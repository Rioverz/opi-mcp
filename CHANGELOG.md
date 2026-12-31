# Changelog

All notable changes to opi-mcp are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) 1.1.0, and the project uses [semantic versioning](https://semver.org/).

Entries are written as fragments in `changelog/` and merged here at each release.

## [Unreleased]

## [0.11.0] - 2026-12-29

### Added

- opi-mcp now has a release build for Windows 11 on x86_64.
- A busy probe (`busy_device`) now gets a `next_step` that says to close the other program or fix this user's access, and a probe whose last session is still stopping (`probe_releasing`) says to call again in a few seconds.
- `opi_flash_program` takes `preverify`, `skip_sections`, `disable_double_buffering` and `reset` (`run` or `halt`). `opi_flash_and_run` takes the first three.
- `opi_flash_verify` compares the target's flash with an image file and does not write the flash. On some chips it resets the core, leaves it halted or overwrites target RAM; a warning then says so. The outcome is `verified` or `verify_failed`.
- opi-mcp now sends short instructions when an MCP client connects: which tools to call first, and where to look when a call fails. With `--read-only` they name only the tools that mode lists.
- When a read of `opi_rtt_read`, `opi_debug_run_to_text` or `opi_flash_and_run` fails after some text arrived, the call now answers with that text, and the new field `ended_by` gives the reason.
- `opi_debug_run_until` has a `summary` when the call's own halt found a stop.

### Changed

- `opi_debug_wait_halt`, `opi_debug_stop_reason`, `opi_debug_run_until`, `opi_debug_run_to`, `opi_debug_run_to_text` and `opi_flash_and_run` with `text` answer `halted` null, not false, when the core's state is not known.
- opi-mcp now needs an opi-hub whose API version is 0.4. A 0.4 hub refuses an opi-mcp built for API 0.3, and this opi-mcp does not work with a 0.3 hub.
- When the target halts before the text shows, `opi_debug_run_to_text`, and `opi_flash_and_run` with `text`, now wait up to 1.5 s for opi-hub to read the last lines printed before the halt; for a target that halts at boot, before opi-hub has found the RTT block, opi-hub tries the first block address it knows right after the halt and a second one about 1 s later. When opi-hub has not read them by then, or when `timeout_ms` ends first, the halt is answered without them, at the latest when a read already in flight ends; the last lines can be missing, and the answer says so.
- For a locked up core, `opi_debug_stop_reason` now names a halt and a stack trace as the next step. It named a reset.
- When the connection to opi-hub is lost during an RTT or semihosting read, the error now has `action` `retry_later` and `target_state_uncertain` false. It had `check_target` and true. When `opi_debug_run_to_text` has run the target and then fails with no text, `action` is `check_target` in place of `retry` or `retry_later`, and of `fix_request` unless the session is gone.
- A listed probe now has `session_id`, `attaching` and `access` in place of `connection_state` and `target_voltage_mv`; a probe offered as a choice in a refusal has them in place of `connection_state`. When no session holds the probe, the short list leaves `session_id` out; with `detail` true it is null, and `board_revision` is gone too. The probe in the detail of a session no longer has `connection_state`.
- Building from source now needs Rust 1.96.0.
- The note to attach with a target name now comes only when the chip was not detected. Other refused attaches give their own `next_step`.

### Fixed

- A connect to opi-hub is tried again, up to twice, when the system picks a local port that is still in use.
- `opi_debug_run_until`, `opi_debug_run_to`, `opi_debug_run_to_text` and `opi_flash_and_run` read the core's state again before they answer with it when a read was cut or the state was not read, except in an answer with `ended_by`; when that read fails too, they say it is not known. Summaries name the next step for that state, such as a halt and a stack trace for a locked up core. After a finished flash, a failure of `opi_flash_and_run` no longer says to call the tool again. `opi_debug_run_until` and `opi_debug_run_to` run the core again when the breakpoint is refused and it was running before, unless the call's own halt found it at a breakpoint. An error after the call ran or halted the core says the state it read then, or that it is not known. A fault or another stop that is not a breakpoint, found at the call's own halt, ends the call, and the answer says whether the call had run the core, unless a later read fails. When the call runs on from a breakpoint found there, the answer now says so. A refused breakpoint says that the call ran the core, when it had run a halted core. `halted` and `status` of `opi_debug_run_until` are null when the state could not be read. On the channel of `opi_flash_and_run`, `opi_rtt_read` from `next` leaves out text of RTT epochs from before the flash, also when the first read after the flash failed.
- An RTT read whose hub connection is gone now says that it cannot connect to opi-hub, or that the connection was lost, also with a short `timeout_ms` and in `opi_debug_run_to_text` and `opi_flash_and_run`. A slow connect at the start of a call or for an RTT read is no longer told as "did not answer within timeout_ms". `opi_rtt_read` with no `session_id` gives an error when the session pick takes longer than `timeout_ms`, not an empty read.
- `opi_flash_program` and `opi_flash_and_run` give the lowest address of the image in `affected_address`, not the `base_address` of the call. An ELF or HEX image does not use `base_address`; a finished flash now warns when it is given.
- When opi-mcp cannot read one member of the hub's error data, it now still gives the hub's `reason` and `origin`, and its `action` and `target_state_uncertain` when both can be read. Before, `action` was always `stop` and `target_state_uncertain` always true.
- On Windows, `opi_rtt_read` and `opi_semihosting_read` now say that no opi-hub is running. They used to answer with a timeout or, with no `session_id`, an empty RTT read. The time to connect before a read was answered no longer counts against `timeout_ms`.
- `opi_flash_program` and `opi_flash_and_run` refuse a raw image without `base_address` before anything is sent. With `erase` set, they used to erase the flash first and fail after it.

## [0.10.0] - 2026-12-24

### Added

- `opi_session_attach` takes `cjtag` and `cjtag_short` as the transport for a target that needs compact JTAG. Not yet tested on a cJTAG target.
- The long-running tools (`opi_flash_program`, `opi_flash_and_run`, the waits and `opi_rtt_read`) send MCP progress notifications when the request carries a progress token.
- `evals/read-only.xml` holds 10 questions with answers for checking a client on the read tools, and `docs/running.md` shows how to check the server with MCP Inspector.
- opi_flash_program and opi_flash_and_run take restore_unwritten: true to keep the bytes of each erased flash sector that the image does not write. A program erases every sector it touches, whole. A target that erases only the whole chip refuses the option before any erase.
- `opi_session_attach` takes `semihosting` true to serve a debug build's semihosting calls, and the new `opi_semihosting_read` returns the firmware's console text, one stream per answer, and its exit.
- The new `opi_debug_stack_trace` returns the call stack of a halted core, function, pc, inlined and source place per frame, after loading the debug info of the ELF you flashed when the call passes it.
- Fourteen tools with one fixed result shape now declare an `outputSchema` and return their successful result as `structuredContent` too. The text of every result is unchanged.
- `opi-mcp --version` (or `-V`) prints the name and version, for bug reports and install checks.

### Changed

- The opi-mcp or opi-cli page is now a README section. The opi_flash_and_run and the hints and file access pages are part of the tool reference, cancelling a call is in the sessions page, and building and testing is in the contributing guide.
- A failed tool's result no longer repeats the opi-hub detail text at the top level; read it from `data.detail`. A prompt or script that read the top-level `detail` must change.
- The tool reference now says that a flash stage counts whole flash sectors, that `opi_debug_reset` without `halt` does not wait for the firmware to start up, and that peripheral timers keep running while the core is halted unless the chip's debug freeze bits are set.
- opi-mcp now needs an opi-hub whose API version is 0.3. A 0.3 hub refuses an opi-mcp built for API 0.2, and this opi-mcp does not work with a 0.2 hub.
- Tools now say whether a repeat call is safe (`idempotentHint`) and that they reach no open world (`openWorldHint` false). Address fields and `until` show an example, and `opi_memory_read`'s `length` gives its bounds, 1 to opi-hub's 16,384-byte limit.
- Every tool name now starts with `opi_`: `memory_read` is `opi_memory_read`, and the same for all 25 tools. The old names no longer work: a call with one is refused, and the message names the new tool.
- With no opi-hub running, opi-mcp now says so ("none is running at ...") and its next step names `opi hub start`. Other connect failures, such as TLS or a timeout, keep the old message.

### Fixed

- `opi_flash_program` and `opi_flash_and_run` now send the image to opi-hub in pieces, and opi-mcp sets no size limit on it. Before, an image over about 12 MiB, what one request can carry, failed as a lost connection, although the tools stated a 64 MiB limit. `opi_memory_write` now refuses more than 16,384 bytes, opi-hub's limit, before it sends anything.
- One answer of `opi_rtt_read`, or of `opi_flash_and_run` without `text`, no longer joins text from before and after an RTT re-attach or lost bytes. The call now ends there with `stopped` `epoch`, and the next `opi_rtt_read` gives the later text, with `lost` for the bytes in between.
- `opi_debug_run_until` now halts earlier on a slow debug link, by the poll and read times it measures, so it is less likely to run past the value with `overshot` true and no hits. A fast counter on a slow link leaves more hits to count and can need a longer `timeout_ms`.
