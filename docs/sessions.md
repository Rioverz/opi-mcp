# Sessions and dropped connections

How the server picks a session when a call leaves `session_id` out, what it does when its connection to opi-hub drops,
and what each tool does when the MCP client cancels its call. Read this page when an agent works with more than one
probe or with a hub that restarts, or when you write a client or tune its request time limits.

## Contents

- [Picking a session](#picking-a-session)
- [A dropped connection](#a-dropped-connection)
- [Cancelling a call](#cancelling-a-call)

## Picking a session

A tool that takes `session_id` may leave it out, except `opi_session_acquire` and `opi_session_detach`; the
server then picks the session, in this order:

1. the session this server holds, if it holds one (no hub call);
2. else the one session the hub lists that is not detached; a changing tool counts only one that no
   one controls, and takes control of it first, as `opi_session_acquire` does;
3. else the one free probe (no `session_id`, `attaching` false, `access` `allowed` or `not_checked`): the
   server attaches to it with no target, so the hub identifies the target. A changing tool attaches with control, as
   `opi_session_attach` does; a read-only tool attaches only to watch and takes no control.
   `opi_semihosting_read` stops before this step: it is refused with a pointer to `opi_session_attach`
   with `semihosting` true, since a session made here could never serve it.

A changing tool stops before step 2 while another client controls a session the hub lists that is not
detached. It is refused with the choice, which lists the controlled sessions, the open ones no one controls and
every listed probe, and it takes, acquires or attaches to nothing, even when one session or one probe is
free, since the person may mean the other board. A read-only tool does not stop.

Several at a step, or none at the last, is a choice: the call is refused with nothing changed, a
`message` saying what was found and the argument to give, `argument` and `candidates` (a session's
`session_id`, `probe`, `target` and `controller`, the controller's client name; a probe's `selector`,
`serial`, `session_id`, `attaching` and `access`). `opi_session_attach` with no `probe` takes the one free probe the
same way and names `probe` when there is a choice. A call that names `session_id` or `probe` makes no
pick and sends no list. The pick never takes a session another client controls, nor one this server
held before a drop.

A read-only tool's watch attach leaves an open session with no controller, and its probe in use: a later
changing call takes control of it, and another client's attach with control is refused for the probe; that
client takes the session with `opi_session_acquire` instead. A read-only tool on a session whose control
another client took keeps reading as an observer; only a changing call is refused, and so is a load of
`opi_debug_stack_trace` with `elf`. A refusal on a
session this server held saying it is gone, detached or another's carries a `note`, and the next call
without `session_id` picks again. A refused implicit attach keeps the hub's refusal and adds a `note`
naming `opi_session_attach` with `probe` and `target`.

## A dropped connection

Control of a session belongs to a connection. When the connection drops, the hub releases its control;
it does not detach the session. The server then:

- sends a read (the read-only tools) once more on a new connection, but not the debug info load of
  `opi_debug_stack_trace` with `elf`, which is a change; `opi_debug_wait_halt`,
  `opi_debug_run_until`, `opi_debug_run_to` and `opi_debug_run_to_text` do so for each status poll or word read
  in flight, within the same end of their reads, and `opi_rtt_read`, `opi_debug_run_to_text` and `opi_flash_and_run`
  (after its flash) send an RTT read
  once more on a new reader connection, subscribed again first, with the same control block, from the
  same cursor;
- never sends anything else again, since it may have reached the hub, a flash of `opi_flash_and_run`
  included: the call's error says the connection was lost;
- never takes control back by itself: `opi_session_acquire` takes a session's control back if no one else
  holds it; a changing call with no `session_id` picks such a session but does not take control of it,
  so the hub runs that one change without a controller;
- on the new connection asks `hub.status` before it subscribes, and counts in `opi_events_read`'s `lost` the
  events missed while it was down when it is the same hub process (same `pid`, started within 1 s of the
  last); otherwise it sets `lost_unknown`;
- treats a hub stop (the hub sends `hub.stopping`, then closes) as no drop: nothing is sent again, since the
  hub said it is going; the call's error names the stop's cause, and the next call connects again.

## Cancelling a call

What each tool does when the MCP client cancels its call, and how a read that was dropped still affects later calls.

A cancelled `opi_debug_wait_halt`, `opi_debug_run_until` or `opi_debug_run_to` stops before its next opi-hub call or
during its sleep and sends nothing more; a hub change in flight completes, a read in flight completes or is dropped when
its reads end; the pc read at a `opi_debug_run_to` stop ends at the cancel. The core and any breakpoint are left as they
are. A cancelled `opi_rtt_read` stops at once and closes its reader connection: the client gets no answer, as for any
cancelled request, and the next call connects again. One still waiting for its turn sends nothing and closes nothing. A
cancelled `opi_debug_run_to_text` sends nothing more and keeps its idle reader connection; the connection is closed when
the cancel cuts a read or the block lookup in flight. A run or a halt in flight completes, and a cancel after the match
and before the halt sends no halt. A cancelled `opi_flash_and_run` lets a flash in flight complete, then stops as
`opi_debug_run_to_text` does. Before its flash, its session pick (with no `session_id`), its guard's status read and,
with `accept_failed_checks`, the guard's probe list read end as `opi_debug_wait_halt`'s status reads do and hear a
cancel: a cut answers the timeout error (with a note when the pick waited for another call's pick), and a cancel there,
or in the hub connect before the flash, stops the call. Either way nothing is flashed; an attach or acquire in flight
completes, and none is sent after a cancel. The session pick of `opi_debug_wait_halt`, `opi_debug_run_until`,
`opi_debug_run_to`, `opi_rtt_read` and `opi_debug_run_to_text` ends and hears a cancel the same way, and a cancelled
pick sends nothing more. Every other tool that picks a session or checks a change, and `opi_session_acquire` and
`opi_session_detach`, hears a cancel in its session pick (with no `session_id`), in `opi_session_attach`'s probe list
read (with no `probe`), in the status read (and, with `accept_failed_checks`, the probe list read) before a
`opi_flash_program` or `opi_flash_verify`, or the status read before a `opi_memory_write` or `opi_debug_reset`, and in
the hub connect before its change, and then sends no change. `opi_debug_stack_trace` with `elf` also hears it once the ELF is sent, drops
the sent ELF and loads nothing. An attach, acquire or change in flight completes. Of these waits this server limits only
the subscribe on a new connection, to about 22 s. opi-client ends the connect: up to 5 s for TCP, 2 s for TLS and the
upgrade on each of at most two tries, and up to 22 s for the hub's first answer; the status then takes up to 22 s, or the
limit the hub names. A call that waits behind the connect of another call can take longer. These hub reads also hear
a cancel and end the call there: those of `opi_hub_status`,
`opi_probe_list`, `opi_session_list`, `opi_target_list`, `opi_register_read`, `opi_memory_read` and
`opi_debug_stop_reason`, `opi_events_read`'s connect, the pc read that ends `opi_debug_run_to`, `opi_debug_run_to_text`
and `opi_flash_and_run` with `text`, and the probe list read behind the receipt a refused check offers; when that read
is cancelled, the refusal offers no receipt.

### Dropped reads

A dropped read that was sent, cancelled or not, is still answered by the hub later; the probe list, session list
and register list reads have no time limit of their own. Until then the hub client keeps it ahead of later calls
on the server's shared hub connection, and a later call's own hub client time limit starts only once it ends, unless
the hub takes a start deadline for that call: a call can wait the time limits of the dropped reads ahead of it. Their replies are never blocked.

## See also

[errors.md](errors.md), [tools.md](tools.md).
