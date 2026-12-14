use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PROTOCOL: &str = "2025-06-18";
const USAGE: &str =
    "uso: govbr-mcp [--browse] [--automate-cnis] [--cnis-pdf CAMINHO | --pick-cnis]\n";
const REPLY: Duration = Duration::from_secs(10);
const SCHEMA_REFUSAL: &str = "failed to deserialize parameters";

const FAKE_BROWSE_SH: &str = r#"#!/bin/sh
d="$GOVBR_FAKE_BROWSE_STATE"
printf '%s\n' "$*" >> "$d/browse.args"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$d/rpc.jsonl"
  case "$line" in
    *'"method":"initialize"'*)
      rest=${line#*'"id":'}; id=${rest%%[!0-9]*}
      printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" '{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake-browse","version":"0"}}'
      ;;
    *'"method":"tools/call"'*)
      rest=${line#*'"id":'}; id=${rest%%[!0-9]*}
      case "$line" in
        *'"name":"tabs"'*)
          case "$line" in
            *'"action":"close"'*)
              printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" '{"content":[{"type":"text","text":"{\"closed\":[1]}"}],"structuredContent":{"closed":[1]},"isError":false}'
              ;;
            *)
              printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" '{"content":[{"type":"text","text":"{\"tab\":1}"}],"structuredContent":{"tab":1},"isError":false}'
              ;;
          esac
          ;;
        *'"name":"execute"'*)
          reply='{"content":[{"type":"text","text":"tab: 1\n\nGOVBR:{\"o\":\"sign_in\"}"}],"isError":false}'
          if [ -f "$d/execute.result" ]; then IFS= read -r reply < "$d/execute.result"; fi
          printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$reply"
          ;;
      esac
      ;;
  esac
done
"#;

fn synthetic_pdf(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("automation-stdio-pdfs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let body = "BT /F1 12 Tf 50 750 Td (CNIS) Tj ET\nBT /F1 12 Tf 50 730 Td (Extrato Previdenciario) Tj ET\n";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{body}endstream", body.len()),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let xref = pdf.len();
    pdf += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        pdf += &format!("{offset:010} 00000 n \n");
    }
    pdf += &format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    std::fs::write(&path, pdf).unwrap();
    path
}

struct FakeBrowseRig {
    bin_dir: PathBuf,
    state_dir: PathBuf,
}

impl FakeBrowseRig {
    fn new(name: &str, with_browse: bool) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("automation-stdio")
            .join(name);
        let _ = std::fs::remove_dir_all(&root);
        let bin_dir = root.join("bin");
        let state_dir = root.join("state");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        if with_browse {
            let browse_path = bin_dir.join("browse");
            std::fs::write(&browse_path, FAKE_BROWSE_SH).unwrap();
            std::fs::set_permissions(&browse_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { bin_dir, state_dir }
    }

    /// Makes the fake browse answer every `execute` with this JSON-RPC `result` (default: sign_in).
    fn script_execute(&self, result: &str) {
        std::fs::write(self.state_dir.join("execute.result"), format!("{result}\n")).unwrap();
    }

    fn rpc_calls(&self) -> Vec<Value> {
        let path = self.state_dir.join("rpc.jsonl");
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("valid JSON-RPC request in rpc.jsonl"))
            .collect()
    }

    fn tool_calls(&self, tool: &str, action: &str) -> Vec<Value> {
        self.rpc_calls()
            .into_iter()
            .filter(|msg| {
                msg["method"] == "tools/call"
                    && msg["params"]["name"] == tool
                    && msg["params"]["arguments"]["action"] == action
            })
            .map(|msg| msg["params"]["arguments"].clone())
            .collect()
    }
}

struct Wire {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    next_id: u64,
}

impl Wire {
    fn spawn(args: &[&str], rig: Option<&FakeBrowseRig>, extra_env: &[(&str, &str)]) -> Self {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(rig) = rig {
            command
                .env("PATH", &rig.bin_dir)
                .env("GOVBR_FAKE_BROWSE_STATE", &rig.state_dir);
        }
        for (k, v) in extra_env {
            command.env(k, v);
        }
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        });
        Self {
            child,
            stdin,
            lines,
            stderr: Some(stderr),
            next_id: 1,
        }
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + REPLY;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no response to {method}"));
            let msg: Value = serde_json::from_str(&line).expect("stdout line is JSON");
            if msg["id"] == json!(id) {
                return msg;
            }
        }
    }

    fn initialize(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "automation-stdio-test", "version": "0" }
            }),
        );
        self.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        init
    }

    fn tools(&mut self) -> Vec<Value> {
        self.request("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let reply = self.call(name, arguments.clone());
        assert!(
            reply.get("error").is_none() && reply["result"]["isError"] != json!(true),
            "{name} {arguments} failed: {reply}"
        );
        reply["result"]["structuredContent"].clone()
    }

    /// The tool is not in the router: rmcp answers with JSON-RPC invalid params, message "tool not found".
    fn assert_tool_missing(&mut self, name: &str, arguments: Value) {
        let reply = self.call(name, arguments.clone());
        assert_eq!(
            reply["error"]["code"],
            json!(-32602),
            "{name} {arguments} was not refused as a missing tool: {reply}"
        );
        assert_eq!(
            reply["error"]["message"],
            json!("tool not found"),
            "{name} {arguments}: {reply}"
        );
    }

    /// The schema refused the arguments: rmcp answers with a tool result marked isError whose text
    /// starts with the serde failure prefix, not with a JSON-RPC error and not with a tool outcome.
    fn assert_schema_rejected(&mut self, name: &str, arguments: Value) {
        let reply = self.call(name, arguments.clone());
        assert!(
            reply.get("error").is_none(),
            "{name} {arguments} got a JSON-RPC error instead of a schema refusal: {reply}"
        );
        assert_eq!(
            reply["result"]["isError"],
            json!(true),
            "{name} {arguments} was not refused: {reply}"
        );
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.starts_with(SCHEMA_REFUSAL),
            "{name} {arguments} refused for another reason: {reply}"
        );
    }

    fn finish(mut self) -> (Option<i32>, Vec<u8>) {
        drop(self.stdin.take());
        while self.lines.recv_timeout(REPLY).is_ok() {}
        let code = self.child.wait().unwrap().code();
        let stderr = self.stderr.take().unwrap().join().unwrap();
        (code, stderr)
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn without_automate_flag_hides_and_refuses_cnis_automation() {
    let pdf = synthetic_pdf("no-auto.pdf");
    let pdf_arg = pdf.to_str().unwrap();
    let modes: [Vec<&str>; 4] = [
        vec![],
        vec!["--browse"],
        vec!["--cnis-pdf", pdf_arg],
        vec!["--pick-cnis"],
    ];
    for args in modes {
        let mut wire = Wire::spawn(&args, None, &[]);
        let init = wire.initialize();
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(
            !instructions.contains("cnis_automation"),
            "{args:?} instructions leaked cnis_automation: {instructions}"
        );

        let tools = wire.tools();
        let names: Vec<String> = tools
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert!(
            !names.iter().any(|n| n == "cnis_automation"),
            "{args:?} listed cnis_automation: {names:?}"
        );
        let guide = tools.iter().find(|t| t["name"] == "guide_cnis").unwrap();
        let guide_desc = guide["description"].as_str().unwrap();
        assert!(
            !guide_desc.contains("cnis_automation"),
            "{args:?} guide_cnis leaked cnis_automation: {guide_desc}"
        );
        assert!(
            guide_desc.contains("primeira pessoa"),
            "{args:?} guide_cnis lacks the first-person voice rule: {guide_desc}"
        );

        wire.assert_tool_missing("cnis_automation", json!({ "action": "status" }));
        let (code, _) = wire.finish();
        assert_eq!(code, Some(0), "{args:?}");
    }
}

#[test]
fn with_automate_flag_exposes_tool_and_instructions_in_all_combos() {
    let pdf = synthetic_pdf("with-auto.pdf");
    let pdf_arg = pdf.to_str().unwrap();
    let base_plus = [
        "cnis_automation",
        "guide_cnis",
        "open_service",
        "search_services",
    ];
    let all_plus = [
        "cnis_automation",
        "cnis_summary",
        "guide_cnis",
        "open_service",
        "search_services",
    ];
    let modes: [(Vec<&str>, &[&str]); 4] = [
        (vec!["--automate-cnis"], &base_plus),
        (vec!["--browse", "--automate-cnis"], &base_plus),
        (vec!["--automate-cnis", "--cnis-pdf", pdf_arg], &all_plus),
        (vec!["--automate-cnis", "--pick-cnis"], &all_plus),
    ];
    for (args, expected) in modes {
        let mut wire = Wire::spawn(&args, None, &[]);
        let init = wire.initialize();
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(
            instructions.contains("cnis_automation"),
            "{args:?} instructions missing cnis_automation: {instructions}"
        );
        assert!(
            instructions.contains("Para o extrato CNIS, use cnis_automation primeiro"),
            "{args:?} instructions did not route to cnis_automation first: {instructions}"
        );
        assert!(
            !instructions.contains("Para o extrato CNIS, use guide_cnis"),
            "{args:?} instructions still routed CNIS to guide_cnis first: {instructions}"
        );
        for required in [
            "action start",
            "action resume",
            "choice_required",
            "vinculos_contribuicoes_remuneracoes",
            "salary_confirmed=true",
            "action download",
            "action stop",
            "guide_cnis",
            "janela própria do govbr-mcp",
            "Se uma chamada for cancelada, action status mostra cancelled",
        ] {
            assert!(
                instructions.contains(required),
                "{args:?} instructions missing {required:?}: {instructions}"
            );
        }
        assert!(
            !instructions.contains("Ao terminar ou interromper, chame action stop."),
            "{args:?} instructions kept the old stop rule: {instructions}"
        );

        let tools = wire.tools();
        let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        names.sort();
        assert_eq!(names, expected, "{args:?}");

        let guide_tool = tools.iter().find(|t| t["name"] == "guide_cnis").unwrap();
        let guide_desc = guide_tool["description"].as_str().unwrap();
        assert!(
            guide_desc.contains("Prefira cnis_automation"),
            "{args:?} guide_cnis description does not prefer cnis_automation: {guide_desc}"
        );
        assert!(
            guide_desc.contains("primeira pessoa"),
            "{args:?} guide_cnis lacks the first-person voice rule: {guide_desc}"
        );

        let auto_tool = tools
            .iter()
            .find(|t| t["name"] == "cnis_automation")
            .unwrap();
        let auto_desc = auto_tool["description"].as_str().unwrap();
        assert!(
            !auto_desc.contains("Automação opcional"),
            "{args:?} cnis_automation description still says optional: {auto_desc}"
        );
        assert!(
            auto_desc.contains("action stop"),
            "{args:?} cnis_automation description missing action stop: {auto_desc}"
        );
        assert!(
            auto_desc.contains("separada das abas do usuário"),
            "{args:?} cnis_automation description lacks the window sentence: {auto_desc}"
        );
        assert!(
            auto_desc
                .contains("Chame action stop quando o usuário tiver o PDF ou pedir para encerrar"),
            "{args:?} cnis_automation description lacks the stop rule: {auto_desc}"
        );
        assert!(
            auto_desc.contains("180 s"),
            "{args:?} cnis_automation description missing 180 s timeout: {auto_desc}"
        );
        assert_eq!(
            auto_tool["inputSchema"]["additionalProperties"],
            json!(false)
        );
        let salary_desc = auto_tool["inputSchema"]["properties"]["salary_confirmed"]["description"]
            .as_str()
            .unwrap();
        assert!(
            salary_desc
                .contains("o clique só acontece depois do Sim do usuário numa confirmação local"),
            "{args:?} salary_confirmed description lacks the local consent: {salary_desc}"
        );
        let (code, _) = wire.finish();
        assert_eq!(code, Some(0), "{args:?}");
    }
}

#[test]
fn schema_rejects_unknown_fields_actions_and_choices() {
    let rig = FakeBrowseRig::new("schema-reject", false);
    let mut wire = Wire::spawn(&["--automate-cnis"], Some(&rig), &[]);
    wire.initialize();

    let tools = wire.tools();
    let auto_tool = tools
        .iter()
        .find(|t| t["name"] == "cnis_automation")
        .unwrap();
    assert_eq!(
        auto_tool["inputSchema"]["additionalProperties"],
        json!(false)
    );
    assert_eq!(auto_tool["inputSchema"]["required"], json!(["action"]));

    let invalid_inputs = [
        json!({}),
        json!({ "action": "start", "url": "https://example.com" }),
        json!({ "action": "start", "selector": "#btn" }),
        json!({ "action": "start", "script": "return 1" }),
        json!({ "action": "start", "tab": 1 }),
        json!({ "action": "start", "path": "/tmp/cnis.pdf" }),
        json!({ "action": "eval" }),
        json!({ "action": "goto" }),
        json!({ "action": "download", "choice": "unknown_extract" }),
        json!({ "action": "download", "choice": "all" }),
    ];
    for args in invalid_inputs {
        wire.assert_schema_rejected("cnis_automation", args);
    }
    let (code, _) = wire.finish();
    assert_eq!(code, Some(0));
}

#[test]
fn cli_rejects_duplicate_and_ambiguous_automate_flags_with_usage_exit_2() {
    let cases: [&[&str]; 4] = [
        &["--automate-cnis", "--automate-cnis"],
        &["--cnis-pdf", "--automate-cnis"],
        &["--automate-cnis", "--cnis-pdf"],
        &["--pick-cnis", "--automate-cnis", "--pick-cnis"],
    ];
    for args in cases {
        let out: Output = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?} wrote to stdout");
        assert_eq!(String::from_utf8_lossy(&out.stderr), USAGE, "{args:?}");
    }
}

#[test]
fn missing_browse_on_path_returns_browser_unavailable() {
    let rig = FakeBrowseRig::new("missing-browse", false);
    let mut wire = Wire::spawn(&["--automate-cnis"], Some(&rig), &[]);
    wire.initialize();

    let res = wire.tool("cnis_automation", json!({ "action": "start" }));
    assert_eq!(res["status"], "browser_unavailable");
    assert_eq!(res["screen"], "none");
    assert_eq!(res["download"], "none");
    assert_eq!(res["acted"], false);

    let (code, _) = wire.finish();
    assert_eq!(code, Some(0));
}

#[test]
fn pre_start_actions_and_validation_do_not_spawn_browse() {
    let rig = FakeBrowseRig::new("pre-start", false);
    let mut wire = Wire::spawn(&["--automate-cnis"], Some(&rig), &[]);
    wire.initialize();

    let status = wire.tool("cnis_automation", json!({ "action": "status" }));
    assert_eq!(status["status"], "not_started");
    assert_eq!(status["screen"], "none");
    assert_eq!(status["download"], "none");
    assert_eq!(status["acted"], false);

    let resume = wire.tool("cnis_automation", json!({ "action": "resume" }));
    assert_eq!(resume["status"], "not_started");
    assert_eq!(resume["acted"], false);

    let dl_valid = wire.tool(
        "cnis_automation",
        json!({ "action": "download", "choice": "vinculos_contribuicoes" }),
    );
    assert_eq!(dl_valid["status"], "not_started");
    assert_eq!(dl_valid["acted"], false);

    for invalid_req in [
        json!({ "action": "download" }),
        json!({ "action": "start", "choice": "vinculos_contribuicoes" }),
        json!({ "action": "status", "salary_confirmed": true }),
        json!({ "action": "download", "choice": "vinculos_contribuicoes", "salary_confirmed": true }),
    ] {
        let res = wire.tool("cnis_automation", invalid_req.clone());
        assert_eq!(res["status"], "invalid_request", "{invalid_req}");
        assert_eq!(res["acted"], false, "{invalid_req}");
    }

    let salary = wire.tool(
        "cnis_automation",
        json!({
            "action": "download",
            "choice": "vinculos_contribuicoes_remuneracoes",
            "salary_confirmed": false
        }),
    );
    assert_eq!(salary["status"], "salary_confirmation_required");
    assert_eq!(salary["acted"], false);

    let stop = wire.tool("cnis_automation", json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], false);

    let (code, _) = wire.finish();
    assert_eq!(code, Some(0));
}

#[cfg(not(feature = "e2e-portal"))]
#[test]
fn default_build_ignores_e2e_portal_port_and_shutdown_closes_tab_group() {
    let rig = FakeBrowseRig::new("ignore-e2e-port", true);
    let mut wire = Wire::spawn(
        &["--automate-cnis"],
        Some(&rig),
        &[("GOVBR_MCP_E2E_PORTAL_PORT", "54321")],
    );
    wire.initialize();

    let start = wire.tool("cnis_automation", json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    assert_eq!(start["screen"], "sign_in");
    assert_eq!(start["acted"], true);

    let (code, stderr) = wire.finish();
    assert_eq!(code, Some(0));
    assert!(
        stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&stderr)
    );

    let new_calls = rig.tool_calls("tabs", "new");
    assert_eq!(
        new_calls.len(),
        1,
        "expected 1 tabs new call: {new_calls:?}"
    );
    assert_eq!(new_calls[0]["url"], "https://meu.inss.gov.br/");
    assert_eq!(
        new_calls[0]["allowedOrigins"],
        json!(["https://meu.inss.gov.br", "https://sso.acesso.gov.br"])
    );
    assert_ne!(new_calls[0]["url"], "http://127.0.0.1:54321/");
    let group = new_calls[0]["group"]
        .as_str()
        .expect("tabs new sets group")
        .to_string();
    assert_eq!(new_calls[0]["id"], group);

    let close_calls = rig.tool_calls("tabs", "close");
    assert_eq!(
        close_calls.len(),
        1,
        "expected shutdown to call tabs close: {close_calls:?}"
    );
    assert_eq!(close_calls[0]["group"], group);
}

#[test]
fn salary_download_without_a_session_never_spawns_zenity() {
    let rig = FakeBrowseRig::new("salary-no-session", true);
    // A recording zenity on PATH, and a display set: only the missing session can stop a spawn.
    let log = rig.state_dir.join("zenity.calls");
    let zenity = rig.bin_dir.join("zenity");
    let body = format!("#!/bin/sh\necho called >> '{}'\nexit 0\n", log.display());
    std::fs::write(&zenity, body).unwrap();
    std::fs::set_permissions(&zenity, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut wire = Wire::spawn(&["--automate-cnis"], Some(&rig), &[("DISPLAY", ":99")]);
    wire.initialize();

    let res = wire.tool(
        "cnis_automation",
        json!({
            "action": "download",
            "choice": "vinculos_contribuicoes_remuneracoes",
            "salary_confirmed": true
        }),
    );
    assert_eq!(res["status"], "not_started");
    assert_eq!(res["acted"], false);

    let (code, _) = wire.finish();
    assert_eq!(code, Some(0));
    assert!(!log.exists(), "zenity was spawned without a session");
    assert!(rig.tool_calls("tabs", "new").is_empty());
}

/// The fake browse's observation of the choices screen: the three CNIS options are each present once.
const PORTAL_CHOICES_RESULT: &str = r#"{"content":[{"type":"text","text":"tab: 1\n\nGOVBR:{\"o\":\"portal\",\"c\":{\"entrar\":0,\"shortcut\":0,\"search\":0,\"baixar\":0,\"vc\":1,\"vcr\":1,\"ano\":1}}"}],"isError":false}"#;

/// Reads whatever stdout arrives within `limit` into `seen`, so no line is lost to a later wait.
fn collect(wire: &Wire, seen: &mut Vec<Value>, limit: Duration) {
    let deadline = Instant::now() + limit;
    while let Ok(line) = wire
        .lines
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        seen.push(serde_json::from_str(&line).expect("stdout line is JSON"));
    }
}

/// Waits for the reply to request `id`, recording every other line in `seen`.
fn read_reply(wire: &Wire, seen: &mut Vec<Value>, id: u64) -> Value {
    let deadline = Instant::now() + REPLY;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = wire
            .lines
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("no reply to request {id}"));
        let msg: Value = serde_json::from_str(&line).expect("stdout line is JSON");
        let hit = msg["id"] == json!(id);
        seen.push(msg.clone());
        if hit {
            return msg;
        }
    }
}

/// Sends `cnis_automation` with these arguments and returns its structured result.
fn automation_call(wire: &mut Wire, seen: &mut Vec<Value>, arguments: Value) -> Value {
    let id = wire.next_id;
    wire.next_id += 1;
    wire.send(json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": "cnis_automation", "arguments": arguments }
    }));
    let reply = read_reply(wire, seen, id);
    assert!(
        reply.get("error").is_none() && reply["result"]["isError"] != json!(true),
        "{arguments} failed: {reply}"
    );
    reply["result"]["structuredContent"].clone()
}

/// The pid the fake zenity wrote once its line is complete; None while it has not started.
fn zenity_pid(marker: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(marker).ok()?;
    raw.strip_suffix('\n')?.trim().parse().ok()
}

/// A process that has exited counts as gone, even while its zombie waits to be reaped.
fn pid_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // The state letter follows the last ')' of the command name.
    let state = stat.rsplit(')').next().unwrap_or_default().trim_start();
    !matches!(state.chars().next(), None | Some('Z') | Some('X'))
}

/// S1: a client cancel while the local zenity question is open. The request gets no reply, the
/// zenity process is gone, status shows cancelled on the choices screen, and stop closes cleanly.
#[test]
fn client_cancel_during_salary_confirmation_kills_zenity_and_status_shows_cancelled() {
    let rig = FakeBrowseRig::new("cancel-salary-zenity", true);
    rig.script_execute(PORTAL_CHOICES_RESULT);
    let marker = rig.state_dir.join("zenity.pid");
    // Writes its own pid, then becomes sleep, so the pid in the marker is the sleeping process.
    // PATH is reset because the rig's PATH holds only the fake browse directory.
    let zenity = rig.bin_dir.join("zenity");
    let body = format!(
        "#!/bin/sh\nPATH=/usr/bin:/bin\nprintf '%s\\n' \"$$\" > '{}'\nexec sleep 60\n",
        marker.display()
    );
    std::fs::write(&zenity, body).unwrap();
    std::fs::set_permissions(&zenity, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut wire = Wire::spawn(
        &["--automate-cnis"],
        Some(&rig),
        &[("BROADWAY_DISPLAY", ":3")],
    );
    wire.initialize();

    let mut seen = Vec::new();
    let start = automation_call(&mut wire, &mut seen, json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");
    assert_eq!(start["screen"], "choices");

    let cancelled_id = wire.next_id;
    wire.next_id += 1;
    wire.send(json!({
        "jsonrpc": "2.0",
        "id": cancelled_id,
        "method": "tools/call",
        "params": {
            "name": "cnis_automation",
            "arguments": {
                "action": "download",
                "choice": "vinculos_contribuicoes_remuneracoes",
                "salary_confirmed": true
            }
        }
    }));

    let deadline = Instant::now() + REPLY;
    let pid = loop {
        if let Some(pid) = zenity_pid(&marker) {
            break pid;
        }
        assert!(Instant::now() < deadline, "fake zenity never started");
        collect(&wire, &mut seen, Duration::from_millis(20));
    };
    assert!(pid_alive(pid), "zenity pid {pid} should be running");

    wire.send(json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": cancelled_id, "reason": "test cancel" }
    }));
    collect(&wire, &mut seen, Duration::from_millis(1500));
    assert!(
        seen.iter().all(|m| m["id"] != json!(cancelled_id)),
        "the cancelled request got a reply: {seen:?}"
    );

    let status_id = wire.next_id;
    wire.next_id += 1;
    wire.send(json!({
        "jsonrpc": "2.0",
        "id": status_id,
        "method": "tools/call",
        "params": { "name": "cnis_automation", "arguments": { "action": "status" } }
    }));
    let status = read_reply(&wire, &mut seen, status_id)["result"]["structuredContent"].clone();
    assert_eq!(status["status"], "cancelled");
    assert_eq!(status["screen"], "choices");
    assert_eq!(status["download"], "none");
    assert_eq!(status["acted"], false);

    let deadline = Instant::now() + REPLY;
    while pid_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "zenity pid {pid} still alive after the cancel"
        );
        collect(&wire, &mut seen, Duration::from_millis(20));
    }

    let stop = automation_call(&mut wire, &mut seen, json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["download"], "none");
    assert_eq!(stop["acted"], true);

    collect(&wire, &mut seen, Duration::from_millis(200));
    assert!(
        seen.iter().all(|m| m["id"] != json!(cancelled_id)),
        "a reply to the cancelled request appeared later: {seen:?}"
    );
    let (code, _) = wire.finish();
    assert_eq!(code, Some(0));
    assert_eq!(rig.tool_calls("tabs", "close").len(), 1);
}

#[test]
fn shutdown_closes_tab_group_after_start() {
    let rig = FakeBrowseRig::new("shutdown-closes", true);
    let mut wire = Wire::spawn(&["--automate-cnis"], Some(&rig), &[]);
    wire.initialize();

    let start = wire.tool("cnis_automation", json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    assert_eq!(start["acted"], true);

    let (code, stderr) = wire.finish();
    assert_eq!(code, Some(0));
    assert!(
        stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&stderr)
    );

    let new_calls = rig.tool_calls("tabs", "new");
    assert_eq!(new_calls.len(), 1);
    let group = new_calls[0]["group"].as_str().unwrap();

    let close_calls = rig.tool_calls("tabs", "close");
    assert_eq!(close_calls.len(), 1);
    assert_eq!(close_calls[0]["group"], group);
}
