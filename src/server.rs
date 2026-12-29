//! MCP handshake, tool list and tool calls

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::accept::Allowed;
use crate::hub::Hub;
use crate::progress::Progress;
use crate::reads::ReadFolders;
use crate::tools;

/// Server name in handshake
pub const NAME: &str = "opi-mcp";

/// Instructions in the handshake, for an agent's first session
const INSTRUCTIONS: &str = "\
These tools debug a board through opi-hub, the local service that owns the debug probes. This server \
does not start opi-hub: a person runs `opi hub start`.

First session:
1. Call opi_hub_status, then opi_probe_list.
2. Call opi_session_attach with the target's name. It takes control of the new session. \
Attaching halts a running core for a moment.
3. Call opi_flash_and_run with your ELF. It programs the flash, runs the image and returns the first \
RTT text. The file must be in a folder this server was started with (--allow-read).
4. Call opi_rtt_read for later text. To look at the target, call opi_debug_halt, then \
opi_debug_stop_reason for where it stopped, opi_debug_stack_trace with the ELF for the call stack, and \
opi_memory_read for memory.

Ask the user before you flash, reset or halt a board that drives something, and before you let its \
halted core run again: its outputs can stay on while the core is halted. If the board is failing \
right now, do step 4 before step 3: a flash or a reset destroys the evidence.

If a call fails, read `next_step` or `note` in its result before the next call.

opi-cli, the command `opi`, has what these tools lack, such as watchpoints and GDB. If the user lets you \
run it, call opi_session_detach first, as this server keeps control of its session. A detach lets a \
halted core run, so first read what you need and ask the user. Then, with opi 0.11.0 or newer, read \
skill/opi/SKILL.md in https://github.com/Rioverz/opi-cli at the tag v<version>, with the version \
`opi --version` prints; with an older opi, run `opi --help`.";

/// Instructions in read-only mode, naming only tools that mode lists
const READ_ONLY_INSTRUCTIONS: &str = "\
These tools read a board through opi-hub, the local service that owns the debug probes. This server \
does not start opi-hub: a person runs `opi hub start`. A person started this server read-only \
(--read-only): it has no tool to flash, reset, halt or run the target, or to write its memory.

First session:
1. Call opi_hub_status, then opi_session_list and opi_probe_list.
2. Call opi_debug_stop_reason. It says if the target is halted, and where.
3. Call opi_rtt_read for the text the firmware prints, and opi_memory_read for memory.
4. opi_register_read and opi_debug_stack_trace need a halted target. opi_debug_wait_halt waits for a \
halt. Leave `elf` out of opi_debug_stack_trace: this mode refuses it.

With no session open, steps 2 to 4 open one on the only free probe, to watch. Opening it halts a \
running core for a moment, so ask the user first if the board drives something. It stays open when you \
are done: tell the user, who can close it with `opi session detach`.

If a call fails, read `next_step` or `note` in its result before the next call.";

#[derive(Debug, Clone)]
pub struct Server {
    hub: Arc<Hub>,
    folders: ReadFolders,
    allowed: Allowed,
    tools: Arc<Vec<Tool>>,
    read_only: bool,
}

impl Server {
    pub(crate) fn new(
        hub: Arc<Hub>,
        folders: ReadFolders,
        allowed: Allowed,
        read_only: bool,
    ) -> Self {
        let tools = if read_only {
            tools::read_only_list()
        } else {
            tools::list()
        };
        Self {
            hub,
            folders,
            allowed,
            tools: Arc::new(tools),
            read_only,
        }
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let instructions = if self.read_only {
            READ_ONLY_INSTRUCTIONS
        } else {
            INSTRUCTIONS
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.to_vec()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if self.read_only
            && let Some(refusal) = tools::read_only_refusal(&request.name)
                .or_else(|| tools::load_refusal(&request.name, request.arguments.as_ref()))
        {
            return Ok(refusal.into());
        }
        let arguments = request.arguments.unwrap_or_default();
        let progress = Progress::of(&context);
        match tools::call(
            &self.hub,
            &self.folders,
            &self.allowed,
            &request.name,
            arguments,
            &context.ct,
            &progress,
        )
        .await
        {
            Some(result) => Ok(result.into()),
            None => Err(ErrorData::invalid_params(
                tools::no_tool(&request.name),
                None,
            )),
        }
    }
}
