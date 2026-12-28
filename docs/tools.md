# Tool reference

The 28 tools of opi-mcp, their arguments, and the shape of what they return. Read this page when you write or debug an
agent's calls. Failures are on [errors.md](errors.md). This page also covers `opi_flash_and_run` and file access; the
debugging, RTT and session tools have their own pages, linked below.

## Contents

- [Tool list](#tool-list)
- [Results](#results)
- [Address arguments](#address-arguments)
- [opi_target_list](#opi_target_list)
- [opi_events_read](#opi_events_read)
- [opi_flash_and_run](#opi_flash_and_run)
- [Progress](#progress)
- [Hints and file access](#hints-and-file-access)
- Per-tool detail: [debugging.md](debugging.md) (`opi_breakpoint_set`, `opi_debug_wait_halt`, `opi_debug_stop_reason`,
  `opi_debug_stack_trace`, `opi_debug_run_until`, `opi_debug_run_to`), [rtt.md](rtt.md) (`opi_rtt_read`,
  `opi_debug_run_to_text`), [semihosting.md](semihosting.md) (`opi_semihosting_read`),
  [sessions.md](sessions.md) (session picking, dropped connections, cancelling a call).

## Tool list

| Tool | Arguments | Hints |
|---|---|---|
| `opi_hub_status` | optional `detail` | read-only |
| `opi_probe_list` | optional `detail` | read-only |
| `opi_target_list` | optional `query`, `limit` (1 to 200), `offset` | read-only |
| `opi_session_list` | optional `detail` | read-only |
| `opi_session_attach` | optional `probe` (the one available probe when left out), `target`, `transport` (`swd`, `jtag`, `cjtag`, `cjtag_short`; a probe that cannot drive cJTAG refuses with `transport_select_failed`, so use `jtag` or `swd` then; cJTAG is not yet tested on a cJTAG target), `under_reset`, `speed_khz` (probe clock in kHz; opi-hub refuses 0 and a clock it cannot set; the answer's `status.speed_khz` is the clock the session holds), `semihosting` (serve the firmware's semihosting calls; debug builds only), `detail` | not destructive |
| `opi_session_acquire` | `session_id` | not destructive; idempotent |
| `opi_session_detach` | `session_id` | not destructive; idempotent |
| `opi_debug_halt` | `session_id` (optional), optional `timeout_ms` (the probe's wait for the halt; the hub's limit); peripheral timers keep running unless the chip's debug freeze bits are set (`opi_memory_write`) | not destructive; idempotent |
| `opi_debug_run` | `session_id` (optional), optional `step` (run one instruction and stay halted; false when left out; a step of a core that is not halted is refused, `opi_debug_halt` first) | not destructive |
| `opi_debug_reset` | `session_id` (optional), optional `halt` (stay halted at the reset vector), optional `timeout_ms` (the probe's wait for that halt, only with `halt`; the hub's limit); without `halt` it does not wait for the firmware to start up, so to stop at a known point use `halt` true, then `opi_debug_run_to` | destructive; the answer names the board |
| `opi_register_read` | `session_id` (optional), `name` | read-only |
| `opi_memory_read` | `session_id` (optional), `address`, `length`, optional `width` (8, 16, 32) | read-only |
| `opi_memory_write` | `session_id` (optional), `address`, `data` (hex, 1 to 16,384 bytes), optional `width` | destructive; the answer names the board |
| `opi_flash_program` | `session_id` (optional), `path`, `format` (`elf`, `hex`, `raw`), optional `base_address`, `verify`, `erase` (false when left out), `restore_unwritten`, `preverify`, `skip_sections`, `disable_double_buffering`, `reset` (`run` or `halt`, `run` when left out), `accept_failed_checks` | destructive; the answer names the board |
| `opi_flash_verify` | `session_id` (optional), `path`, `format` (`elf`, `hex`, `raw`), optional `base_address`, `skip_sections`, `accept_failed_checks` | destructive, since it can reset the core; the answer names the board |
| `opi_events_read` | optional `limit` | read-only |
| `opi_breakpoint_set` | `session_id` (optional), `address` | not destructive; idempotent |
| `opi_breakpoint_clear` | `session_id` (optional), `address` | not destructive; idempotent |
| `opi_debug_wait_halt` | `session_id` (optional), `timeout_ms` (1 to 60,000), optional `detail` | read-only |
| `opi_debug_run_until` | `session_id` (optional), `address`, `until` (`address`, optional `width`, `at_least`), `timeout_ms` (1 to 60,000), optional `detail` | not destructive |
| `opi_elf_symbols` | `elf`, `name` or `address` | read-only |
| `opi_rtt_read` | `session_id` (optional), optional `channel`, `from` (`next`, `oldest`, `latest` or an offset), `max_bytes` (1 to 65,536, 4,096 when left out), `idle_ms`, optional `control_block` (the `_SEGGER_RTT` address, a number or 0x hex), and `timeout_ms` (1 to 60,000) | read-only |
| `opi_semihosting_read` | `session_id` (optional), `from` (`next`, `oldest`, `latest` or an offset), `max_bytes` (1 to 65,536, 4,096 when left out), `idle_ms`, and `timeout_ms` (1 to 60,000) | read-only |
| `opi_debug_stop_reason` | `session_id` (optional), optional `elf`, `registers` | read-only |
| `opi_debug_stack_trace` | `session_id` (optional), optional `elf`, `max_frames` (1 to 256, opi-hub walks 64 when left out) | read-only |
| `opi_debug_run_to` | `session_id` (optional), `symbol` (with `elf`) or `address`, optional `elf`, `timeout_ms` (1 to 60,000) | not destructive |
| `opi_debug_run_to_text` | `session_id` (optional), `text` (1 to 256 bytes), optional `channel`, `control_block`, `max_bytes` (1 to 65,536, 4,096 when left out), `timeout_ms` (1 to 60,000), `halt` (true when left out) | not destructive |
| `opi_flash_and_run` | `opi_flash_program`'s except `reset` (optional `session_id` and `accept_failed_checks`), then `timeout_ms` (1 to 60,000), optional `channel`, `control_block`, `max_bytes` (1 to 65,536, 4,096 when left out), `idle_ms` or `text` (1 to 256 bytes), `halt` only with `text` (false when left out) | destructive; its `flash` names the board |

## Results

Each successful result is text holding the hub's JSON result, so an agent sees the contract's own fields, except that
addresses and values are `0x` hex strings: `opi_register_read`'s `value` and `opi_flash_program`'s `affected_address`
(when present), with 8 digits for a value that fits in 32 bits, else 16. `opi_debug_stop_reason`, `opi_debug_run_to`,
`opi_debug_run_to_text` and `opi_flash_and_run` shape their own replies, below. `opi_hub_status`, `opi_probe_list`,
`opi_session_list`, `opi_session_attach`, `opi_debug_wait_halt` and `opi_debug_run_until` answer short by default, only
the members an agent needs with null members left out, and `detail` true gives the hub's whole result. A null `halted`
in an `opi_debug_wait_halt` or `opi_debug_run_until` answer means that the core's state is not known. This short
session is not the session list a refusal gives.

Seventeen tools have one fixed result shape and declare it as `outputSchema` in the tool list: `opi_target_list`,
`opi_session_acquire`, `opi_session_detach`, `opi_debug_halt`, `opi_debug_run`, `opi_debug_reset`, `opi_register_read`,
`opi_memory_read`, `opi_memory_write`, `opi_flash_program`, `opi_flash_verify`, `opi_events_read`, `opi_breakpoint_set`,
`opi_breakpoint_clear`, `opi_rtt_read`, `opi_debug_stack_trace` and `opi_semihosting_read`. Their successful results
carry the same JSON twice: as `structuredContent`, an object that fits the schema, and as the text, unchanged.
In a schema, a hub word such as an outcome or a state is a
string with no fixed list, so a newer opi-hub can send a new word. A member the schema does not require is left out when
it has no value, is false or is an empty list; a member that can be null is always present. The other eleven tools
answer with text only. An error result keeps its own shape ([errors.md](errors.md)), and each of the seventeen schemas
admits it beside the success shape: an object with a string `message`.

`opi_debug_reset`, `opi_memory_write`, `opi_flash_program` and `opi_flash_verify` add `board`, read from the session
status just before the call: `probe`, the selector; `serial`, when the probe has one; `target`, the name the session is attached with;
and `identity_warning`, when the hub gives one, so an unverified chip shows. `opi_flash_and_run`'s `flash` has it too.

`opi_flash_program`'s result, and `opi_flash_and_run`'s `flash`, holds `warnings` when the image wrote bytes
outside boot flash, one line per such region, and when `skip_sections` named sections, one line per name. `opi_flash_and_run`'s summary counts them (`1 warning in flash.warnings`).
A program erases every flash sector the image touches, whole. With `restore_unwritten: true` the bytes of those
sectors that the image does not write are read first and written back. Halt the core first if the firmware writes
flash. The bytes are held only in the hub's memory, so a program that fails after its erase starts loses them. A
sector whose old bytes cannot be read fails the program. After `erase: true` there is nothing to keep in main flash.
On a target whose flash erases only the whole chip, the hub refuses the option before the program erases anything.

`preverify: true` compares each sector with the image first and skips those that match; `bytes_written` still counts the
whole image. `skip_sections` names ELF sections not to write, and is refused for a `hex` or `raw` image before anything
is erased. `disable_double_buffering: true` can help when programming fails with timeouts. `reset: "halt"` leaves the core
halted at the reset vector; if that halt fails, `warnings` says so and the core may be running: call `opi_debug_reset`
with `halt` true.

With `erase: true` the whole main flash is erased first, then the image is programmed: the result adds `erased: true`.
An erase that fails is the error and nothing is programmed; a program failure after the erase carries `note` "the main
flash was erased before this failure".

`opi_flash_verify` compares the target's flash with the image and writes nothing. Its `outcome` is `verified` (equal) or
`verify_failed` (they differ), and both are normal results. Bytes outside the image are not compared, except on chips
that flash with their own sequence (such as GD32H7): there other data in the same flash page also gives `verify_failed`.
The HSM firmware of a CC27xx cannot be read back, so its verify always gives `verify_failed`. On some chips the
compare resets the core, leaves it halted or overwrites target RAM. `warnings` then says so: call `opi_debug_reset`
before you let the core run. A verify that only reads flash leaves the core as it was. When a verify
that may have run code on the target ends in an error, opi-hub rebuilds the session: set breakpoints and watchpoints
again.

`opi_memory_read` gives `address` in hex, `data` as hex bytes in memory order (what `opi_memory_write` takes) and
`words`, the block as little-endian values of the access width (the `width` argument; when left out, 32
when the address and the length read are multiples of 4, else 8). Bytes past the last whole word are in
`data` only. `length` is 1 to 16,384 bytes, opi-hub's limit, or less when the session's
`max_memory_block_bytes` says so; opi-hub refuses a longer read rather than cutting it, so read a longer range
in blocks. `truncated` is passed on as the hub sends it, and stays false while the hub refuses rather than cuts.
`opi_target_list` wraps the hub's targets in a page. Addresses inside events, refusals and
session status stay as the hub sends them.

## Address arguments

An `address`, `base_address`, `control_block`, `until.address` or `until.at_least` argument is a JSON integer 0 or
more, or a string `0x` (or `0X`) and 1 to 16 hex digits; anything else is refused with one message.

## opi_target_list

`opi_target_list` returns one page of the targets that match `query` (part of a target, package or family
name; every target when left out), in the hub's order: `targets`, `total` (all matches), `offset` and,
when more follow, `next_offset` to pass as the next `offset`. A page holds 50 targets unless `limit`
says otherwise. The hub still sends every match; the server cuts the page.

## opi_events_read

`opi_events_read` returns the session events, and the hub's stop notice `hub.stopping` (not a session event), since
the last read, oldest first, and `lost`, how many were lost. `lost_unknown` is true when more may have
been lost: a reconnect reached another hub, a restarted one or one whose `hub.status` failed, or a lower
sequence, so the events missed while the connection was down could not be counted.
The server keeps the newest 1,000.

## opi_flash_and_run

`opi_flash_and_run` flashes an image as `opi_flash_program` does (the same arguments but `reset`, checks and answers; the reset
after the write runs the new image) and then answers with the first RTT text of the new image, in one call.
With no `text` it reads as `opi_rtt_read` (`max_bytes`, `idle_ms`); with `text` it waits for it as
`opi_debug_run_to_text` does on a running target, with `halt` false when left out, so the target runs on after
the match; `halt: true` stops the core on the match. `timeout_ms` counts from the flash's answer, so a long flash
does not use it up; before the flash the call may also wait up to 60 s for another call of this server on
that channel, so a client sets its own request time limit above both. Only text of the RTT epochs that start
after the flash is taken; older text, in opi-hub's ring or behind the kept cursor, is left out and counted in
`skipped`. Before the flash no RTT read is sent: when the server already reads that channel it asks the hub
the epoch now with one repeat subscribe (no target access), else the first read after the flash gives it.
The reply is `flash` (`opi_flash_program`'s result), the RTT fields of `opi_rtt_read` plus `skipped`, or those of
`opi_debug_run_to_text`, and a `summary`. With no `text` the call reads the status once after the text, which can take
up to 1 s more; when `ended_by` is there it does not, and the state is not known. The summary says if the target is
running, halted, locked up, detached or recovering, or that its state is not known, and names the step for that state.
A flash that fails answers as `opi_flash_program` and reads nothing.
A failure after a good flash is the error result of that read or wait with `flash` added, and its `next_step` goes on
from the flash ([errors.md](errors.md#note-and-next_step)); when the read found no RTT control block, `next_step` says the image was written and
`opi_rtt_read` reads once the image has one (`opi_elf_symbols` finds `_SEGGER_RTT`).

A new epoch shows that RTT attached again, not that its control block is the new image's;
after a `raw` or `hex` image, or an ELF without `_SEGGER_RTT`, the first epoch can hold the old image's text.
With no earlier read on this server, an image that resets itself again before the first read has its first
epoch left out.

## Progress

Eight tools send MCP progress notifications while they run: `opi_flash_program`, `opi_flash_verify`, `opi_flash_and_run`,
`opi_debug_wait_halt`, `opi_debug_run_until`, `opi_debug_run_to`, `opi_debug_run_to_text` and `opi_rtt_read`. They are
sent only when the request carries a progress token (`_meta.progressToken`). Results are the same with or without one,
and no notification follows the call's result.

Each notification holds `progress`, `total` and `message`. `progress` only rises within one call.

- A wait reports the milliseconds waited against the call's `timeout_ms`, at most once every 250 ms, so a call
  that ends within 250 ms reports nothing. The message names the wait: `waiting for halt`, `waiting for the
  condition`, `running to the location`, `waiting for the text` or `reading RTT text`.
- A flash reports the bytes done in its stage against the stage's bytes; the message is `flash: erase`,
  `flash: program` or `flash: verify`. A stage counts whole flash sectors, so it can exceed the image's size.
  Each stage counts on top of the stages before it, so `total` grows from
  stage to stage, and an erase before the write counts first. A stage's last report is sent at once; the
  others at most once every 250 ms. When the flash ends, the last `progress` equals its `total`.
- `opi_flash_and_run` reports its flash and then its wait, which counts on top of the flash's last value: there
  `total` is that value plus `timeout_ms`.

While a flash that reports progress runs, other calls of this server that change a target wait until it ends,
and it waits for such calls already running.

## Hints and file access

The tool hints the server sends, and the rule for the tools that read a local file: `opi_flash_program`, `opi_flash_verify`,
`opi_flash_and_run`, `opi_elf_symbols`, `opi_debug_stop_reason`, `opi_debug_run_to` and `opi_debug_stack_trace`.

### The hints are hints

`readOnlyHint` and `destructiveHint` tell the MCP client which tools only read and which may destroy what the target
holds, so it can ask the user before running them. `idempotentHint` is true on the tools where a second call with the
same arguments changes nothing more: `opi_session_acquire`, `opi_session_detach`, `opi_debug_halt`, `opi_breakpoint_set`
and `opi_breakpoint_clear`. It is false on the other tools that change something: `opi_memory_write` is not idempotent
because the address may be a peripheral register, where a second write sends a byte again or clears a flag again. Every
tool has `openWorldHint` false: it reaches one opi-hub and its probes, never an open world. They are advice to the
client, not access control: the server enforces nothing from them, except that `--read-only` runs only the tools marked
read-only. One read-only tool writes: `opi_debug_stack_trace` with `elf` replaces the session's debug info, for every
client that walks it, so `--read-only` refuses `elf`. The failed-check guard is enforced, see [running.md](running.md).

### Files the server reads

These seven tools read a local file, and only inside the `--allow-read` folders. The
server reads a file only when its real path (links and `..` resolved) is a regular file inside one of the
folders it was started with; a link inside a folder that points outside is outside. With no
`--allow-read` it reads no file at all, not even in its working folder. Every other path gets one text,
`not a file inside the folders this server may read (<folders>)`, whether it is missing, outside or not a
regular file, so the agent cannot learn which paths exist; with no folder the text says to start the
server with `--allow-read <folder>`. An image (`opi_flash_program`, `opi_flash_verify`, `opi_flash_and_run`) has no size limit set by opi-mcp: the file is read into memory whole, then goes to opi-hub in pieces.
An ELF given to `opi_elf_symbols`, `opi_debug_stop_reason`, `opi_debug_run_to` or `opi_debug_stack_trace` is read up to 256 MiB. An image must fit its format before anything is sent: an `elf` image starts with the ELF magic, a `hex` image has `:` as its first character after white space,
and a `raw` image must be a file named `.bin` (any case), since raw bytes carry no signature and the name
is the only sign the file is meant as an image. Format `raw` needs `base_address`. After the check, a
failed open or read says `cannot read <path>: <reason>`. `opi_elf_symbols` starts each error with a name a
script can branch on: `not_allowed`, `too_large`, `unreadable_file`, `not_elf` or `no_symbol_table`.
`opi_flash_program`, `opi_flash_verify` and `opi_flash_and_run` send the bytes to opi-hub; `opi_elf_symbols` returns only symbols. Its read-only hint means
it changes no target, not that it reads no file. Name only build output folders, and start the server
under a user whose files the agent may read. A link or folder swapped inside an allowed folder between
the check and the open is not caught: whoever can write there already chooses the image.

## See also

[README](../README.md), [errors.md](errors.md), [running.md](running.md).
