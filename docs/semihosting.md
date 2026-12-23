# Semihosting with opi-mcp

`opi_semihosting_read` reads what the firmware writes to its semihosting console (`printf` through ARM semihosting)
and the exit it asks for with `SYS_EXIT`. An agent can flash a semihosting test firmware and judge it by its exit.
Semihosting builds are for debug sessions only: without a debugger, such a firmware stops at its first semihosting
call.

```
opi_session_attach      {"semihosting": true}
opi_flash_program       {"path": "app.elf", "format": "elf"}
opi_semihosting_read    {"timeout_ms": 10000}
-> {"text": "test 1 ok\ntest 2 ok\n", "stream": "stdout", "next": 20, "lost": 0, "unsupported": 0,
    "exit": {"success": true}, "stopped": "timeout"}
```

The flash resets the core and starts the run, so read next. A run sent before the exit is read erases it.

## Attach with the console on
`opi_session_attach` with `semihosting` true opens a session whose firmware's console calls opi-hub answers while the
core runs. A probe's session keeps the option it was first attached with. A read of a session without it is refused, and
its `next_step` says to detach the session with `opi_session_detach`, which ends it for every client, attach with
`semihosting` true, then reset with `opi_debug_reset`: the core can fault on its next semihosting call, and the reset
recovers it. When the session is gone, the read's `note` says to attach with `semihosting` true, reset, then read with
the new `session_id`. An attach on a probe that already has a session is refused with
`probe_in_session`, with or without the option. With no session open, `opi_semihosting_read` attaches nothing: it is
refused with a pointer to `opi_session_attach` and `semihosting` true.

## What one call returns
- `text` of one stream, `stream` `stdout` or `stderr`; opi-hub replaces bytes that are not UTF-8 with U+FFFD.
  `stopped` `epoch` means the next text is of the other stream, or follows bytes opi-hub lost; the next call returns
  it.
- `from`, `max_bytes`, `idle_ms` and `timeout_ms` work as in `opi_rtt_read`: `from` `next` (the default) continues
  after this server's last read of the session, and is the oldest text on the first call.
- `lost`: bytes opi-hub's buffer no longer had. `unsupported`: the calls OPI does not serve, the session total.
- `exit` once the firmware exited: `success`, and on an error the `reason`, `exit_status` and `subcode` it gave (each
  only when given). The core stays halted after it, and `opi_debug_stop_reason` shows `semihosting_exit`.
- A C library that never opens `:semihosting-features` (some older ones) cannot pass the status of `exit()`, so
  every exit reads as `success` true; with such a library, report a failure in the text as well.
- A call without `idle_ms` sees an exit within about 1 s. With `idle_ms` it can see the exit up to 10 s late: the
  hub waits at most 10 s per read and counts idle only from text in that read, so text near the end of one read,
  then silence, runs on to the end of the next read.
- After any `exit`, read until `text` is empty: text may still follow.
- Two reads of one session take turns; `opi_rtt_read` never waits for this tool.

## Runs in one session
The exit is the current run's: a run, step, reset or flash through OPI clears it, so a run sent before anyone read the
exit erases it. A reset OPI does not see (the board's reset button, when the probe does not report it) leaves the old
exit, so reset and run through OPI between runs. opi-hub keeps earlier runs' text, which `from` `oldest` reads again.
The next run's text follows the last one's with no mark between them, so read until `text` is empty before a new run.
To read only the next run: `opi_debug_reset` with `halt` true, one `opi_semihosting_read` with `from` `latest`, then
`opi_debug_run`, then read on; the core waits halted, so nothing is missed.

## What is not served
The debug engine's own runner has the same limits; each call that is not answered is counted in `unsupported`.
- librdimon's own start-up code (`--specs=rdimon.specs`) asks for the heap and the command line, which are not
  answered, so its stack or heap can be wrong. Use the board's own start-up code.
- `isatty()` on the console reports no terminal, and the console's file length is not answered. If the firmware
  opened its console before the attach, its `SYS_WRITE` text is not served until it opens the console again, usually
  after a reset.
- No command line, no `errno`, no `clock()`, `SYS_ELAPSED`, `SYS_TICKFREQ`, `SYS_ISERROR` or `SYS_SYSTEM`.
- No console input and no host files.
- Not served: Armv8-A, GDB File-I/O, the user calls 0x100 to 0x107 and the ESP calls.
- Debug engine limits: a step at a semihosting call and then a run can return that call's text twice; a step onto a
  call and then a run can lose that call (it is counted); after an exit, the board's reset button makes the core
  halt at the next call, and the next run serves it; a halt sent just as the core reaches a call can hide that call;
  a core that restarts on its own (the reset button, a watchdog or a firmware reset) and halts at the same call
  within one status poll can show the old exit status.
- Each console call waits for opi-hub's next status poll, up to about 100 ms, so a firmware that prints more than
  about 10 times a second runs slower.
