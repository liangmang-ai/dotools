use crate::{
    HostClient,
    tools::{TOOLS, route},
};
use dotools_protocol::{DomainError, DomainResult, ErrorCode, IpcCommand, IpcPayload};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::common::reject_cursor,
    model::{
        CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, Implementation,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities,
        ServerConfig, Tool,
    },
    service::{QuitReason, RequestContext},
};
use serde_json::json;

const RESOURCES: [(&str, &str, IpcCommand); 4] = [
    (
        "dotools://schema/plugin",
        "Plugin JSON Schema",
        IpcCommand::GetPluginSchema,
    ),
    (
        "dotools://plugins/index",
        "Plugin index",
        IpcCommand::ListPlugins {
            runtime: None,
            status: None,
            keyword: None,
        },
    ),
    (
        "dotools://reminders/active",
        "Active reminders",
        IpcCommand::ListReminders {
            limit: None,
            offset: 0,
            include_inactive: false,
        },
    ),
    (
        "dotools://history/recent",
        "Recent history (requires authorization)",
        IpcCommand::ListRecentHistory { limit: None },
    ),
];

#[derive(Clone)]
pub struct McpServer {
    host: HostClient,
}

fn rpc_error(error: DomainError) -> ErrorData {
    let data = json!(error);
    ErrorData::new(
        rmcp::model::ErrorCode(error.code.to_jsonrpc_code()),
        error.message,
        Some(data),
    )
}

fn cancelled() -> DomainError {
    DomainError::new(ErrorCode::OperationCancelled, "MCP request cancelled")
}

impl McpServer {
    pub fn new(mut host: HostClient) -> Self {
        host.stdio_proxy = true;
        Self { host }
    }

    fn identity_guidance(&self) -> &'static str {
        if self.host.persistent_identity() {
            "This proxy uses a persistent identity backed by the system credential store. Keep a separate configuration for each client."
        } else {
            "This proxy uses a temporary identity. Restarting the proxy will not inherit reminders or access, even with the same client name. For a separate persistent configuration, use DoTools → Settings → MCP and install or copy a client configuration with its own --identity-slot."
        }
    }

    pub(crate) async fn read(&self, uri: &str) -> Result<ReadResourceResult, ErrorData> {
        let (_, _, command) = RESOURCES
            .into_iter()
            .find(|(u, _, _)| *u == uri)
            .ok_or_else(|| {
                ErrorData::resource_not_found(
                    "Unknown DoTools resource",
                    Some(json!(DomainError::new(
                        ErrorCode::NotFound,
                        "Unknown DoTools resource"
                    ))),
                )
            })?;
        let payload = self.host.command(command).await.map_err(rpc_error)?;
        let text = match payload {
            IpcPayload::Schema { json_schema } => json_schema,
            _ => json!(payload).to_string(),
        };
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, uri).with_mime_type("application/json"),
        ])
        .with_cache_scope(CacheScope::Private)
        .with_ttl_ms(0))
    }

    pub(crate) async fn invoke(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, ErrorData> {
        let result = match route(&request.name, request.arguments.unwrap_or_default()) {
            Ok((meta, command)) => self.host.send(meta, command).await,
            Err(e) if e.code == ErrorCode::NotFound => {
                return Err(ErrorData::invalid_params(
                    "Unknown DoTools tool",
                    Some(json!(e)),
                ));
            }
            Err(e) => Err(e),
        };
        Ok(match result {
            Ok(payload) => {
                let mut data = json!(payload);
                if matches!(payload, IpcPayload::Diagnostics { .. }) {
                    data["identity"] = json!({
                        "mode": if self.host.persistent_identity() {"persistent"} else {"temporary"},
                        "guidance": self.identity_guidance(),
                    });
                }
                if let IpcPayload::PluginMutated {
                    record,
                    previous,
                    rollback_error,
                    ..
                } = &payload
                {
                    use dotools_protocol::PluginStatus;
                    data["revision"] = json!(record.active_revision);
                    if let Some(code) = rollback_error {
                        data["rollback"] = json!({"available":false, "reason":code});
                        return Ok(CallToolResult::structured(data));
                    }
                    let mut undo = match previous {
                        None if record.active_revision == 1 => json!({"tool":"delete_plugin"}),
                        None => json!({"tool":"get_activity"}),
                        Some(old) if old.status == PluginStatus::Deleted => {
                            json!({"tool":"delete_plugin"})
                        }
                        Some(old) if request.name == "toggle_plugin" => json!({
                            "tool":"toggle_plugin", "enabled":old.status == PluginStatus::Active,
                        }),
                        Some(old) => json!({
                            "tool":"restore_plugin", "target_revision":old.revision,
                            "restores_as":old.status,
                        }),
                    };
                    undo["plugin_id"] = json!(record.id);
                    if undo["tool"] != "get_activity" {
                        undo["expected_revision"] = json!(record.active_revision);
                    }
                    data["rollback"] = undo;
                }
                CallToolResult::structured(data)
            }
            Err(error) => {
                let mut data = json!(error);
                let hint = if error.code == ErrorCode::PlatformUnsupported
                    && matches!(
                        request.name.as_ref(),
                        "create_plugin"
                            | "update_plugin"
                            | "restore_plugin"
                            | "commit_draft"
                            | "toggle_plugin"
                            | "run_plugin"
                    ) {
                    "Check the target platform with test_plugin. Use a declarative action such as open_url, or test JavaScript offline with the render method of dotools-plugin-worker."
                } else {
                    error.recovery_hint()
                };
                let schedule_hint = error
                    .issues
                    .first()
                    .filter(|issue| issue.path.starts_with("/schedule/"))
                    .and_then(|issue| issue.suggestion.as_deref());
                data["suggestion"] = json!(schedule_hint.unwrap_or(hint));
                CallToolResult::structured_error(data)
            }
        })
    }
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_resources().enable_tools().build())
            .with_server_info(Implementation::new("dotools", env!("CARGO_PKG_VERSION")))
            .with_instructions(format!("{} Local DoTools host. Call get_plugin_schema or read dotools://schema/plugin before writing a manifest. Test raw manifests with test_plugin before saving. Changes take effect immediately unless the host is read-only. Check get_activity before restoring a revision. Use operation_id to check status. Data read here may be forwarded to a remote AI provider.", self.identity_guidance()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        TOOLS.iter().find(|tool| tool.name == name).cloned()
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        reject_cursor(request.as_ref())?;
        Ok(ListToolsResult::with_all_items(TOOLS.clone()))
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        reject_cursor(request.as_ref())?;
        Ok(ListResourcesResult::with_all_items(
            RESOURCES
                .into_iter()
                .map(|(uri, name, _)| Resource::new(uri, name).with_mime_type("application/json"))
                .collect(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        tokio::select! {
            biased;
            _ = context.ct.cancelled() => Err(rpc_error(cancelled())),
            result = self.read(&request.uri) => result.map(Into::into),
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        tokio::select! {
            biased;
            _ = context.ct.cancelled() => Err(rpc_error(cancelled())),
            result = self.invoke(request) => result.map(Into::into),
        }
    }
}

/// Stdio is owned exclusively by rmcp. Host availability is checked on use,
/// so discovery works even while the launcher is offline.
pub async fn run_stdio_server(host: HostClient) -> DomainResult<()> {
    let failed = || DomainError::new(ErrorCode::Internal, "MCP stdio service failed");
    let service = McpServer::new(host)
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|_| failed())?;
    match service.waiting().await {
        Ok(QuitReason::Closed | QuitReason::Cancelled) => Ok(()),
        _ => Err(failed()),
    }
}
