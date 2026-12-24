# Changelog

All notable changes to opi-mcp are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) 1.1.0, and the project uses [semantic versioning](https://semver.org/).

Entries are written as fragments in `changelog/` and merged here at each release.

## [Unreleased]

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
