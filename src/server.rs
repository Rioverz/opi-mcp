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
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(NAME, env!("CARGO_PKG_VERSION")))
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
