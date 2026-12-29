# opi-mcp

opi-mcp is an [MCP](https://modelcontextprotocol.io) server that lets an AI agent debug a board through opi-hub:
list probes, attach to a chip, read and write memory, flash an image and read the text the firmware prints.

[![version](https://img.shields.io/github/v/release/Rioverz/opi?label=version)](https://github.com/Rioverz/opi/releases)
[![licence](https://img.shields.io/badge/licence-Apache--2.0-blue)](LICENSE)

It is one part of [OPI](https://github.com/Rioverz/opi), a debug-probe toolkit for embedded targets. The hub is the
local service that owns the probes. opi-mcp speaks MCP over stdio to your agent and talks to the hub through
`opi-client`, the client layer opi-cli uses, pinned to one opi-hub commit. The agent never touches USB
itself. The server never starts a hub: a person starts one first (see below).
The [glossary](https://github.com/Rioverz/opi-hub/blob/main/docs/glossary.md) defines the words these docs use.

## What it does

- Lists probes and targets, and attaches a session to a chip over SWD, JTAG or cJTAG.
- Halts, resets and runs the core, sets hardware breakpoints, and waits for a halt or for a memory word to reach a
  value ([debugging](https://github.com/Rioverz/opi-mcp/blob/main/docs/debugging.md)).
- Reads registers, reads and writes memory, and looks up symbols in your ELF file.
- Flashes an ELF, hex or raw image, and can flash and read the first output in one call.
- Reads the firmware's RTT text (a debug channel that moves text through a RAM buffer) and runs the target until a
  given line appears ([RTT](https://github.com/Rioverz/opi-mcp/blob/main/docs/rtt.md)).
- Enforces limits that the agent cannot lift from a call: read-only mode, the folders it may read, and which failed
  target checks a person has accepted.

## opi-mcp or opi-cli

An agent with a shell can use opi-cli (typed `opi`): every command can print JSON with `--json`, and it exits with codes
a script can branch on. opi-mcp is for limits fixed when the server starts, which the agent cannot lift from a call. Its
tools also carry hints that tell the MCP client which tools only read and which may destroy what the target holds, so
the client can ask the user before running them. And its task tools do a job in one call: `opi_debug_run_to`,
`opi_debug_run_to_text` and `opi_flash_and_run`.

| You want | Use |
|---|---|
| An agent that already works through a shell, such as a coding agent | opi-cli: no extra server; JSON output and exit codes |
| Scripts, CI, a person at a terminal, or watchpoints, register write, a flash erase on its own, GDB, opi-hub start and stop | opi-cli: these exist only there |
| An agent in a chat client with no shell, or one you do not want to give a shell | opi-mcp: needs the MCP config and a running hub; a person starts the hub with `opi hub start`, since the server never starts one |
| Limits you set at start, approval prompts from the hints, or one call per job | opi-mcp: see [Settings](#settings) |

## Install

OPI supports Linux on x86_64 (aarch64 is planned) and, from 0.11.0 on, Windows 11 on x86_64. On Linux, the release
installer puts `opi-hub`, `opi-probe-rs-worker`, `opi` and `opi-mcp` in `~/.opi/bin`:

```console
$ curl -fsSL https://rioverz.com/opi/install.sh | sh
```

The [OPI README](https://github.com/Rioverz/opi#install) and its
[install page](https://github.com/Rioverz/opi/blob/main/install/README.md) have the install lines, also for a fixed
version, and from 0.11.0 on those for Windows 11. The install page also says how the download is checked and how to
update and uninstall. To build from source instead, see
[Build from source](#build-from-source-and-test). Check the install with `opi doctor`, which starts a hub if none
runs and reports the probes it finds.

## Connect a client

Name `opi-mcp` as a stdio server in your client's MCP configuration. The file and its location differ by client; the
entry looks like this:

```json
{
  "mcpServers": {
    "opi": { "command": "opi-mcp", "args": ["--allow-read", "/path/to/your/build/output"] }
  }
}
```

- Use the full path to `opi-mcp` as the command if your client does not see the shell's `PATH`. On Windows that is
  `%USERPROFILE%\.opi\bin\opi-mcp.exe`; write your user folder out and double each backslash, as JSON needs:
  `"C:\\Users\\you\\.opi\\bin\\opi-mcp.exe"`.
- With no `--allow-read` folder the server reads no file, so `opi_flash_program`, `opi_flash_verify`, `opi_flash_and_run`,
  `opi_elf_symbols`, `opi_debug_stop_reason`, `opi_debug_run_to` and `opi_debug_stack_trace` fail. Name only build
  output folders.
- Start the hub before the agent's first call (`opi hub start`, or `opi doctor`). The server connects at the
  first tool call, and a call made while no hub runs fails with an error the agent can read.

## Quick start

1. Plug in a supported probe and a board, and run `opi doctor`.
2. Add the configuration above to your client and restart it.
3. Ask the agent for the probes on the desk. It calls `opi_probe_list`, then `opi_session_attach` with the target name.
4. Ask it to flash your RTT-enabled ELF and show the output. It calls `opi_flash_and_run`, which flashes, resets and
   returns the first text the new image prints.

A tool that takes `session_id` may leave it out, except `opi_session_acquire` and `opi_session_detach`, which require
it. The server then picks the one open session, or attaches to the one available probe ([how it
picks](https://github.com/Rioverz/opi-mcp/blob/main/docs/sessions.md)).

## Tools

All 28 tools are listed here; arguments and results are in the [tool reference](https://github.com/Rioverz/opi-mcp/blob/main/docs/tools.md).

| Tool | What it does |
|---|---|
| `opi_hub_status`, `opi_probe_list`, `opi_target_list`, `opi_session_list` | Hub, probe, target and session overviews |
| `opi_session_attach`, `opi_session_acquire`, `opi_session_detach` | Open a session, take control of it, close it |
| `opi_debug_halt`, `opi_debug_run`, `opi_debug_reset` | Halt, run or single-step, reset the core |
| `opi_register_read`, `opi_memory_read`, `opi_memory_write` | Core registers and target memory |
| `opi_breakpoint_set`, `opi_breakpoint_clear` | Hardware breakpoints |
| `opi_debug_wait_halt`, `opi_debug_run_until` | Wait for a halt, or run until a memory word reaches a value |
| `opi_debug_stop_reason`, `opi_debug_run_to` | Where the target stopped, and run to a function or address |
| `opi_debug_stack_trace` | Call stack of the halted core; pass the ELF again after each flash |
| `opi_flash_program`, `opi_flash_and_run` | Flash an image, optionally read its first RTT text |
| `opi_flash_verify` | Compare the flash with an image, write nothing |
| `opi_rtt_read`, `opi_debug_run_to_text` | Read RTT text, or run until a text appears |
| `opi_semihosting_read` | Read the firmware's semihosting text and its exit |
| `opi_elf_symbols` | Look up a symbol in an ELF file |
| `opi_events_read` | Session events since the last read |

## Settings

| Setting | What it does | Default |
|---|---|---|
| `--hub <wss://host:port>` | Hub address | `OPI_HUB_URL`, else the hub named in its run directory |
| `--allow-read <folder>` | Folder the file-reading tools may use; repeat per folder | none: no file is readable |
| `--read-only` | List and run only the tools that read | off |
| `--accept-failed-checks <probe>=<chip>` | Let a flash through for one probe and chip whose target check failed | none |
| `OPI_HUB_KEY_FILE` | Key file for the hub at `--hub` or `OPI_HUB_URL` | the key in the hub's run directory |
| `OPI_HUB_DATA_DIR` | Hub run directory | the current user's own |

Everything else, including exit codes, is in [docs/running.md](https://github.com/Rioverz/opi-mcp/blob/main/docs/running.md).

## Supported hardware

opi-mcp reaches the chips and probes the hub does, plus chips you describe in a user target file. OPI's built-in chip
list is the one its debug engine ships; the `opi_target_list` tool with a `query`, or `opi target search`, shows whether
the hub knows your part. On Linux a udev rule gives your user access to the probe; `opi doctor` prints the rule and
the commands that install it when a probe cannot be opened. The shipped rule covers ST-LINK probes and the Raspberry Pi
Debug Probe only. ESP32 chips and the ESP USB-JTAG probe are not covered yet; they need an add-on that OPI does not
include.

**Tested on:** boards with Arm Cortex-M0, M0+, M4, M7 and M33 cores. The
[results page](https://github.com/Rioverz/opi#supported-hardware) lists each board, probe and wire protocol. OPI should
work with any Arm Cortex-M chip that [probe-rs supports](https://probe.rs/targets/) as of version 0.32, the one OPI
ships; the list is what we ran, not a limit. The hub's
[Chips and probes](https://github.com/Rioverz/opi-hub#chips-and-probes) section has the limits and the JTAG notes.

SEGGER is a trademark of SEGGER Microcontroller GmbH. Raspberry Pi is a trademark of Raspberry Pi Ltd. OPI is
not affiliated with, endorsed by or sponsored by any of them. The names appear only to say which hardware works with
OPI.

## Known limits

- opi-mcp is version 0.10.0. A 0.x release may break the tool interface in a minor update.
- Some features exist only in opi-cli: watchpoints, register write, a flash erase on its own, RTT input, GDB,
  `opi control force`, and starting or stopping the hub. opi-mcp erases only before a flash, with `erase`. See
  [opi-mcp or opi-cli](#opi-mcp-or-opi-cli).
- The tool hints (read-only, destructive) are advice to your client. The server enforces only `--read-only`, the
  `--allow-read` folders and the failed-check guard.
- An agent that can edit this server's configuration and restart it can lift every limit above. Do not give it that.
- `opi_debug_run_to_text` waits up to 1.5 s after a halt for the last lines, less when `timeout_ms` ends first. When
  opi-hub has not said by then that it read them all, the answer says some may be missing. Call `opi_rtt_read` for
  them; when it gives nothing, there may be none, or opi-hub reads them only once the core runs.
  After a `raw` or `hex` image, or an ELF without
  `_SEGGER_RTT`, `opi_flash_and_run` can return the old image's text
  ([opi_flash_and_run](https://github.com/Rioverz/opi-mcp/blob/main/docs/tools.md#opi_flash_and_run)).
- JTAG is tested on Arm Cortex-M4 (STM32F446, at 1 MHz) and Cortex-M7 (STM32H743, at 1, 4 and
  12 MHz) with our in-house CMSIS-DAP probe. No commercial probe has been tested on JTAG yet.
- cJTAG is not yet tested on a cJTAG target. A probe that cannot drive cJTAG refuses the attach.
- `opi_debug_stack_trace` does not see a flash from before this server's first connection to the hub, or code changed
  by a memory write: pass `elf` if the image may have changed. A stale ELF gives a wrong stack with no error.

## More

- [Tool reference](https://github.com/Rioverz/opi-mcp/blob/main/docs/tools.md): every tool, its arguments and results, `opi_flash_and_run`, hints and file access.
- [Errors](https://github.com/Rioverz/opi-mcp/blob/main/docs/errors.md): the failure view and the next step for each action.
- [Debugging tools](https://github.com/Rioverz/opi-mcp/blob/main/docs/debugging.md): halt, step, breakpoints and waits.
- [RTT](https://github.com/Rioverz/opi-mcp/blob/main/docs/rtt.md): reading the target's text.
- [Semihosting](https://github.com/Rioverz/opi-mcp/blob/main/docs/semihosting.md): a debug build's printf text and exit.
- [Sessions](https://github.com/Rioverz/opi-mcp/blob/main/docs/sessions.md): session picking, dropped connections, cancelling a call.
- [Running opi-mcp](https://github.com/Rioverz/opi-mcp/blob/main/docs/running.md): start flags and limits.

## Build from source and test

You need Rust 1.96.0 (pinned in `rust-toolchain.toml`), Git and a C compiler. The tests run a real hub in the test process with a
scripted worker: build `opi-scripted-worker` from the opi-hub commit pinned in `Cargo.toml` and point
`OPI_SCRIPTED_WORKER` at it.

```console
$ cargo build --locked --all-targets
$ cargo test --locked
```

The full check list, which CI runs on every pull request, is in [CONTRIBUTING.md](CONTRIBUTING.md#build-and-test).
To check a build with a stock MCP client, see [Check with a stock client](https://github.com/Rioverz/opi-mcp/blob/main/docs/running.md#check-with-a-stock-client).

## Contributing

Open a pull request; [CONTRIBUTING.md](CONTRIBUTING.md) lists the checks CI runs. A change to the tool list or to a
result shape changes a golden file, and that diff is reviewed as a contract change.

## Report a bug

Open an issue on the [issue tracker](https://github.com/Rioverz/opi-mcp/issues) and fill in what the bug form asks: what
the agent called, what happened instead, and the opi-mcp and opi-hub versions. Never attach the key files
(`operator.token`, `access.key`, `hub-identity.key`), and attach `hub.log` or session files only when a maintainer asks.
Report a security problem privately, as [SECURITY.md](SECURITY.md) says, not in a public issue. For a problem in the hub
itself, opi-cli's [report page](https://github.com/Rioverz/opi-cli/blob/main/docs/report-a-bug.md) shows how to make a
diagnostics file.

## Licence

Apache-2.0; see `LICENSE`. `licenses/INDEX.md` lists every dependency licence; the texts sit beside it.
