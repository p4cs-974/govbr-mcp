use std::process::Stdio;
use std::time::Duration;

use rmcp::model::CallToolRequestParams;
use rmcp::service::ServiceExt;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::Command;
use tokio::time::Instant;

/// Limit for spawn, initialize and the `tabs` call together.
const CALL_LIMIT: Duration = Duration::from_secs(20);
/// Time `client.cancel()` may take after the verdict. It returns once stdin is closed, so the
/// child may get no time to exit on its own before the caller kills it.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);
/// Time a killed child gets to be reaped.
const REAP_LIMIT: Duration = Duration::from_millis(500);

/// Opens `url` in a new kept tab through `browse mcp`. Any failure, including a timeout,
/// is `false`. The verdict comes from the `tabs` call alone; shutdown never changes it.
pub async fn open(url: &'static str) -> bool {
    let mut command = Command::new("browse");
    command.arg("mcp");
    open_with(command, url, CALL_LIMIT, SHUTDOWN_GRACE).await
}

async fn open_with(
    mut command: Command,
    url: &'static str,
    call_limit: Duration,
    grace: Duration,
) -> bool {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
        return false;
    };
    let opened = open_tab((stdout, stdin), url, Instant::now() + call_limit, grace).await;
    // Only the direct child is killed, not its group: a real `browse mcp` may start the relay
    // that other agents share.
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP_LIMIT, child.wait()).await;
    opened
}

async fn open_tab<R, W>(io: (R, W), url: &'static str, deadline: Instant, grace: Duration) -> bool
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    // Initialize and the call share one deadline. Dropping an unfinished future drops `io`.
    let Ok(Ok(client)) = tokio::time::timeout_at(deadline, ().serve(io)).await else {
        return false;
    };
    let arguments = json!({ "action": "new", "url": url, "keepOpen": true });
    let params = CallToolRequestParams::new("tabs")
        .with_arguments(arguments.as_object().cloned().unwrap_or_default());
    let opened = matches!(
        tokio::time::timeout_at(deadline, client.call_tool(params)).await,
        Ok(Ok(r)) if r.is_error != Some(true)
    );
    // If shutdown outlasts the grace, the caller's kill ends the child.
    let _ = tokio::time::timeout(grace, client.cancel()).await;
    opened
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::{CallToolResult, ContentBlock, JsonObject, ServerCapabilities, ServerConfig};
    use rmcp::{ServerHandler, tool, tool_handler, tool_router};

    use super::*;

    const URL: &str = "https://www.gov.br/pt-br/servicos/obter-a-carteira-de-trabalho";

    const INITIALIZE_ARM: &str = r#"      *'"method":"initialize"'*)
        rest=${line#*'"id":'}; id=${rest%%[!0-9]*}
        printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"0"}}}\n' "$id" ;;
"#;

    const TOOLS_CALL_ARM: &str = r#"      *'"method":"tools/call"'*)
        rest=${line#*'"id":'}; id=${rest%%[!0-9]*}
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"tab: 7"}],"isError":false}}\n' "$id" ;;
"#;

    /// Never answers and ignores SIGTERM.
    const NEVER_ANSWERS: &str = "trap '' TERM\nwhile :; do sleep 0.1; done\n";

    /// A fake `browse mcp` that answers initialize, and tools/call when `answer_tabs`, then
    /// ignores stdin close and SIGTERM.
    fn fake_mcp(answer_tabs: bool) -> String {
        let tabs = if answer_tabs { TOOLS_CALL_ARM } else { "" };
        format!(
            "trap '' TERM\nwhile :; do\n  if IFS= read -r line; then\n    case \"$line\" in\n{INITIALIZE_ARM}{tabs}    esac\n  else\n    sleep 0.1\n  fi\ndone\n"
        )
    }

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
        let (reader, writer) = tokio::io::split(client_io);
        open_tab(
            (reader, writer),
            URL,
            Instant::now() + CALL_LIMIT,
            SHUTDOWN_GRACE,
        )
        .await
    }

    /// A `/bin/sh` fake that writes its own pid to a file first, then runs `body`.
    /// Returns the command, the script path and the pid file path.
    fn sh_child(tag: &str, body: &str) -> (Command, PathBuf, PathBuf) {
        let stem = format!("govbr-browse-fake-{}-{tag}", std::process::id());
        let script = std::env::temp_dir().join(format!("{stem}.sh"));
        let pid_file = std::env::temp_dir().join(format!("{stem}.pid"));
        let text = format!("echo $$ > '{}'\n{body}", pid_file.display());
        std::fs::write(&script, text).unwrap();
        let mut command = Command::new("/bin/sh");
        command.arg(&script);
        (command, script, pid_file)
    }

    /// Asserts, within 1 s, that the fake whose pid is in `pid_file` has been killed and reaped.
    async fn assert_fake_gone(pid_file: &Path) {
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let proc = Path::new("/proc").join(pid.trim());
        let until = std::time::Instant::now() + Duration::from_secs(1);
        while proc.exists() && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!proc.exists(), "fake {} survived", pid.trim());
    }

    fn remove(paths: [&Path; 2]) {
        for path in paths {
            let _ = std::fs::remove_file(path);
        }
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
        assert!(!open_with(command, URL, CALL_LIMIT, SHUTDOWN_GRACE).await);
    }

    #[tokio::test]
    async fn silent_child_times_out() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = std::time::Instant::now();
        assert!(
            !open_with(
                command,
                URL,
                Duration::from_millis(300),
                Duration::from_millis(300)
            )
            .await
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn answered_call_is_success_even_when_shutdown_hangs() {
        let (command, script, pid_file) = sh_child("answers-then-hangs", &fake_mcp(true));
        let started = std::time::Instant::now();
        let opened = open_with(
            command,
            URL,
            Duration::from_secs(2),
            Duration::from_millis(300),
        )
        .await;
        let elapsed = started.elapsed();
        assert_fake_gone(&pid_file).await;
        remove([&script, &pid_file]);
        assert!(opened);
        assert!(
            elapsed < Duration::from_millis(2000 + 300 + 1000),
            "{elapsed:?}"
        );
    }

    #[tokio::test]
    async fn initialize_answered_but_tabs_never_answered_fails_within_limits() {
        let (command, script, pid_file) = sh_child("initialize-only", &fake_mcp(false));
        let started = std::time::Instant::now();
        let opened = open_with(
            command,
            URL,
            Duration::from_millis(300),
            Duration::from_millis(300),
        )
        .await;
        let elapsed = started.elapsed();
        assert_fake_gone(&pid_file).await;
        remove([&script, &pid_file]);
        assert!(!opened);
        assert!(
            elapsed < Duration::from_millis(300 + 300 + 1000),
            "{elapsed:?}"
        );
    }

    #[tokio::test]
    async fn child_that_never_answers_fails_within_limits() {
        let (command, script, pid_file) = sh_child("never-answers", NEVER_ANSWERS);
        let started = std::time::Instant::now();
        let opened = open_with(
            command,
            URL,
            Duration::from_millis(500),
            Duration::from_millis(300),
        )
        .await;
        let elapsed = started.elapsed();
        assert_fake_gone(&pid_file).await;
        remove([&script, &pid_file]);
        assert!(!opened);
        assert!(
            elapsed < Duration::from_millis(500 + 300 + 1000),
            "{elapsed:?}"
        );
    }

    #[tokio::test]
    async fn child_that_exits_at_once_fails_fast() {
        let started = std::time::Instant::now();
        let opened = open_with(Command::new("true"), URL, CALL_LIMIT, SHUTDOWN_GRACE).await;
        assert!(!opened);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
