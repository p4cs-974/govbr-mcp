//! Driver real: um `browse mcp` filho por processo, com uma única aba nossa.

use std::process::Stdio;
use std::time::Duration;

use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, Command};
use tokio::time::Instant;

use super::scripts::{self, Destinations, Script};
use super::{DriveError, Driver, RunOutput};

/// Prazo para spawn + initialize do `browse mcp`.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Prazo para `tabs new`.
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// Folga em Rust acima do `timeoutMs` enviado ao Browse.
const EXTRA_TIMEOUT: Duration = Duration::from_secs(3);
/// Prazo para `tabs close` no encerramento.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Prazo para encerrar o cliente MCP antes do kill direto.
const CANCEL_TIMEOUT: Duration = Duration::from_millis(500);
/// Prazo para recolher o processo filho após `start_kill`.
const REAP_LIMIT: Duration = Duration::from_millis(500);
/// Prazo para recolher o filho em `Drop`.
const DROP_REAP_LIMIT: Duration = Duration::from_secs(1);
/// Espera entre tentativas quando uma chamada anterior foi cancelada no meio.
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Cliente do Browse. Uma aba, um filho direto, uma chamada por vez.
pub(crate) struct BrowseDriver {
    tab_id: String,
    destinations: Destinations,
    client: Option<RunningService<RoleClient, ()>>,
    child: Option<Child>,
    dirty_busy: bool,
    open_timeout: Duration,
    extra_timeout: Duration,
    close_timeout: Duration,
}

impl BrowseDriver {
    /// Inicia o `browse mcp --tools execute` com o id da aba fixo para este processo.
    pub(crate) async fn launch(tab_id: String) -> Result<Self, DriveError> {
        let mut command = Command::new("browse");
        command.args(["mcp", "--tools", "execute"]);
        Self::launch_with(
            command,
            tab_id,
            LAUNCH_TIMEOUT,
            OPEN_TIMEOUT,
            EXTRA_TIMEOUT,
            CLOSE_TIMEOUT,
        )
        .await
    }

    async fn launch_with(
        mut command: Command,
        tab_id: String,
        launch_timeout: Duration,
        open_timeout: Duration,
        extra_timeout: Duration,
        close_timeout: Duration,
    ) -> Result<Self, DriveError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(child) = command.spawn() else {
            return Err(DriveError::Unavailable);
        };
        let mut child_guard = ChildGuard(Some(child));
        let (stdout, stdin) = {
            let child = child_guard.0.as_mut().expect("child present");
            match (child.stdout.take(), child.stdin.take()) {
                (Some(stdout), Some(stdin)) => (stdout, stdin),
                _ => {
                    child_guard.kill_and_reap().await;
                    return Err(DriveError::Unavailable);
                }
            }
        };
        match Self::from_io(
            (stdout, stdin),
            tab_id,
            launch_timeout,
            open_timeout,
            extra_timeout,
            close_timeout,
        )
        .await
        {
            Ok(mut driver) => {
                driver.child = child_guard.take();
                Ok(driver)
            }
            Err(err) => {
                child_guard.kill_and_reap().await;
                Err(err)
            }
        }
    }

    async fn from_io<R, W>(
        io: (R, W),
        tab_id: String,
        launch_timeout: Duration,
        open_timeout: Duration,
        extra_timeout: Duration,
        close_timeout: Duration,
    ) -> Result<Self, DriveError>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let client = match tokio::time::timeout(launch_timeout, ().serve(io)).await {
            Ok(Ok(client)) => client,
            _ => return Err(DriveError::Unavailable),
        };
        Ok(Self {
            tab_id,
            destinations: scripts::destinations(),
            client: Some(client),
            child: None,
            dirty_busy: false,
            open_timeout,
            extra_timeout,
            close_timeout,
        })
    }

    async fn run_code(&mut self, code: &str, timeout_ms: u64) -> Result<RunOutput, DriveError> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms) + self.extra_timeout;
        let was_dirty = self.dirty_busy;
        self.dirty_busy = true;

        loop {
            let Some(client) = self.client.as_ref() else {
                self.dirty_busy = false;
                return Err(DriveError::Unavailable);
            };
            let arguments = json!({
                "tab": self.tab_id,
                "code": code,
                "timeoutMs": timeout_ms,
            });
            let params = CallToolRequestParams::new("execute")
                .with_arguments(arguments.as_object().cloned().unwrap_or_default());

            let result = match tokio::time::timeout_at(deadline, client.call_tool(params)).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => {
                    self.dirty_busy = false;
                    return Err(DriveError::Unavailable);
                }
                Err(_) => return Err(DriveError::Timeout),
            };

            let texts: Vec<&str> = result
                .content
                .iter()
                .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
                .collect();
            let drift_blocked = texts
                .iter()
                .any(|t| t.starts_with("Warning: Domain allowlist"));

            if result.is_error == Some(true) {
                let line = first_error_line(&texts);
                if drift_blocked || line.contains("blocked navigate") {
                    self.dirty_busy = false;
                    return Ok(RunOutput {
                        value: Value::Null,
                        drift_blocked: true,
                    });
                }
                if is_tab_lost(&self.tab_id, line) {
                    self.dirty_busy = false;
                    return Err(DriveError::TabLost);
                }
                if line.contains("is busy") {
                    if was_dirty
                        && tokio::time::timeout_at(deadline, tokio::time::sleep(BUSY_RETRY_DELAY))
                            .await
                            .is_ok()
                    {
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(DriveError::Timeout);
                    }
                    self.dirty_busy = false;
                    return Err(DriveError::Protocol);
                }
                if is_execute_timeout(line) {
                    self.dirty_busy = false;
                    return Err(DriveError::Timeout);
                }
                self.dirty_busy = false;
                return Err(DriveError::Protocol);
            }

            self.dirty_busy = false;
            let parsed = result
                .content
                .first()
                .and_then(|c| c.as_text())
                .and_then(|t| extract_govbr_json(&t.text));

            if drift_blocked {
                return Ok(RunOutput {
                    value: parsed.unwrap_or(Value::Null),
                    drift_blocked: true,
                });
            }
            return match parsed {
                Some(value) => Ok(RunOutput {
                    value,
                    drift_blocked: false,
                }),
                None => Err(DriveError::Protocol),
            };
        }
    }
}

impl Driver for BrowseDriver {
    async fn open(&mut self, entry_url: &str, allowed: &[String]) -> Result<(), DriveError> {
        let Some(client) = self.client.as_ref() else {
            return Err(DriveError::Unavailable);
        };
        let arguments = json!({
            "action": "new",
            "id": self.tab_id,
            "group": self.tab_id,
            "url": entry_url,
            "keepOpen": true,
            "newWindow": true,
            "allowedOrigins": allowed,
        });
        let params = CallToolRequestParams::new("tabs")
            .with_arguments(arguments.as_object().cloned().unwrap_or_default());

        let result = match tokio::time::timeout(self.open_timeout, client.call_tool(params)).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => return Err(DriveError::Unavailable),
            Err(_) => return Err(DriveError::Timeout),
        };

        if result.is_error == Some(true) {
            let texts: Vec<&str> = result
                .content
                .iter()
                .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
                .collect();
            let line = first_error_line(&texts);
            if is_tab_lost(&self.tab_id, line) {
                return Err(DriveError::TabLost);
            }
            if is_disconnected_browser(line) {
                return Err(DriveError::Unavailable);
            }
            return Err(DriveError::Protocol);
        }
        Ok(())
    }

    async fn run(&mut self, script: &Script) -> Result<RunOutput, DriveError> {
        let code = script.code(&self.destinations);
        let timeout_ms = script.timeout_ms();
        self.run_code(&code, timeout_ms).await
    }

    async fn close(&mut self) {
        if let Some(client) = self.client.take() {
            let arguments = json!({
                "action": "close",
                "group": self.tab_id,
            });
            let params = CallToolRequestParams::new("tabs")
                .with_arguments(arguments.as_object().cloned().unwrap_or_default());
            let _ = tokio::time::timeout(self.close_timeout, client.call_tool(params)).await;
            let _ = tokio::time::timeout(CANCEL_TIMEOUT, client.cancel()).await;
        }
        if let Some(mut child) = self.child.take() {
            kill_and_reap(&mut child).await;
        }
    }
}

impl Drop for BrowseDriver {
    fn drop(&mut self) {
        drop(self.client.take());
        if let Some(child) = self.child.take() {
            reap_on_drop(child);
        }
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn take(&mut self) -> Option<Child> {
        self.0.take()
    }

    async fn kill_and_reap(&mut self) {
        if let Some(child) = self.0.as_mut() {
            kill_and_reap(child).await;
            self.0 = None;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            reap_on_drop(child);
        }
    }
}

fn reap_on_drop(mut child: Child) {
    let _ = child.start_kill();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let _ = tokio::time::timeout(DROP_REAP_LIMIT, child.wait()).await;
        });
    }
}

/// Mata e recolhe apenas o filho direto; nunca toca o relay nem outros processos.
async fn kill_and_reap(child: &mut Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP_LIMIT, child.wait()).await;
}

/// Linha de erro do Browse: a primeira linha do item 0, sem o prefixo `tab: <dígitos>[ (also used: …)]\n\n`.
/// Seções `Console:` / `Page:` e avisos que vêm depois nunca entram na classificação.
fn error_line(text: &str) -> &str {
    let body = match text.strip_prefix("tab: ") {
        Some(rest) => {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return "";
            }
            let mut after = &rest[digits..];
            if after.starts_with(" (also used: ") {
                match after.find('\n') {
                    Some(idx) => after = &after[idx..],
                    None => return "",
                }
            }
            match after.strip_prefix("\n\n") {
                Some(body) => body,
                None => return "",
            }
        }
        None => text,
    };
    body.lines().next().unwrap_or("")
}

fn first_error_line<'a>(texts: &[&'a str]) -> &'a str {
    texts.first().map_or("", |t| error_line(t))
}

fn is_tab_lost(tab_id: &str, line: &str) -> bool {
    let quoted = format!("`{tab_id}` is gone");
    let bare = format!("{tab_id} is gone");
    line.contains(&quoted) || line.contains(&bare) || line.contains("No tab has the id")
}

fn is_execute_timeout(line: &str) -> bool {
    line.to_ascii_lowercase().contains("timed out") || line.contains("TimeoutError")
}

fn is_disconnected_browser(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("not connected")
        || lower.contains("no browser")
        || lower.contains("extension")
        || lower.contains("relay")
        || lower.contains("pair")
}

/// Extrai só o JSON após `tab: <dígitos>[ (also used: ...)]\n\nGOVBR:`.
fn extract_govbr_json(text: &str) -> Option<Value> {
    let rest = text.strip_prefix("tab: ")?;
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    let after_digits = &rest[digits_len..];
    let after_marker = if let Some(s) = after_digits.strip_prefix("\n\nGOVBR:") {
        s
    } else {
        let also = after_digits.strip_prefix(" (also used: ")?;
        let first_line_end = also.find('\n')?;
        let suffix = &also[..first_line_end];
        if suffix.len() <= 1 || !suffix.ends_with(')') {
            return None;
        }
        also[first_line_end..].strip_prefix("\n\nGOVBR:")?
    };
    let json_line = match after_marker.find('\n') {
        Some(idx) => &after_marker[..idx],
        None => after_marker,
    };
    serde_json::from_str(json_line).ok()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::{CallToolResult, ContentBlock, JsonObject, ServerCapabilities, ServerConfig};
    use rmcp::{ServerHandler, tool, tool_handler, tool_router};
    use tokio::sync::Notify;

    use super::*;

    const TAB_ID: &str = "govbr-mcp-cnis-4242";
    const ENTRY_URL: &str = "https://meu.inss.gov.br/";
    const INITIALIZE_ARM: &str = r#"      *'"method":"initialize"'*)
        rest=${line#*'"id":'}; id=${rest%%[!0-9]*}
        printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"0"}}}\n' "$id" ;;
"#;
    const NEVER_ANSWERS: &str = "trap '' TERM\nwhile :; do sleep 0.1; done\n";

    fn fake_mcp_init_only() -> String {
        format!(
            "trap '' TERM\nwhile :; do\n  if IFS= read -r line; then\n    case \"$line\" in\n{INITIALIZE_ARM}    esac\n  else\n    sleep 0.1\n  fi\ndone\n"
        )
    }

    #[derive(Clone, Default)]
    struct FakeBrowse {
        seen_tabs: Arc<Mutex<Vec<JsonObject>>>,
        seen_execute: Arc<Mutex<Vec<JsonObject>>>,
        tabs_reply: Arc<Mutex<Option<CallToolResult>>>,
        execute_reply: Arc<Mutex<Option<CallToolResult>>>,
        tab_busy: Arc<AtomicBool>,
        block_first_execute: Arc<AtomicBool>,
        unblock_execute: Arc<Notify>,
    }

    impl FakeBrowse {
        fn with_execute_reply(result: CallToolResult) -> Self {
            Self {
                execute_reply: Arc::new(Mutex::new(Some(result))),
                ..Default::default()
            }
        }

        fn with_tabs_reply(result: CallToolResult) -> Self {
            Self {
                tabs_reply: Arc::new(Mutex::new(Some(result))),
                ..Default::default()
            }
        }
    }

    #[tool_router]
    impl FakeBrowse {
        #[tool]
        async fn tabs(&self, Parameters(args): Parameters<JsonObject>) -> CallToolResult {
            self.seen_tabs.lock().unwrap().push(args);
            if let Some(reply) = self.tabs_reply.lock().unwrap().clone() {
                return reply;
            }
            CallToolResult::success(vec![ContentBlock::text(r#"{"tab":123}"#)])
        }

        #[tool]
        async fn execute(&self, Parameters(args): Parameters<JsonObject>) -> CallToolResult {
            self.seen_execute.lock().unwrap().push(args);
            if self.block_first_execute.swap(false, Ordering::SeqCst) {
                self.tab_busy.store(true, Ordering::SeqCst);
                self.unblock_execute.notified().await;
                self.tab_busy.store(false, Ordering::SeqCst);
                return CallToolResult::success(vec![ContentBlock::text(
                    "tab: 123\n\nGOVBR:{\"after_block\":true}",
                )]);
            }
            if self.tab_busy.load(Ordering::SeqCst) {
                return CallToolResult::error(vec![ContentBlock::text(
                    "govbr-mcp-cnis-4242 is busy: another call is running in that tab.",
                )]);
            }
            if let Some(reply) = self.execute_reply.lock().unwrap().clone() {
                return reply;
            }
            CallToolResult::success(vec![ContentBlock::text(
                "tab: 123\n\nGOVBR:{\"o\":\"blank\"}",
            )])
        }
    }

    #[tool_handler]
    impl ServerHandler for FakeBrowse {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }
    }

    async fn connect_fake(fake: FakeBrowse) -> BrowseDriver {
        connect_fake_with_timeouts(
            fake,
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_millis(200),
        )
        .await
    }

    async fn connect_fake_with_timeouts(
        fake: FakeBrowse,
        open_timeout: Duration,
        extra_timeout: Duration,
        close_timeout: Duration,
    ) -> BrowseDriver {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            if let Ok(server) = fake.serve(server_io).await {
                let _ = server.waiting().await;
            }
        });
        let (reader, writer) = tokio::io::split(client_io);
        BrowseDriver::from_io(
            (reader, writer),
            TAB_ID.to_string(),
            Duration::from_secs(2),
            open_timeout,
            extra_timeout,
            close_timeout,
        )
        .await
        .expect("fake browse should initialize")
    }

    fn sh_child(tag: &str, body: &str) -> (Command, PathBuf, PathBuf) {
        let stem = format!("govbr-auto-browser-{}-{tag}", std::process::id());
        let script = std::env::temp_dir().join(format!("{stem}.sh"));
        let pid_file = std::env::temp_dir().join(format!("{stem}.pid"));
        let text = format!("echo $$ > '{}'\n{body}", pid_file.display());
        std::fs::write(&script, text).unwrap();
        let mut command = Command::new("/bin/sh");
        command.arg(&script);
        (command, script, pid_file)
    }

    async fn read_pid(pid_file: &Path) -> String {
        let until = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            if let Ok(contents) = std::fs::read_to_string(pid_file) {
                let trimmed = contents.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
            assert!(std::time::Instant::now() < until, "pid file not written");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn assert_pid_gone(pid: &str) {
        let proc = Path::new("/proc").join(pid);
        let until = std::time::Instant::now() + Duration::from_secs(1);
        while proc.exists() && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!proc.exists(), "child {pid} survived");
    }

    fn remove(paths: [&Path; 2]) {
        for path in paths {
            let _ = std::fs::remove_file(path);
        }
    }

    #[tokio::test]
    async fn open_sends_exact_tabs_new_args() {
        let fake = FakeBrowse::default();
        let mut driver = connect_fake(fake.clone()).await;
        let allowed = vec![
            "https://meu.inss.gov.br".to_string(),
            "https://sso.acesso.gov.br".to_string(),
        ];

        driver.open(ENTRY_URL, &allowed).await.unwrap();

        let seen = fake.seen_tabs.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            Value::Object(seen[0].clone()),
            json!({
                "action": "new",
                "id": TAB_ID,
                "group": TAB_ID,
                "url": ENTRY_URL,
                "keepOpen": true,
                "newWindow": true,
                "allowedOrigins": allowed,
            })
        );
    }

    #[tokio::test]
    async fn close_sends_exact_tabs_close_args() {
        let fake = FakeBrowse::default();
        let mut driver = connect_fake(fake.clone()).await;

        driver.close().await;

        let seen = fake.seen_tabs.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            Value::Object(seen[0].clone()),
            json!({
                "action": "close",
                "group": TAB_ID,
            })
        );
    }

    #[tokio::test]
    async fn execute_sends_exact_args() {
        let fake = FakeBrowse::default();
        let mut driver = connect_fake(fake.clone()).await;

        let out = driver.run_code("return \"GOVBR:1\"", 8000).await.unwrap();
        assert_eq!(out.value, json!({ "o": "blank" }));
        assert!(!out.drift_blocked);

        let seen = fake.seen_execute.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            Value::Object(seen[0].clone()),
            json!({
                "tab": TAB_ID,
                "code": "return \"GOVBR:1\"",
                "timeoutMs": 8000,
            })
        );
    }

    #[tokio::test]
    async fn extracts_govbr_json_and_discards_canaries() {
        let fake = FakeBrowse::with_execute_reply(CallToolResult::success(vec![
            ContentBlock::text(
                "tab: 123\n\nGOVBR:{\"o\":\"blank\"}\n\nConsole:\nCANARY_CONSOLE_SECRET\n\nPage: moved from https://meu.inss.gov.br/CANARY_URL to https://meu.inss.gov.br/CANARY_OTHER",
            ),
            ContentBlock::text("CANARY_EXTRA_ITEM"),
        ]));
        let mut driver = connect_fake(fake).await;

        let out = driver.run_code("observe", 5000).await.unwrap();
        assert_eq!(out.value, json!({ "o": "blank" }));
        assert!(!out.drift_blocked);
        let serialized = out.value.to_string();
        assert!(!serialized.contains("CANARY"));

        let fake_popup = FakeBrowse::with_execute_reply(CallToolResult::success(vec![
            ContentBlock::text(
                "tab: 123 (also used: 456)\n\nGOVBR:{\"k\":\"clicked\",\"d\":true}\n\nPage: 1 new tab; CANARY_POPUP",
            ),
            ContentBlock::text("CANARY_ITEM_TWO"),
        ]));
        let mut driver_popup = connect_fake(fake_popup).await;
        let out_popup = driver_popup.run_code("click", 5000).await.unwrap();
        assert_eq!(out_popup.value, json!({ "k": "clicked", "d": true }));
        assert!(!out_popup.drift_blocked);
        assert!(!out_popup.value.to_string().contains("CANARY"));
    }

    #[tokio::test]
    async fn warning_domain_allowlist_sets_drift_blocked() {
        let fake = FakeBrowse::with_execute_reply(CallToolResult::success(vec![
            ContentBlock::text("tab: 123\n\nGOVBR:{\"k\":\"clicked\"}"),
            ContentBlock::text(
                "Warning: Domain allowlist: tab 123 started to navigate to https://evil.example/CANARY",
            ),
        ]));
        let mut driver = connect_fake(fake).await;

        let out = driver.run_code("click", 5000).await.unwrap();
        assert!(out.drift_blocked);
        assert_eq!(out.value, json!({ "k": "clicked" }));

        let fake_no_json = FakeBrowse::with_execute_reply(CallToolResult::success(vec![
            ContentBlock::text("tab: 123\n\nundefined"),
            ContentBlock::text("Warning: Domain allowlist: blocked"),
        ]));
        let mut driver_no_json = connect_fake(fake_no_json).await;
        let out_no_json = driver_no_json.run_code("click", 5000).await.unwrap();
        assert!(out_no_json.drift_blocked);
        assert_eq!(out_no_json.value, Value::Null);
    }

    #[tokio::test]
    async fn blocked_navigate_error_sets_drift_blocked() {
        let fake = FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
            "tab: 123\n\nError: browse blocked navigate: https://evil.example/CANARY",
        )]));
        let mut driver = connect_fake(fake).await;

        let out = driver.run_code("goto", 5000).await.unwrap();
        assert!(out.drift_blocked);
        assert_eq!(out.value, Value::Null);
    }

    #[tokio::test]
    async fn timeout_error_with_domain_allowlist_warning_sets_drift_blocked() {
        let fake = FakeBrowse::with_execute_reply(CallToolResult::error(vec![
            ContentBlock::text("tab: 123\n\nError: execute timed out after 12000 ms"),
            ContentBlock::text(
                "Warning: Domain allowlist: tab 123 started to navigate to https://evil.example/CANARY",
            ),
        ]));
        let mut driver = connect_fake(fake).await;

        let out = driver.run_code("click", 5000).await.unwrap();
        assert!(out.drift_blocked);
        assert_eq!(out.value, Value::Null);
    }

    #[tokio::test]
    async fn execute_timeout_error_maps_to_timeout() {
        for msg in [
            "tab: 123\n\nError: execute timed out after 12000 ms",
            "tab: 123\n\nTimeoutError: locator.click: Timeout 5000ms exceeded.",
        ] {
            let fake =
                FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
                    msg,
                )]));
            let mut driver = connect_fake(fake).await;

            assert_eq!(
                driver.run_code("click", 5000).await.err(),
                Some(DriveError::Timeout)
            );
        }
    }

    #[tokio::test]
    async fn closed_tab_errors_map_to_tab_lost() {
        for msg in [
            "`govbr-mcp-cnis-4242` is gone (the tab was closed in the browser).",
            "govbr-mcp-cnis-4242 is gone",
            "No tab has the id `govbr-mcp-cnis-4242`.",
        ] {
            let fake =
                FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
                    msg,
                )]));
            let mut driver = connect_fake(fake).await;
            assert_eq!(
                driver.run_code("observe", 5000).await.err(),
                Some(DriveError::TabLost)
            );
        }
    }

    #[tokio::test]
    async fn unrelated_is_gone_message_is_not_classified_as_tab_lost() {
        let fake = FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
            "tab: 123\n\nError: something is gone in page script",
        )]));
        let mut driver = connect_fake(fake).await;
        assert_eq!(
            driver.run_code("observe", 5000).await.err(),
            Some(DriveError::Protocol)
        );
    }

    #[test]
    fn error_line_is_first_line_of_item_zero_after_tab_prefix() {
        assert_eq!(error_line("tab: 12\n\nError: a\nstack"), "Error: a");
        assert_eq!(
            error_line("tab: 12 (also used: 3)\n\nNo tab has the id x"),
            "No tab has the id x"
        );
        assert_eq!(error_line("tab: x\n\nError: a"), "");
        assert_eq!(error_line("tab: 12\nError: a"), "");
        assert_eq!(
            error_line("Relay is not connected"),
            "Relay is not connected"
        );
    }

    #[tokio::test]
    async fn console_and_page_sections_never_change_classification() {
        let noise = "\n\nConsole:\nis gone\n`govbr-mcp-cnis-4242` is gone\nNo tab has the id `govbr-mcp-cnis-4242`\nis busy\nblocked navigate\ntimed out\nTimeoutError\n\nPage: moved from https://meu.inss.gov.br/a to https://meu.inss.gov.br/b; 1 navigation (`govbr-mcp-cnis-4242` is gone)";

        // Erro real sem classificação própria + seções com as frases de erro: Protocol, sem drift.
        let fake = FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
            format!("tab: 123\n\nError: synthetic boom{noise}"),
        )]));
        let mut driver = connect_fake(fake).await;
        assert_eq!(
            driver.run_code("observe", 5000).await.err(),
            Some(DriveError::Protocol)
        );

        // Mesmo com as frases em itens separados: não viram drift nem TabLost.
        let fake_items = FakeBrowse::with_execute_reply(CallToolResult::error(vec![
            ContentBlock::text("tab: 123\n\nError: synthetic boom"),
            ContentBlock::text(
                "Page: moved from https://meu.inss.gov.br/a to https://meu.inss.gov.br/b; blocked navigate, `govbr-mcp-cnis-4242` is gone",
            ),
            ContentBlock::text("Console:\nNo tab has the id `govbr-mcp-cnis-4242`\nTimeoutError"),
        ]));
        let mut driver_items = connect_fake(fake_items).await;
        assert_eq!(
            driver_items.run_code("observe", 5000).await.err(),
            Some(DriveError::Protocol)
        );

        // Sucesso com Console: que contém frases de erro: resultado normal, sem drift.
        let fake_ok = FakeBrowse::with_execute_reply(CallToolResult::success(vec![
            ContentBlock::text(format!("tab: 123\n\nGOVBR:{{\"o\":\"blank\"}}{noise}")),
            ContentBlock::text(
                "Page: moved from https://meu.inss.gov.br/a to https://meu.inss.gov.br/b; Warning: Domain allowlist",
            ),
        ]));
        let mut driver_ok = connect_fake(fake_ok).await;
        let out = driver_ok.run_code("observe", 5000).await.unwrap();
        assert_eq!(out.value, json!({ "o": "blank" }));
        assert!(!out.drift_blocked);

        // A linha de erro real continua classificando, mesmo com ruído depois dela.
        let cases: [(&str, Option<DriveError>); 3] = [
            (
                "tab: 123\n\nError: `govbr-mcp-cnis-4242` is gone (closed).\n\nConsole:\nis busy",
                Some(DriveError::TabLost),
            ),
            (
                "tab: 123 (also used: 456)\n\nError: `govbr-mcp-cnis-4242` is gone (closed).",
                Some(DriveError::TabLost),
            ),
            (
                "tab: 123\n\nError: execute timed out after 12000 ms\n\nConsole:\n`govbr-mcp-cnis-4242` is gone",
                Some(DriveError::Timeout),
            ),
        ];
        for (msg, expected) in cases {
            let fake =
                FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
                    msg,
                )]));
            let mut driver = connect_fake(fake).await;
            assert_eq!(
                driver.run_code("observe", 5000).await.err(),
                expected,
                "{msg}"
            );
        }

        let fake_blocked = FakeBrowse::with_execute_reply(CallToolResult::error(vec![
            ContentBlock::text(
                "tab: 123\n\nError: browse blocked navigate: tab 123 has a domain allowlist\n\nConsole:\n`govbr-mcp-cnis-4242` is gone",
            ),
        ]));
        let mut driver_blocked = connect_fake(fake_blocked).await;
        let blocked = driver_blocked.run_code("goto", 5000).await.unwrap();
        assert!(blocked.drift_blocked);
        assert_eq!(blocked.value, Value::Null);

        // Open: frases de Console: na resposta do `tabs new` não viram TabLost nem Unavailable.
        let fake_open = FakeBrowse::with_tabs_reply(CallToolResult::error(vec![
            ContentBlock::text("invalid arguments"),
            ContentBlock::text(
                "Console:\nNo tab has the id `govbr-mcp-cnis-4242`\nRelay is not connected",
            ),
        ]));
        let mut driver_open = connect_fake(fake_open).await;
        assert_eq!(
            driver_open.open(ENTRY_URL, &[]).await,
            Err(DriveError::Protocol)
        );
    }

    #[tokio::test]
    async fn first_error_line_and_tab_id_scoped_is_tab_lost_combine() {
        let fake_lost =
            FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
                "tab: 123\n\nError: `govbr-mcp-cnis-4242` is gone\n\nConsole:\nis busy",
            )]));
        let mut driver_lost = connect_fake(fake_lost).await;
        assert_eq!(
            driver_lost.run_code("observe", 5000).await.err(),
            Some(DriveError::TabLost)
        );

        let fake_generic = FakeBrowse::with_execute_reply(CallToolResult::error(vec![
            ContentBlock::text(
                "tab: 123\n\nError: something is gone\n\nConsole:\nNo tab has the id `govbr-mcp-cnis-4242`",
            ),
        ]));
        let mut driver_generic = connect_fake(fake_generic).await;
        assert_eq!(
            driver_generic.run_code("observe", 5000).await.err(),
            Some(DriveError::Protocol)
        );
    }

    #[tokio::test]
    async fn drift_comes_only_from_domain_allowlist_warning_items() {
        let fake = FakeBrowse::with_execute_reply(CallToolResult::success(vec![
            ContentBlock::text("tab: 123\n\nGOVBR:{\"k\":\"clicked\"}"),
            ContentBlock::text("Console:\nWarning: Domain allowlist: tab 123 started to navigate"),
        ]));
        let mut driver = connect_fake(fake).await;
        let out = driver.run_code("click", 5000).await.unwrap();
        assert!(!out.drift_blocked);
        assert_eq!(out.value, json!({ "k": "clicked" }));
    }

    #[tokio::test]
    async fn busy_tab_errors_and_recovers_after_cancelled_run() {
        let fake = FakeBrowse::default();
        fake.block_first_execute.store(true, Ordering::SeqCst);
        let mut driver = connect_fake_with_timeouts(
            fake.clone(),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_millis(200),
        )
        .await;

        // Cancela a primeira chamada no meio para deixar `dirty_busy = true`.
        let cancelled =
            tokio::time::timeout(Duration::from_millis(50), driver.run_code("slow", 2000)).await;
        assert!(cancelled.is_err());

        // Libera a aba depois de uma resposta inicial de "is busy".
        let unblock = fake.unblock_execute.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            unblock.notify_one();
        });

        let recovered = driver.run_code("retry", 2000).await.unwrap();
        assert_eq!(recovered.value, json!({ "o": "blank" }));
        assert!(!recovered.drift_blocked);

        // Quando não está sujo, `is busy` vira `DriveError::Protocol` imediato.
        fake.tab_busy.store(true, Ordering::SeqCst);
        assert_eq!(
            driver.run_code("conflict", 2000).await.err(),
            Some(DriveError::Protocol)
        );

        // Quando está sujo e continua ocupado até o prazo expirar, devolve Timeout.
        let mut short_driver = connect_fake_with_timeouts(
            fake.clone(),
            Duration::from_secs(2),
            Duration::from_millis(80),
            Duration::from_millis(100),
        )
        .await;
        fake.tab_busy.store(false, Ordering::SeqCst);
        fake.block_first_execute.store(true, Ordering::SeqCst);
        assert!(
            tokio::time::timeout(
                Duration::from_millis(30),
                short_driver.run_code("slow", 200),
            )
            .await
            .is_err()
        );
        assert_eq!(
            short_driver.run_code("still-busy", 50).await.err(),
            Some(DriveError::Timeout)
        );
        assert!(short_driver.dirty_busy);
        let unblock_short = fake.unblock_execute.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            unblock_short.notify_one();
        });
        let recovered_after_timeout = short_driver.run_code("recover", 500).await.unwrap();
        assert_eq!(recovered_after_timeout.value, json!({ "o": "blank" }));
        assert!(!short_driver.dirty_busy);
    }

    #[tokio::test]
    async fn other_is_error_and_missing_govbr_prefix_return_protocol() {
        let fake_err =
            FakeBrowse::with_execute_reply(CallToolResult::error(vec![ContentBlock::text(
                "tab: 123\n\nError: synthetic boom",
            )]));
        let mut driver_err = connect_fake(fake_err).await;
        assert_eq!(
            driver_err.run_code("observe", 5000).await.err(),
            Some(DriveError::Protocol)
        );

        let fake_plain =
            FakeBrowse::with_execute_reply(CallToolResult::success(vec![ContentBlock::text(
                "tab: 123\n\n{\"o\":\"blank\"}",
            )]));
        let mut driver_plain = connect_fake(fake_plain).await;
        assert_eq!(
            driver_plain.run_code("observe", 5000).await.err(),
            Some(DriveError::Protocol)
        );

        assert!(extract_govbr_json("not-tab: 1\n\nGOVBR:{}").is_none());
        assert!(extract_govbr_json("tab: abc\n\nGOVBR:{}").is_none());
        assert!(extract_govbr_json("tab: 123 (also used: )\n\nGOVBR:{}").is_none());
        assert!(extract_govbr_json("tab: 123\n\nGOVBR:not-json").is_none());
    }

    #[tokio::test]
    async fn disconnected_browser_on_tabs_new_returns_unavailable() {
        for msg in [
            "Relay is not connected",
            "No browser connected",
            "Chrome extension disconnected",
            "Please pair a browser first",
        ] {
            let fake =
                FakeBrowse::with_tabs_reply(CallToolResult::error(vec![ContentBlock::text(msg)]));
            let mut driver = connect_fake(fake).await;
            assert_eq!(
                driver.open(ENTRY_URL, &[]).await,
                Err(DriveError::Unavailable)
            );
        }

        let fake_lost =
            FakeBrowse::with_tabs_reply(CallToolResult::error(vec![ContentBlock::text(
                "No tab has the id `govbr-mcp-cnis-4242`.",
            )]));
        let mut driver_lost = connect_fake(fake_lost).await;
        assert_eq!(
            driver_lost.open(ENTRY_URL, &[]).await,
            Err(DriveError::TabLost)
        );

        let fake_other =
            FakeBrowse::with_tabs_reply(CallToolResult::error(vec![ContentBlock::text(
                "invalid arguments",
            )]));
        let mut driver_other = connect_fake(fake_other).await;
        assert_eq!(
            driver_other.open(ENTRY_URL, &[]).await,
            Err(DriveError::Protocol)
        );
    }

    #[tokio::test]
    async fn hung_child_times_out_and_is_reaped() {
        // Nunca responde ao initialize -> Unavailable e recolhe o filho.
        let (cmd_init, script_init, pid_init) = sh_child("hung-init", NEVER_ANSWERS);
        let started = std::time::Instant::now();
        let res = BrowseDriver::launch_with(
            cmd_init,
            TAB_ID.to_string(),
            Duration::from_millis(250),
            Duration::from_millis(250),
            Duration::from_millis(100),
            Duration::from_millis(100),
        )
        .await;
        assert!(matches!(res, Err(DriveError::Unavailable)));
        assert!(started.elapsed() < Duration::from_secs(2));
        let pid = read_pid(&pid_init).await;
        assert_pid_gone(&pid).await;
        remove([&script_init, &pid_init]);

        // Responde initialize, mas nunca responde execute -> Timeout e Drop recolhe.
        let (cmd_exec, script_exec, pid_exec) = sh_child("hung-exec", &fake_mcp_init_only());
        let mut driver = BrowseDriver::launch_with(
            cmd_exec,
            TAB_ID.to_string(),
            Duration::from_secs(2),
            Duration::from_millis(250),
            Duration::from_millis(100),
            Duration::from_millis(100),
        )
        .await
        .expect("init-only fake should initialize");
        let exec_pid = read_pid(&pid_exec).await;

        let started_exec = std::time::Instant::now();
        let exec_res = driver.run_code("observe", 100).await;
        assert_eq!(exec_res.err(), Some(DriveError::Timeout));
        assert!(started_exec.elapsed() < Duration::from_secs(2));

        drop(driver);
        assert_pid_gone(&exec_pid).await;
        remove([&script_exec, &pid_exec]);

        // Cancelamento no meio de initialize também mata e recolhe o filho.
        let (cmd_cancel, script_cancel, pid_cancel) = sh_child("cancel-init", NEVER_ANSWERS);
        {
            let launch_fut = BrowseDriver::launch_with(
                cmd_cancel,
                TAB_ID.to_string(),
                Duration::from_secs(10),
                Duration::from_millis(250),
                Duration::from_millis(100),
                Duration::from_millis(100),
            );
            tokio::pin!(launch_fut);
            tokio::select! {
                _ = &mut launch_fut => panic!("launch_with finished on hung init"),
                _ = read_pid(&pid_cancel) => {}
            }
        }
        let pid = read_pid(&pid_cancel).await;
        assert_pid_gone(&pid).await;
        remove([&script_cancel, &pid_cancel]);
    }

    #[tokio::test]
    async fn missing_binary_returns_unavailable() {
        let command = Command::new("/nonexistent/browse");
        let res = BrowseDriver::launch_with(
            command,
            TAB_ID.to_string(),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .await;
        assert!(matches!(res, Err(DriveError::Unavailable)));
    }

    #[tokio::test]
    async fn drop_kills_and_reaps_only_direct_child() {
        let mut bystander = Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let bystander_pid = bystander.id().unwrap().to_string();

        let (cmd, script, pid_file) = sh_child("drop-reap", &fake_mcp_init_only());
        let driver = BrowseDriver::launch_with(
            cmd,
            TAB_ID.to_string(),
            Duration::from_secs(2),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_millis(100),
        )
        .await
        .expect("init-only fake should initialize");
        let child_pid = read_pid(&pid_file).await;

        drop(driver);
        assert_pid_gone(&child_pid).await;
        remove([&script, &pid_file]);

        assert!(
            Path::new("/proc").join(&bystander_pid).exists(),
            "bystander process must not be killed"
        );
        let _ = bystander.start_kill();
        let _ = bystander.wait().await;
    }
}
