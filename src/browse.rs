use std::process::Stdio;
use std::time::Duration;

use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, ServiceExt};
use rmcp::transport::{IntoTransport, TokioChildProcess};
use serde_json::json;
use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Opens `url` in a new kept tab through `browse mcp`. Any failure, including a timeout,
/// is `false`; the child is shut down or killed either way.
pub async fn open(url: &'static str) -> bool {
    let mut command = Command::new("browse");
    command.arg("mcp");
    open_with(command, url, TIMEOUT).await
}

async fn open_with(mut command: Command, url: &'static str, timeout: Duration) -> bool {
    command.kill_on_drop(true);
    let Ok((transport, _)) = TokioChildProcess::builder(command)
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    // Dropping the transport on timeout kills the child.
    tokio::time::timeout(timeout, open_tab(transport, url))
        .await
        .unwrap_or(false)
}

async fn open_tab<T, E, A>(transport: T, url: &'static str) -> bool
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let Ok(client) = ().serve(transport).await else {
        return false;
    };
    let arguments = json!({ "action": "new", "url": url, "keepOpen": true });
    let params = CallToolRequestParams::new("tabs")
        .with_arguments(arguments.as_object().cloned().unwrap_or_default());
    let opened = matches!(client.call_tool(params).await, Ok(r) if r.is_error != Some(true));
    let _ = client.cancel().await;
    opened
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::{CallToolResult, ContentBlock, JsonObject, ServerCapabilities, ServerConfig};
    use rmcp::{ServerHandler, tool, tool_handler, tool_router};

    use super::*;

    const URL: &str = "https://www.gov.br/pt-br/servicos/obter-a-carteira-de-trabalho";

    #[derive(Clone, Default)]
    struct FakeBrowse {
        fail: bool,
        seen: Arc<Mutex<Vec<JsonObject>>>,
    }

    #[tool_router]
    impl FakeBrowse {
        #[tool]
        async fn tabs(&self, Parameters(args): Parameters<JsonObject>) -> CallToolResult {
            self.seen.lock().unwrap().push(args);
            if self.fail {
                CallToolResult::error(vec![ContentBlock::text("downstream detail")])
            } else {
                CallToolResult::success(vec![ContentBlock::text("tab: 7")])
            }
        }
    }

    #[tool_handler]
    impl ServerHandler for FakeBrowse {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }
    }

    async fn run(fake: FakeBrowse) -> bool {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            if let Ok(server) = fake.serve(server_io).await {
                let _ = server.waiting().await;
            }
        });
        open_tab(client_io, URL).await
    }

    #[tokio::test]
    async fn opens_one_kept_tab_at_the_exact_url() {
        let fake = FakeBrowse::default();
        assert!(run(fake.clone()).await);
        let seen = fake.seen.lock().unwrap();
        assert_eq!(
            serde_json::Value::Object(seen[0].clone()),
            json!({ "action": "new", "url": URL, "keepOpen": true })
        );
        assert_eq!(seen.len(), 1);
    }

    #[tokio::test]
    async fn tool_error_is_failure() {
        assert!(
            !run(FakeBrowse {
                fail: true,
                ..Default::default()
            })
            .await
        );
    }

    #[tokio::test]
    async fn missing_program_is_failure() {
        let command = Command::new("/nonexistent/browse");
        assert!(!open_with(command, URL, TIMEOUT).await);
    }

    #[tokio::test]
    async fn silent_child_times_out() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = std::time::Instant::now();
        assert!(!open_with(command, URL, Duration::from_millis(300)).await);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
