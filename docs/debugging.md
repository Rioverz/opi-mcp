# Halting, waiting and running to a point

The tools that watch a target stop, and the ones that run it to a place: `opi_breakpoint_set`, `opi_breakpoint_clear`,
`opi_debug_wait_halt`, `opi_debug_stop_reason`, `opi_debug_stack_trace`, `opi_debug_run_until` and `opi_debug_run_to`.
Read this page for their exact timing and what they leave behind. RTT text waits are on [rtt.md](rtt.md).

## Contents

- [Breakpoints](#breakpoints)
- [opi_debug_wait_halt](#opi_debug_wait_halt)
- [opi_debug_stop_reason](#opi_debug_stop_reason)
- [opi_debug_stack_trace](#opi_debug_stack_trace)
- [opi_debug_run_until](#opi_debug_run_until)
- [opi_debug_run_to](#opi_debug_run_to)

## Breakpoints

`opi_breakpoint_set` sets a hardware breakpoint; `opi_breakpoint_clear` clears one.

After opi-hub loses the link to a probe, or has to replace its worker for another reason, it attaches to the target
again by itself. If that works, the session goes on, but its breakpoints are gone: set them again. If it fails, the
session is detached: call `opi_session_attach`.

## opi_debug_wait_halt

`opi_debug_wait_halt` asks opi-hub for the session's status every 100 ms until the run state is not `running`,
`unknown` (opi-hub has not read it yet) or `recovering`, or `timeout_ms` has passed. The 100 ms is the same value as
the hub's poll; it is not measured in opi-mcp. It returns `halted` (true when
the run state is `halted`) and the last `status`, with its `stop_reason`. A timeout, a locked-up core or a
detached session returns `halted` false. `halted` is null when the core's state is not known: `unknown`, or a run state
this build does not know. None of them is an error. The longest wait, 60,000 ms, is a chosen bound. Every status read ends by `timeout_ms`, but gets at
least 1 s from when the hub connection is up, so a short wait still hears a working hub. The reads and
waits of the session pick of a call with no `session_id` are in that window, and one not ended by then
answers the timeout error. A call with no connection connects first, outside that window: up to 5 s for
TCP, 2 s for TLS and the upgrade on each of at most two tries, up to 22 s for the hub's first answer, then up to
22 s each for the status and the subscribe.
A read still unanswered then is dropped, not completed: with a status in hand the call returns that status,
with `halted` as above; with none it returns an error that names `timeout_ms`. With a `timeout_ms` of 1000 or more, the last status is read at most one poll before the end, so
a halt in the last 100 ms can read as a timeout.

## opi_debug_stop_reason

`opi_debug_stop_reason` answers "where did it stop" in one call and never halts or runs the target. It reads
the session status; when the run state is `halted` it reads `pc` by its role name and returns `halted`,
`stop_reason`, `pc` (0x hex) and a one-line `summary`, such as `halted (breakpoint) at 0x08000274 in
main+0x14`. With `elf` (the ELF you flashed) it adds `function`, the function symbol holding the pc, and
`offset` into it, or `function` null when none holds it; when several function names share the range,
as startup handler aliases do, `function` is the first by name and `aliases` lists the others. With
`registers` true it adds `registers`, every core register the hub lists, name to 0x hex, leaving out
those the core cannot read. Any other run state reads no register: `halted` is false, or null when the core's state is not known, and `summary`
names the state and the next step (`opi_debug_halt` when running, `opi_session_attach` when detached, call again when
recovering). When locked up the step is `opi_debug_halt`, then `opi_debug_stack_trace`; if that has no frames, call
this tool with `registers` true. The ELF is read and checked before anything is sent to the hub.

## opi_debug_stack_trace

`opi_debug_stack_trace` returns the call stack of a halted core, innermost frame first, and never halts or runs the
target. Each frame has `function`, `pc` (0x hex), `inlined` (inlined into the frame after it) and, when the debug info
knows it, `location` with `file`, `line` and `column`. It gives no variables. `truncated` is true when the walk reached
`max_frames` (also when the stack is exactly that deep) or the reply had no room for more.

A walk can stop early, for example on a frame the debug engine cannot unwind. The engine then puts its error text in a
function name: ` : ERROR : ` or ` : ERROR: ` after the name, ` (unwinding stopped due to an error)` at its end, or a
last frame named `UNWIND: ...`. `ended_on_error` is true when any frame's function carries one of these, so the stack
may be missing its callers; `truncated` stays about the limit. `ended_on_error` false does not prove the stack is
whole: the engine also stops with no text, for example on a frame it has already seen or one it cannot read, and
opi-hub cuts a function name over 1 KiB at its end, which can drop the text. A frame with no function in the debug
info is named `<unknown function @ 0x...>`.

The hub needs the ELF's debug info for the session. Pass `elf`, the ELF you flashed: opi-mcp reads it inside the
`--allow-read` folders, sends it to opi-hub in pieces, loads it and answers `loaded` true. Every call with `elf` loads
it again; a call without `elf` walks with the debug info the session has (`loaded` false). The load takes no control:
the hub runs it when no client holds control, and refuses it while another client does. A restarted worker has no
debug info, and the walk then says to pass `elf`.

Pass `elf` after every flash. The hub keeps the old debug info over a flash. opi-mcp follows the hub's events: once any
client's flash starts (`opi_flash_program`, `opi_flash_and_run`, opi-cli or a GDB load), a call without `elf` is refused
until a good debug info load by any client. A flash the hub refused before it started changes nothing and is not
counted. When events are lost, after an event overflow or a lost connection to the hub, every session counts as flashed
until its next load. The check runs again after the walk, so a walk sent again after a drop gives no stack, with or
without `elf`. Some changes are not seen, and then a stale ELF gives a wrong stack with no error:

- a flash before this server's first connection to the hub, which comes at its first tool call (also after a restart
  of opi-mcp): pass `elf` if the image may have changed;
- code changed with `debug.write_memory`, such as `opi_memory_write` into RAM code.

With `--read-only` this server loads no ELF. When the session has no debug info, or a flash came after the last load,
the `next_step` says a client that may load must load it (`opi stack --elf`, or this tool on a server without
`--read-only`); then call again without `elf`.

```json
{"frames": [{"function": "chain_leaf", "pc": "0x08000274", "inlined": false,
  "location": {"file": "src/main.c", "line": 42, "column": 5}},
  {"function": "main", "pc": "0x080002a0", "inlined": false}], "truncated": false, "ended_on_error": false,
  "loaded": true}
```

A session with no debug info gets `next_step` "call this tool again with elf". A running core gets the halt step, as
`opi_register_read` does; a call with `elf` sends and loads the ELF first.

## opi_debug_run_until

`opi_debug_run_until` runs the target until the word at `until.address` is `until.at_least` or more,
compared unsigned and read little-endian at `until.width` bits (8, 16 or 32; 32 when left out). A
counter that wraps past its width is not handled. It works in three phases:

- start: one status read. A halted core whose word is already there ends the call with `overshot`
  true and nothing sent; one short of it goes straight to the fine phase; otherwise one run. A running
  core is not sent a run. A recovering core, or one in state `unknown`, is waited out with no run sent and no
  word read until its state is there; any other run state ends the call;
- coarse: with no breakpoint set, it reads the status and the word every 100 ms and estimates the
  rate from the last two reads. It halts the core when the word is close to the value (1 short, before a
  rate is known): within one poll plus its two reads at that rate, as measured in this call, and at least
  200 ms. A word already there at that halt ends the call with `overshot` true; a halt it did not ask for
  ends the call;
- fine: it sets a hardware breakpoint at `address`, then runs, waits for the halt (polling at once,
  then every 100 ms) and reads the word, until the word is there. A halt at any breakpoint counts as a
  hit; a halt for another reason ends the call.

It returns `met`, `overshot`, `hits`, `word` (the last value read, in hex at the width), `halted`
and the last `status`. A timeout returns `met` false; the core can be running or halted then, `halted` says which it was at the last read, or null when the core's state is not known. Its status and word
reads end as `opi_debug_wait_halt`'s do (by `timeout_ms`, at least 1 s). A start status still unanswered then
is the same timeout error. A later dropped read returns `met` false with the last word read, and the call reads
the status once more for its answer, after it cleared its breakpoint; that read gets 1 s of its own. When it
fails, `status` and `halted` are null: the state is not known (`opi_debug_stop_reason` reads it again). A run, halt or
breakpoint change is never dropped, so the call can end
up to two hub call time limits after the end of its reads (`timeout_ms`, at least 1 s). The breakpoint
the fine phase set is cleared when the call ends, also one the agent had set at that address before;
after a hub failure while the connection is up, one clear is tried; it is left when the call is
cancelled or the hub connection is lost (`opi_breakpoint_clear` removes it). When opi-hub refuses the
breakpoint, a core that was running or in state `unknown` before the call halted it is run again, unless that halt
found it at a breakpoint; any other is left halted. The error's
`message` then says what one more status read shows (`target halted`, `target running`, or `target state not known`
when that read fails), after `this call ran the target` when it had run a halted one; its `next_step` is the one of the refusal, unless a read of the target must come first.
When the connection is lost or the effect of the refused change is not known, nothing more is sent. An error
after the call ran or halted the core says the state it read then, or that it is not known; that read can add up
to 1 s.
When the call halts the target and finds it stopped at a breakpoint, it goes on: a breakpoint, including a BKPT
instruction in the firmware (as asserts and panic handlers use), hit in that short gap is run past, and with
semihosting on, a semihosting call is answered when the call runs the target, except an exit the hub has not
served yet: the call runs past it and no `semihosting_exit` is reported. Once the call has run the target from
there, its answer or error says `the call's halt found the target at a breakpoint or a semihosting call and ran it on`.
When the breakpoint is refused there, nothing is run, and the error names that stop. Any other stop ends the call
there, and the answer says whether the call had run the target, unless a later read fails. `summary` is only in the
answers that say one of these. It tells what that halt found and what the call did; `halted` and `status` are the
last read, and null when it failed.
The status read after that halt gets at least 1 s from the halt. When it fails, the call ends with an
error, nothing is set or run, and the next change waits for a read of the target's state.
The 100 ms poll, also used by `opi_debug_run_to` and `opi_debug_run_to_text`, is the
same value as the hub's poll; it is not measured in opi-mcp. The coarse phase's least lead
of 200 ms is a chosen value. When the lead was always 200 ms, it was checked on one ST-LINK board (3 runs,
no overshoot). The longer lead of a slow link has not been checked on a board.

## opi_debug_run_to

`opi_debug_run_to` runs the target to a function or an instruction address in one call and says where it
stopped. Give `symbol`, a function name looked up in `elf` (the ELF you flashed), or `address`, not both;
a name with no function symbol, or one at two addresses (two static functions of the same name), is a
bad argument; for a name at two addresses it names the addresses to pass instead. The ELF and the name are checked before anything
is sent to the hub. The call reads the status once: a halted core goes on; one that is running or
in state `unknown` is halted first; any other run state returns that state's `opi_debug_stop_reason` reply with
`reached` false and nothing sent. It then sets a hardware breakpoint at the address, runs, polls the status every 100 ms
until the core stops or `timeout_ms` ends, and clears the breakpoint, also one the agent had set at that
address before. A core already halted at the address goes round once. A halt returns `reached` (the pc
is the address) and the `opi_debug_stop_reason` fields for it, with `function` and `offset` when `elf` is
given. An odd address counts as reached at the even pc below it (an Arm Thumb address, as `nm`
prints it). A timeout returns `halted` false, or null when the core's state is not known, `reached` false and
a `summary` naming the next step; unless `halted` is null, the target was running at the last read. It can reach the breakpoint just before that is cleared, so read the state
before you resume it. When a status read after the run is cut, the call reads the status once more after the
clear, with 1 s of its own; if that fails too, `halted` is null: the state is not known. When `timeout_ms`
ends before the run, nothing is run and the target is left halted; the call halts a running target first.
Its status reads end as `opi_debug_wait_halt`'s do; a set, run, halt or clear is never dropped. After a hub
failure while the connection is up, one clear is tried; a clear the hub refuses at the end adds
`breakpoint at <address> may remain: opi_breakpoint_clear` to the summary; the breakpoint is left when the
call is cancelled or the hub connection is lost. A refused breakpoint is handled as in
[opi_debug_run_until](#opi_debug_run_until): a core that was running is run again, unless the call's halt found it
at a breakpoint, and the `message` says the state read after it. A stop that the call's own halt finds is handled as there too; the answer has it in `summary`.

## See also

[tools.md](tools.md), [cancelling a call](sessions.md#cancelling-a-call), [rtt.md](rtt.md).
