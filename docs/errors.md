# Errors

How a failed tool call looks and what an agent should do next. Read this page when you handle `isError` results.

## Contents

- [Failure results](#failure-results)
- [Checks the server makes](#checks-the-server-makes)
- [Failures of the server itself](#failures-of-the-server-itself)
- [One changing call per session](#one-changing-call-per-session)
- [note and next_step](#note-and-next_step)
- [Refused target checks and partly written flashes](#refused-target-checks-and-partly-written-flashes)

## Failure results

A failed tool is an error result (`isError: true`) whose `structuredContent` is a JSON object and whose
text is the same JSON. An opi-hub refusal keeps the hub's `code`, `message` and `data` as sent and adds
the error view: `reason`, `action`,
`target_state_uncertain` and `origin`, taken from `data`, null when absent or unreadable. The hub's detail text, when it sent one, is
in `data.detail` and is not repeated at the top level; `data` itself can be null. The hub's error table lists each reason's `data` members. A hub error whose
`data` is not an object, or whose `action` or `target_state_uncertain` is absent or unreadable, reads `action` `stop` with
`target_state_uncertain` true; an action word this server does not know reads `stop`, the word kept in
`data`. A flash whose readback differs, or whose outcome this server does not know, is an error result
with a `message` and the hub's result in `result`. A bad argument is an error result naming it, and
nothing is sent to the hub.

## Checks the server makes

An argument a tool does not take is refused the same way. The server checks the address shapes, that `opi_target_list`'s
`limit` is 1 to 200, that `opi_debug_wait_halt`'s, `opi_debug_run_until`'s, `opi_debug_run_to`'s,
`opi_debug_run_to_text`'s, `opi_flash_and_run`'s and `opi_rtt_read`'s `timeout_ms` is 1 to 60,000, that
`opi_rtt_read`'s, `opi_debug_run_to_text`'s and `opi_flash_and_run`'s `max_bytes` is 1 to 65,536, that `opi_rtt_read`'s
and `opi_flash_and_run`'s `idle_ms` is 1 to its `timeout_ms`, that `opi_debug_run_to_text`'s and `opi_flash_and_run`'s
`text` is 1 to 256 bytes, that `opi_flash_and_run` takes `idle_ms` or `text`, not both, and `halt` only with `text`, and
that `until.at_least` fits in `until.width` bits.

## Failures of the server itself

A failure of this server's own has the same view, with `reason` and `origin` null:

| failure | `action` | `target_state_uncertain` |
|---|---|---|
| bad argument, or no single session or probe to pick; nothing changed | `fix_request` | false |
| cannot connect to the hub, or it completes no TLS handshake | `fix_setup` | false |
| a tool `--read-only` hides, nothing sent | `fix_setup` | false |
| read timed out, the connection of an RTT or semihosting read lost, or the hub stopped during a read | `retry_later` | false |
| any other lost connection, hub stopped during a change, flash outcome unknown, hub reply that does not read | `check_target` | true |
| flash readback differs | `check_target` | false |
| the hub did not accept the key from its run directory | `retry_later` | false |
| `busy`: another changing call of this server runs on the session, nothing sent; the message names it, call again when it has answered | `retry_later` | false |
| `reflashed`: a flash by any client, or lost hub events that may hide one, came since the session's last debug info load, so `opi_debug_stack_trace` gives no stack until a load by any client | `fix_request` | false |
| `outcome_uncertain`: a change on the session ended with its outcome unknown; no further change to the target is sent on it until `opi_debug_stop_reason`, `opi_memory_read` or `opi_register_read` answers on it | `check_target` | true |
| any other key refusal: the key file or its folder cannot be read or is not safe, the URL is not the hub, the hub did not accept the key from `OPI_HUB_KEY_FILE`, or its saved pin, the pin store or the trusted certificate does not fit | `fix_setup` | false |
| any other client error, not a key refusal | `stop` | true |

When `opi_debug_run_to_text` has already run the target and has no text to answer with, a failure that would say
`retry`, `retry_later` or `fix_request` says `check_target`, so that a second call does not run the target on past a
stop. When the session is gone the action stays. The message still names the cause, and `target_state_uncertain` is as
that failure has it. `next_step` is always there, and there is no note that the next call without `session_id` picks
again. When the session is gone, no opi-hub is running or opi-hub has stopped, `next_step` says how to attach again,
then to read the target with `opi_debug_stop_reason`.

## One changing call per session

This server runs one changing call per session at a time: a second one, from any tool, is refused `busy`
before it reaches the hub; reads are not held back, except `opi_debug_stack_trace` with `elf`, whose load is a
change. A long wait (`opi_debug_run_until`, `opi_debug_run_to`,
`opi_debug_run_to_text`, up to 60 s) holds its session to its end; a cancel frees it once the call has ended. A
change whose outcome is unknown blocks the next change of the target until a read of its state answers;
`opi_session_acquire`, `opi_session_detach` and `opi_session_attach` still run.

## note and next_step

A `note` takes the place of `next_step` on some failures (both only after a finished flash, below, or after a run, above), among them: a refusal of a session this
server took control of before a lost connection, a refusal of a session this server no longer holds (the
next call without `session_id` picks again), and a refused attach of a call that named no session, when its
reason is `not_detected`. Each
keeps the refusal's view. A call whose hub reply does not read is not sent again and the connection stays;
the message names the method.

Every other error result has `next_step`, one line naming what to do next, mostly by `action`, or by
the refusal's reason where the table names one, whatever its `action`, except after such a run (above):

| `action` | `next_step`, in short |
|---|---|
| `retry` | call the same tool again |
| `retry_later` | call the same tool again in a moment; `probe_releasing`: the last session's worker on this probe is still stopping, call the same tool again in a few seconds |
| `check_target` | `opi_debug_stop_reason` reads the target's state before the next change |
| `acquire_control` | `opi_session_acquire` acquires control; `opi_session_list` shows who holds it |
| `reattach` | `opi_session_attach`, or a call without `session_id` |
| `replug_probe` | a person replugs the probe, `opi_probe_list` shows it, then `opi_session_attach` |
| `fix_request` | change the call as the message says; `unknown_session`: call the same tool again without `session_id` (a new session is fine), or one from `opi_session_list` if it needs one; ask first only before a write, flash or reset; `probe_in_session`: `opi_session_list` shows the session, `opi_session_acquire` takes control; `breakpoint_not_set`: nothing was cleared, `opi_breakpoint_set` makes one; `rtt_channel_missing`: call again with a channel the firmware has; `rtt_not_subscribed`: call the same tool again; `core_not_halted` from `opi_register_read` or a step: `opi_debug_halt`, then call again; `no_debug_info` from `opi_debug_stack_trace`: call it again with `elf`, the ELF you flashed; semihosting off for the session: `opi_session_detach` (this ends the session for every client), then `opi_session_attach` with `semihosting` true, then `opi_debug_reset` |
| `fix_setup` | a person changes the hub's or this server's setup; `busy_device`: a person closes the other program that has the probe open, or gives this user access to it (`opi doctor` shows missing access on Linux, not the other program), then call the same tool again |
| `confirm` | a person starts this server with `--accept-failed-checks` for this probe and chip, or fixes the target |
| `stop` | a person reads the message before more calls |

A failure of `opi_flash_and_run` after its flash finished always has `next_step`, whatever the `action`. It says that the
image was written, then gives the step of the `action` and `opi_rtt_read`. It never says to call the tool again, since
that would flash again: where the action's step does, `opi_rtt_read` goes on, with `control_block` when the search of RAM
for the RTT block used the time. For `check_target`, `opi_debug_stop_reason` comes first, and for `stop` a person reads
the message before more calls. When the session is gone or the hub stopped, `opi_session_attach` comes first, and when no opi-hub is
running a person starts one before that. When the failure came after the text was seen, the step is for the core instead:
`opi_debug_stop_reason` when the call halted it, `opi_debug_halt` when the hub refused the halt, after the step
the refusal needs.

## Refused target checks and partly written flashes

A refusal of a failed target check also has `board`. When an `--accept-failed-checks` pair counts for the
session, it has `accept_failed_checks` too, the receipt to send back as that argument, and `next_step` says to
call the same tool again with it. When a pair's probe name matches more than one connected probe, `probe_clash`
lists their selectors and no receipt is offered.

When the hub's `data.next_step` is `flash.program` (a method name of the hub, kept in `data`), the flash
may be partly written and `next_step` adds that `opi_flash_program` runs again after it. On a lost or stopped
change `next_step` comes first (read the target's state), then what `message` says after it.

## See also

[tools.md](tools.md), [sessions.md](sessions.md), [running.md](running.md) for `--accept-failed-checks`.
