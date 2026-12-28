# Running opi-mcp

The start flags, the environment variables, how the server finds opi-hub and what its exit codes mean. Read this page
when you write a client configuration.

## Contents

- [Usage](#usage)
- [Flags](#flags)
- [Finding the hub](#finding-the-hub)
- [Streams and exit codes](#streams-and-exit-codes)
- [Client configuration](#client-configuration)
- [Check with a stock client](#check-with-a-stock-client)

## Usage

```
opi-mcp [--hub <wss://host:port>] [--allow-read <folder>]... [--accept-failed-checks <probe>=<chip>]...
        [--read-only]
```

## Flags

`--allow-read` names a folder whose files `opi_flash_program`, `opi_flash_verify`, `opi_flash_and_run`, `opi_elf_symbols`, `opi_debug_stop_reason`, `opi_debug_run_to` and `opi_debug_stack_trace` may read; give it once
per folder. A folder that does not exist or is not a folder is a usage error. The server logs the
folders on stderr at start.

A failed target check (a user target file whose checks fail) on `opi_flash_program`, `opi_flash_verify` or `opi_flash_and_run` is refused unless a person allows it with `--accept-failed-checks <probe>=<chip>`, off by default
and given once per pair. `<probe>` is a probe selector or serial, `<chip>` the target name the session is attached
with; the value splits at its last `=`, and a value without both sides is a usage error. A pair counts only while
its `<probe>` matches exactly one connected probe (selector first, else serial, as the hub picks), that probe is
the session's, and `<chip>` equals the session's target. So a serial-less or clone probe can be allowed only while
it is the only match on the desk. The chip is the name attached with, not the chip found: a probe moved to another
board that is attached under the same name still counts. Even with a pair, each `opi_flash_program`,
`opi_flash_verify` or `opi_flash_and_run` past the check sends `accept_failed_checks`, copied from the refusal, so the client's tool
approval shows it; a receipt that does not name this session's probe and target is refused and nothing is sent.
`opi_memory_write` is not guarded: the hub gates no memory write. The server
logs the allowed pairs on stderr at start, or that a failed target check is refused. In some MCP clients an agent
can edit this server's configuration and restart it; do not let it.

`--read-only` lists and runs only the tools marked read-only: `opi_hub_status`, `opi_probe_list`, `opi_target_list`,
`opi_session_list`, `opi_register_read`, `opi_memory_read`, `opi_events_read`, `opi_debug_wait_halt`, `opi_elf_symbols`,
`opi_rtt_read`, `opi_semihosting_read`, `opi_debug_stop_reason` and `opi_debug_stack_trace`. A call to
`opi_debug_stack_trace` with `elf` is
refused as a bad argument, since a load writes to the session; leave `elf` out. A call to any other tool is a tool
error, `<tool> is not run: this server runs read-only (--read-only)`, with action `fix_setup`, and nothing is sent to
the hub; a name that is no tool stays a
protocol error. With `--accept-failed-checks` it is a usage error, since a pair only lets through tools this mode does
not run; `--allow-read` still serves `opi_elf_symbols` and `opi_debug_stop_reason`. The server logs the mode on stderr
at start. Only a restart without the flag lifts it, so the caveat in [Known limits](../README.md#known-limits) holds: an
agent that can edit the configuration can lift it. With no open session, `opi_register_read`,
`opi_memory_read`, `opi_debug_wait_halt`, `opi_rtt_read`, `opi_debug_stop_reason` and `opi_debug_stack_trace` attach to
watch and keep the probe in use, and `opi_semihosting_read` is refused; `opi_session_detach` does not
run in this mode, so that session stays until the hub ends or a person detaches it,
and another client takes it with `opi_session_acquire`.

## Finding the hub

The hub URL is `--hub` (a blank value is a usage error), else `OPI_HUB_URL` (a blank value counts as unset). With
`OPI_HUB_KEY_FILE` set, that key file and the pins saved for it reach that URL; a key file with no URL is a usage
error. `opi hub trust` saves the pins in the pin store of this account's state folder, which `OPI_HUB_DATA_DIR`
does not move. Else the URL is reached with the key in the hub's run directory (`OPI_HUB_DATA_DIR`, else the user's
own, by the hub's rule). Else the hub is the one named in the discovery file of that run directory. Every dial is
`wss://` and checks the hub's key before anything is sent, so a `--hub` URL needs the run directory or a key
file as well.

## Streams and exit codes

MCP messages go on stdout, one per line; logs go on stderr. `-V` or `--version` prints only
`opi-mcp <version>` on stdout and exits with 0. Closing stdin ends the server with exit 0;
it detaches nothing. If stdin closes before the MCP handshake, or the MCP service fails, the exit code
is 1; a usage error, or a run directory or pin store folder that cannot be found, gives 2.

## Client configuration

To use it from an MCP client, name the binary as a stdio server, for example:

```json
{
  "mcpServers": {
    "opi": { "command": "opi-mcp", "args": ["--allow-read", "<build output folder>"] }
  }
}
```

## Check with a stock client

[MCP Inspector](https://github.com/modelcontextprotocol/inspector) is a stock MCP client with a command-line mode.
Two commands check that opi-mcp starts, lists its tools and answers a call. Neither needs a board or a running
opi-hub. They are written for Inspector 2.20.0, which needs Node.js `^22.23.4 || ^24.22.1 || >=26.12.1`. Run them
from the root of this repository, with `opi-mcp` on the `PATH` or its path in place of the name.

```console
$ npx @modelcontextprotocol/inspector@2.20.0 --cli opi-mcp --allow-read evals -- --method tools/list
```

A good answer is a JSON object whose `tools` array holds 28 tools, from `opi_hub_status` to `opi_flash_and_run`.
Inspector may also print a `Schema portability` line that counts warnings. That line is Inspector's own note, not a
failure: exit code 0 with 28 tools is the pass.

```console
$ npx @modelcontextprotocol/inspector@2.20.0 --cli opi-mcp --allow-read evals -- --method tools/call \
    --tool-name opi_elf_symbols --tool-arg elf=evals/sample.elf --tool-arg name=main
```

A good answer has `"isError": false` and one text block that holds
`{"symbols":[{"address":"0x08000200","kind":"function","name":"main","size":96}]}`.

In both commands the part before `--` starts the server and the part after it is the request. opi-mcp's two start
lines about `--allow-read` and `--accept-failed-checks` come first, on stderr.

[`evals/read-only.xml`](../evals/read-only.xml) holds 10 questions with their answers, for checking how well a
client uses the read tools. Its header says how to run it.

## See also

[README](../README.md), [file access](tools.md#hints-and-file-access), [errors.md](errors.md).
