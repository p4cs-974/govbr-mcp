use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Output, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use govbr_mcp::picker::{NOTICE, Pick};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService, ServiceExt};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};
use tokio::process::Command;

async fn connect() -> RunningService<RoleClient, ()> {
    connect_with(&[]).await
}

async fn connect_with(args: &[&std::ffi::OsStr]) -> RunningService<RoleClient, ()> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
    command.args(args);
    ().serve(TokioChildProcess::new(command).unwrap())
        .await
        .unwrap()
}

async fn tool_names(client: &RunningService<RoleClient, ()>) -> Vec<String> {
    let mut names: Vec<_> = client
        .list_all_tools()
        .await
        .unwrap()
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    names
}

async fn rejected(
    client: &RunningService<RoleClient, ()>,
    name: &'static str,
    args: Value,
) -> bool {
    match call(client, name, args).await {
        Err(_) => true,
        Ok(r) => r.is_error == Some(true),
    }
}

/// Writes a synthetic PDF with one page per entry, each line drawn as Helvetica text.
fn synthetic_pdf(name: &str, pages: &[&[&str]]) -> std::path::PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    synthetic_pdf_at(&path, pages);
    path
}

/// Same PDF as `synthetic_pdf`, written to `path`.
fn synthetic_pdf_at(path: &Path, pages: &[&[&str]]) {
    let n = pages.len();
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    for (i, lines) in pages.iter().enumerate() {
        let body: String = lines
            .iter()
            .enumerate()
            .map(|(j, l)| format!("BT /F1 12 Tf 50 {} Td ({l}) Tj ET\n", 750 - 20 * j))
            .collect();
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{body}endstream",
            body.len()
        ));
    }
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
    std::fs::write(path, pdf).unwrap();
}

async fn summary_for(path: &std::path::Path) -> Value {
    let client = connect_with(&["--cnis-pdf".as_ref(), path.as_os_str()]).await;
    assert!(
        tool_names(&client)
            .await
            .contains(&"cnis_summary".to_string())
    );
    let result = call(&client, "cnis_summary", json!({})).await.unwrap();
    client.cancel().await.unwrap();
    result.structured_content.unwrap()
}

async fn call(
    client: &RunningService<RoleClient, ()>,
    name: &'static str,
    args: Value,
) -> Result<CallToolResult, String> {
    let params = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    client.call_tool(params).await.map_err(|e| e.to_string())
}

#[tokio::test]
async fn exposes_three_strict_tools_without_a_pdf() {
    let client = connect().await;
    assert_eq!(
        tool_names(&client).await,
        ["guide_cnis", "open_service", "search_services"]
    );
    let tools = client.list_all_tools().await.unwrap();

    let open = tools.iter().find(|t| t.name == "open_service").unwrap();
    let schema = serde_json::to_value(&*open.input_schema).unwrap();
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["required"], json!(["id"]));
    let id_schema = serde_json::to_string(&schema).unwrap();
    for id in ["cpf", "fiscal", "cnis", "ctps", "ir"] {
        assert!(
            id_schema.contains(&format!("\"{id}\"")),
            "{id} missing from {id_schema}"
        );
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn search_returns_matches_or_empty() {
    let client = connect().await;
    let found = call(
        &client,
        "search_services",
        json!({ "query": "Certidão Negativa" }),
    )
    .await
    .unwrap();
    let services = &found.structured_content.unwrap()["services"];
    assert_eq!(services.as_array().unwrap().len(), 1);
    assert_eq!(services[0]["id"], "fiscal");
    assert_eq!(
        services[0]["url"],
        "https://www.gov.br/pt-br/servicos/emitir-certidao-de-regularidade-fiscal-perante-a-fazenda-nacional"
    );

    let empty = call(&client, "search_services", json!({ "query": "passaporte" }))
        .await
        .unwrap();
    assert_eq!(empty.structured_content.unwrap(), json!({ "services": [] }));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn open_without_browse_flag_returns_guidance_only() {
    let client = connect().await;
    let result = call(&client, "open_service", json!({ "id": "ir" }))
        .await
        .unwrap();
    let body = result.structured_content.unwrap();
    assert_eq!(body["opened"], json!(false));
    assert_eq!(
        body["url"],
        "https://www.gov.br/pt-br/servicos/consultar-meu-imposto-de-renda"
    );
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("Abra manualmente")
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn open_rejects_unknown_ids_and_extra_arguments() {
    let client = connect().await;
    for args in [
        json!({ "id": "passaporte" }),
        json!({ "id": "cpf", "url": "https://example.com" }),
        json!({}),
    ] {
        assert!(
            rejected(&client, "open_service", args.clone()).await,
            "accepted {args}"
        );
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn rejects_unknown_operator_flags() {
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"))
        .arg("--exec")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

#[tokio::test]
async fn guide_cnis_replays_the_recipe_over_stdio() {
    let client = connect().await;
    let mut step = json!("login");
    let mut seen = Vec::new();
    for _ in 0..10 {
        let body = call(&client, "guide_cnis", json!({ "step": step }))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        // Stateless: the same step always returns the same guide.
        let again = call(&client, "guide_cnis", json!({ "step": step }))
            .await
            .unwrap();
        assert_eq!(again.structured_content.unwrap(), body);
        seen.push(body["step"].clone());
        match body.get("next_step") {
            Some(next) => {
                assert!(body["confirm"].is_string());
                assert_eq!(body["manual_completion"], json!(false));
                step = next.clone();
            }
            None => {
                assert_eq!(body["manual_completion"], json!(true));
                break;
            }
        }
    }
    assert_eq!(
        seen,
        ["login", "search", "select", "download", "done"].map(|s| json!(s))
    );

    let login = call(&client, "guide_cnis", json!({ "step": "login" }))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(login["url"], "https://meu.inss.gov.br/#/login");
    let search = call(&client, "guide_cnis", json!({"step":"search"}))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert!(
        search["instruction"]
            .as_str()
            .unwrap()
            .contains("Baixar Documento")
    );
    let select = call(&client, "guide_cnis", json!({ "step": "select" }))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(
        select["expected_controls"],
        json!([
            "Vínculos e contribuições",
            "Vínculos, contribuições e remunerações",
            "Contribuições por Ano Civil (a partir de 11/2019)"
        ])
    );
    assert!(select["recovery"]["missing"].is_string());
    assert!(select["recovery"]["ambiguous"].is_string());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn guide_cnis_and_summary_reject_loose_input() {
    let client = connect().await;
    for args in [
        json!({}),
        json!({ "step": "upload" }),
        json!({ "step": "login", "url": "https://example.com" }),
        json!({ "step": 1 }),
    ] {
        assert!(
            rejected(&client, "guide_cnis", args.clone()).await,
            "accepted {args}"
        );
    }
    assert!(rejected(&client, "cnis_summary", json!({})).await);
    client.cancel().await.unwrap();

    let pdf = synthetic_pdf("strict.pdf", &[&["CNIS", "Extrato Previdenciario"]]);
    let client = connect_with(&["--cnis-pdf".as_ref(), pdf.as_os_str()]).await;
    let tools = client.list_all_tools().await.unwrap();
    let summary = tools.iter().find(|t| t.name == "cnis_summary").unwrap();
    let schema = serde_json::to_value(&*summary.input_schema).unwrap();
    assert_eq!(schema["additionalProperties"], json!(false));
    assert!(schema.get("required").is_none_or(|r| r == &json!([])));
    for args in [json!({ "path": "/etc/passwd" }), json!({ "file": "x.pdf" })] {
        assert!(
            rejected(&client, "cnis_summary", args.clone()).await,
            "accepted {args}"
        );
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn summarizes_a_synthetic_cnis_without_leaking_content() {
    let pdf = synthetic_pdf(
        "cnis-sintetico.pdf",
        &[
            &[
                "CNIS - Cadastro Nacional de Informacoes Sociais",
                "Extrato Previdenciario",
                "Nascimento 15/03/1980",
                "01/2020 1.234,56",
            ],
            &[
                "02/2020 1.300,00",
                "01/2020 1.234,56",
                "Emitido em 10/11/2026",
            ],
        ],
    );
    let body = summary_for(&pdf).await;
    assert_eq!(
        body,
        json!({ "status": "recognized", "pages": 2, "distinct_month_tokens": 2 })
    );
    let text = body.to_string();
    for secret in ["1980", "2020", "1.234", "cnis-sintetico", "Previdenciario"] {
        assert!(!text.contains(secret), "{secret} leaked in {text}");
    }
}

#[tokio::test]
async fn unrelated_pdf_and_bad_paths_fail_closed() {
    let other = synthetic_pdf("fatura.pdf", &[&["Fatura do cartao", "Vencimento 01/2025"]]);
    assert_eq!(
        summary_for(&other).await,
        json!({ "status": "unrecognized" })
    );

    let not_pdf = synthetic_pdf("texto.pdf", &[]);
    std::fs::write(&not_pdf, "CNIS Extrato Previdenciario 01/2020").unwrap();
    assert_eq!(summary_for(&not_pdf).await, json!({ "status": "failed" }));

    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    assert_eq!(summary_for(dir).await, json!({ "status": "failed" }));
    assert_eq!(
        summary_for(&dir.join("ausente.pdf")).await,
        json!({ "status": "failed" })
    );
}

#[tokio::test]
async fn reports_missing_pdftotext() {
    let pdf = synthetic_pdf("sem-ferramenta.pdf", &[&["CNIS", "Extrato Previdenciario"]]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
    command
        .arg("--cnis-pdf")
        .arg(&pdf)
        .env("PATH", "/nonexistent");
    let client = ().serve(TokioChildProcess::new(command).unwrap()).await.unwrap();
    let result = call(&client, "cnis_summary", json!({})).await.unwrap();
    assert_eq!(
        result.structured_content.unwrap(),
        json!({ "status": "tool_missing" })
    );
    client.cancel().await.unwrap();
}

#[test]
fn stdout_carries_only_protocol_and_stderr_stays_silent() {
    use std::io::Write;
    let pdf = synthetic_pdf(
        "stdio.pdf",
        &[&["CNIS", "Extrato Previdenciario", "03/2021"]],
    );
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"))
        .arg("--cnis-pdf")
        .arg(&pdf)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "t", "version": "0" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "cnis_summary", "arguments": {} } }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "guide_cnis", "arguments": { "step": "done" } } }),
    ];
    let mut stdin = child.stdin.take().unwrap();
    for request in requests {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("every stdout line is JSON-RPC"))
        .collect();
    assert_eq!(lines.len(), 3);
    lines.sort_by_key(|line| line["id"].as_u64());
    assert!(lines.iter().all(|l| l["jsonrpc"] == "2.0"));
    assert_eq!(
        lines[1]["result"]["structuredContent"]["distinct_month_tokens"],
        1
    );
    assert!(!stdout.contains("stdio.pdf"));
    assert!(!stdout.contains("03/2021"));
}

#[test]
fn cnis_pdf_flag_needs_exactly_one_path() {
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"))
            .args(args)
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap()
            .code()
    };
    assert_eq!(run(&["--cnis-pdf"]), Some(2));
    assert_eq!(
        run(&["--cnis-pdf", "a.pdf", "--cnis-pdf", "b.pdf"]),
        Some(2)
    );
    assert_eq!(run(&["--browse", "--browse"]), Some(2));
}

#[test]
fn help_flags_print_usage_to_stdout_and_exit_zero() {
    for flag in ["--help", "-h"] {
        let out: Output = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"))
            .arg(flag)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{flag}");
        assert!(out.stderr.is_empty(), "{flag} wrote to stderr");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(stdout, USAGE, "{flag}");
        assert!(stdout.contains("--automate-cnis"), "{flag}");
    }

    for args in [
        &["--browse", "--help"][..],
        &["--help", "--browse"][..],
        &["--cnis-pdf", "-h"][..],
    ] {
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

// ---------------------------------------------------------------------------------------------
// V1-05: wire contract of the three modes, flags, and one-process picker journey.
//
// Fake `zenity` and `browse` are shell scripts written once per test process into `stdio-bin`.
// Their behaviour and their run logs live in a per-test state folder (`Rig`), passed through
// GOVBR_FAKE_STATE. Tests here speak raw JSON-RPC through `Wire`, so every request id, every
// notification and every stdout line is visible.
// ---------------------------------------------------------------------------------------------

const PROTOCOL: &str = "2025-06-18";
const USAGE: &str =
    "uso: govbr-mcp [--browse] [--automate-cnis] [--cnis-pdf CAMINHO | --pick-cnis]\n";
const REPLY: Duration = Duration::from_secs(10);
const STEPS: [&str; 5] = ["login", "search", "select", "download", "done"];
/// Two pages, three distinct MM/AAAA tokens.
const CNIS_PAGES: &[&[&str]] = &[
    &[
        "CNIS - Cadastro Nacional de Informacoes Sociais",
        "Extrato Previdenciario",
        "01/2020 1.234,56",
    ],
    &["02/2020 1.300,00", "03/2020 1.000,00"],
];
/// Same shape as CNIS_PAGES, plus fictitious markers that must never reach the server's output.
const SECRET_PAGES: &[&[&str]] = &[
    &[
        "CNIS - Cadastro Nacional de Informacoes Sociais",
        "Extrato Previdenciario",
        "MARCADOR-FICTICIO-123",
        "000.000.000-00",
        "01/2020 1.234,56",
    ],
    &["02/2020 1.300,00", "03/2020 1.000,00"],
];
const LEAK_MARKERS: [&str; 3] = ["MARCADOR-FICTICIO-123", "000.000.000-00", "CAMINHO-SECRETO"];

const ZENITY_SH: &str = r#"#!/bin/sh
# Fake zenity. Every run appends a line to zenity.runs. The mode file picks the behaviour:
# pick (default) prints the path in the pick file, cancel exits 1, exit5 exits 5, and hang
# records its pid in zenity.pid and sleeps until it is killed.
d="$GOVBR_FAKE_STATE"
echo run >> "$d/zenity.runs"
case "$(cat "$d/mode" 2>/dev/null)" in
  cancel) exit 1 ;;
  exit5) exit 5 ;;
  hang) echo $$ > "$d/zenity.pid"; exec sleep 60 ;;
  *) cat "$d/pick" ;;
esac
"#;

const BROWSE_SH: &str = r#"#!/bin/sh
# Fake browse: records the run, then reports that no browser is connected.
echo run >> "$GOVBR_FAKE_STATE/browse.runs"
exit 1
"#;

const PDFTOTEXT_SH: &str = r#"#!/bin/sh
# Fake pdftotext, first on PATH. Mode "hang" records its pid in pdftotext.pid and sleeps until
# killed; any other mode runs the real pdftotext.
d="$GOVBR_FAKE_STATE"
if [ "$(cat "$d/pdftotext.mode" 2>/dev/null)" = hang ]; then
  echo $$ > "$d/pdftotext.pid"; exec sleep 60
fi
exec "$GOVBR_REAL_PDFTOTEXT" "$@"
"#;

/// The first pdftotext on the original PATH, before the fakes are put in front of it.
fn real_pdftotext() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("pdftotext"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("pdftotext"))
}

/// Directory holding the fake `zenity` and `browse`, written once per test process.
fn fake_bin() -> PathBuf {
    static READY: OnceLock<PathBuf> = OnceLock::new();
    READY
        .get_or_init(|| {
            let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stdio-bin");
            std::fs::create_dir_all(&dir).unwrap();
            for (name, body) in [
                ("zenity", ZENITY_SH),
                ("browse", BROWSE_SH),
                ("pdftotext", PDFTOTEXT_SH),
            ] {
                let path = dir.join(name);
                std::fs::write(&path, body).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            dir
        })
        .clone()
}

/// One test's state for the fake tools: a fresh folder they read and write.
struct Rig {
    state: PathBuf,
}

impl Rig {
    fn new(name: &str) -> Self {
        let state = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("stdio-state")
            .join(name);
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        Self { state }
    }

    /// The fake dialog's behaviour for its next run: pick, cancel, exit5 or hang.
    fn set_mode(&self, mode: &str) {
        std::fs::write(self.state.join("mode"), mode).unwrap();
    }

    /// The path the fake dialog prints when it picks.
    fn set_pick(&self, path: &Path) {
        std::fs::write(self.state.join("pick"), format!("{}\n", path.display())).unwrap();
    }

    /// The fake pdftotext's behaviour for its next run: hang, or anything else to run the real one.
    fn set_pdftotext(&self, mode: &str) {
        std::fs::write(self.state.join("pdftotext.mode"), mode).unwrap();
    }

    /// How many times the fake `tool` ran (zenity or browse).
    fn runs(&self, tool: &str) -> usize {
        std::fs::read_to_string(self.state.join(format!("{tool}.runs")))
            .map_or(0, |text| text.lines().count())
    }

    fn pid_file(&self) -> PathBuf {
        self.state.join("zenity.pid")
    }

    fn pdftotext_pid_file(&self) -> PathBuf {
        self.state.join("pdftotext.pid")
    }
}

fn with_fakes(command: &mut std::process::Command, rig: &Rig) {
    let path = format!(
        "{}:{}",
        fake_bin().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    command
        .env("PATH", path)
        .env("GOVBR_REAL_PDFTOTEXT", real_pdftotext())
        .env("DISPLAY", ":govbr-fake")
        .env("GOVBR_FAKE_STATE", &rig.state)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("BROADWAY_DISPLAY");
}

/// Fictitious data with the markers in LEAK_MARKERS, under a folder whose name also carries one.
fn secret_pdf(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("CAMINHO-SECRETO")
        .join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cnis-ficticio.pdf");
    synthetic_pdf_at(&path, SECRET_PAGES);
    path
}

/// What the server wrote once its stdin was closed.
struct Captured {
    code: Option<i32>,
    /// Every stdout line, in arrival order.
    stdout: Vec<String>,
    stderr: Vec<u8>,
}

/// Raw JSON-RPC over the child's stdio. Responses are matched by id; other lines are kept.
struct Wire {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    seen: Vec<String>,
    next_id: u64,
}

impl Wire {
    fn spawn(rig: &Rig, args: &[&str]) -> Self {
        Self::spawn_in(rig, args, None)
    }

    fn spawn_in(rig: &Rig, args: &[&str], cwd: Option<&Path>) -> Self {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        with_fakes(&mut command, rig);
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
            seen: Vec::new(),
            next_id: 1,
        }
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    /// Reads stdout until the response to `id` arrives. None when `limit` passes first.
    fn response(&mut self, id: u64, limit: Duration) -> Option<Value> {
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).ok()?;
            let msg: Value = serde_json::from_str(&line).expect("every stdout line is JSON");
            self.seen.push(line);
            if msg["id"] == json!(id) {
                return Some(msg);
            }
        }
    }

    /// True when a response with this id was ever written to stdout.
    fn saw_response(&self, id: u64) -> bool {
        self.seen
            .iter()
            .any(|line| serde_json::from_str::<Value>(line).is_ok_and(|m| m["id"] == json!(id)))
    }

    fn start(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// Starts a tools/call without waiting for its answer.
    fn start_call(&mut self, name: &str, arguments: Value) -> u64 {
        self.start(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    /// The whole response to a request, error or result.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.start(method, params);
        self.response(id, REPLY)
            .unwrap_or_else(|| panic!("no response to {method}"))
    }

    fn initialize(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "stdio-test", "version": "0" }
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

    /// The whole response to a tools/call.
    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let id = self.start_call(name, arguments);
        self.response(id, REPLY)
            .unwrap_or_else(|| panic!("no response to {name}"))
    }

    /// structuredContent of a call that succeeded.
    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let reply = self.call(name, arguments.clone());
        assert!(
            reply.get("error").is_none() && reply["result"]["isError"] != json!(true),
            "{name} {arguments} failed: {reply}"
        );
        reply["result"]["structuredContent"].clone()
    }

    /// True when the call was refused: a JSON-RPC error or an error result.
    fn rejected(&mut self, name: &str, arguments: Value) -> bool {
        let reply = self.call(name, arguments);
        reply.get("error").is_some() || reply["result"]["isError"] == json!(true)
    }

    /// notifications/cancelled for an in-flight request.
    fn cancel(&mut self, id: u64) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id, "reason": "stdio test" }
        }));
    }

    /// Closes stdin, waits for the server to exit, and returns what it wrote.
    fn finish(&mut self) -> Captured {
        drop(self.stdin.take());
        while let Ok(line) = self.lines.recv_timeout(REPLY) {
            self.seen.push(line);
        }
        let code = self.child.wait().unwrap().code();
        let stderr = self.stderr.take().unwrap().join().unwrap();
        Captured {
            code,
            stdout: self.seen.clone(),
            stderr,
        }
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

/// Every stdout line is JSON-RPC 2.0, the exit is clean, and no marker or the PDF path appears
/// in stdout or stderr.
fn assert_clean(captured: &Captured, pdf: &Path) {
    assert_eq!(captured.code, Some(0), "server exit");
    for line in &captured.stdout {
        let msg: Value = serde_json::from_str(line).expect("stdout line is JSON");
        assert_eq!(msg["jsonrpc"], "2.0", "{line}");
    }
    let stderr = String::from_utf8_lossy(&captured.stderr);
    let path = pdf.display().to_string();
    for needle in LEAK_MARKERS.iter().copied().chain([path.as_str()]) {
        for line in &captured.stdout {
            assert!(!line.contains(needle), "{needle} leaked to stdout: {line}");
        }
        assert!(
            !stderr.contains(needle),
            "{needle} leaked to stderr: {stderr}"
        );
    }
}

/// Waits up to 5 s for a fake tool to record its pid in `file`.
fn wait_for_pid(file: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pid = std::fs::read_to_string(file)
            .ok()
            .filter(|text| text.ends_with('\n'))
            .and_then(|text| text.trim().parse().ok());
        if let Some(pid) = pid {
            return pid;
        }
        assert!(Instant::now() < deadline, "the fake dialog never started");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// True when `pid` has exited or is a zombie within `limit`.
fn gone_within(pid: u32, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => return true,
            // The state is the first field after the parenthesised command name.
            Ok(stat) => {
                let state = stat
                    .rsplit(')')
                    .next()
                    .and_then(|rest| rest.split_whitespace().next());
                if state == Some("Z") {
                    return true;
                }
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// True when `pid` has no /proc entry within `limit`. A zombie (`Z`) is not reaped.
fn reaped_within(pid: u32, limit: Duration) -> bool {
    let entry = Path::new("/proc").join(pid.to_string()).join("status");
    let deadline = Instant::now() + limit;
    loop {
        if !entry.exists() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn recognized_json() -> Value {
    json!({
        "status": "recognized",
        "pages": 2,
        "distinct_month_tokens": 3,
        "message": Pick::Recognized { pages: 2, distinct_month_tokens: 3 }.message()
    })
}

fn cancelled_json() -> Value {
    json!({
        "status": "cancelled",
        "message": "Nenhum arquivo foi escolhido. Nada foi lido."
    })
}

fn ids(found: &Value) -> Vec<String> {
    let mut ids: Vec<String> = found["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

/// Query and sorted expected ids of one case in tests/fixtures/queries.json (frozen).
fn fixture_case(id: &str) -> (String, Vec<String>) {
    let doc: Value = serde_json::from_str(include_str!("fixtures/queries.json")).unwrap();
    let case = doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == json!(id))
        .unwrap();
    let query = case["query"].as_str().unwrap().to_string();
    let mut expected: Vec<String> = case["expected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    expected.sort();
    (query, expected)
}

/// The cnis_summary entry served by --cnis-pdf. Same bytes as before V1-05 (captured at 5cfb9c5).
fn cnis_summary_preloaded() -> Value {
    json!({
        "name": "cnis_summary",
        "description": "Resumo do PDF CNIS que o operador indicou com --cnis-pdf ao iniciar o servidor: reconhecimento, páginas e tokens MM/AAAA distintos. Não devolve datas, valores, texto nem caminho.",
        "inputSchema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "additionalProperties": false,
            "type": "object"
        },
        "outputSchema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "oneOf": [
                {
                    "description": "O PDF parece um extrato CNIS.",
                    "properties": {
                        "distinct_month_tokens": {
                            "description": "Quantidade de tokens MM/AAAA distintos e isolados. Não é a quantidade de contribuições.",
                            "format": "uint32",
                            "minimum": 0,
                            "type": "integer"
                        },
                        "pages": { "format": "uint32", "minimum": 0, "type": "integer" },
                        "status": { "const": "recognized", "type": "string" }
                    },
                    "required": ["status", "pages", "distinct_month_tokens"],
                    "type": "object"
                },
                {
                    "description": "O PDF não tem as marcas do CNIS. Nada mais é informado.",
                    "properties": { "status": { "const": "unrecognized", "type": "string" } },
                    "required": ["status"],
                    "type": "object"
                },
                {
                    "description": "pdftotext não está instalado.",
                    "properties": { "status": { "const": "tool_missing", "type": "string" } },
                    "required": ["status"],
                    "type": "object"
                },
                {
                    "description": "O arquivo não pôde ser lido como PDF dentro dos limites.",
                    "properties": { "status": { "const": "failed", "type": "string" } },
                    "required": ["status"],
                    "type": "object"
                }
            ],
            "type": "object"
        }
    })
}

/// Picker-mode checks on the cnis_summary entry: the notice verbatim, the time limits, and an
/// output schema whose root is an object with a message and all ten Pick statuses.
fn assert_picker_entry(entry: &Value) {
    assert_eq!(entry["name"], "cnis_summary");
    let description = entry["description"].as_str().unwrap();
    assert!(description.contains(NOTICE), "{description}");
    for limit in ["120 s", "20 s", "150 s"] {
        assert!(
            description.contains(limit),
            "{limit} missing: {description}"
        );
    }
    assert_eq!(
        entry["inputSchema"],
        cnis_summary_preloaded()["inputSchema"],
        "picker input schema"
    );
    let output = &entry["outputSchema"];
    assert_eq!(output["type"], "object");
    assert_eq!(output["required"], json!(["message"]));
    assert_eq!(output["properties"]["message"]["type"], "string");
    let mut statuses: Vec<&str> = output["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variant| variant["properties"]["status"]["const"].as_str().unwrap())
        .collect();
    statuses.sort();
    assert_eq!(
        statuses,
        [
            "busy",
            "cancelled",
            "failed",
            "no_desktop",
            "picker_failed",
            "picker_missing",
            "picker_timeout",
            "recognized",
            "tool_missing",
            "unrecognized",
        ]
    );
}

fn login_json() -> Value {
    json!({
        "step": "login",
        "url": "https://meu.inss.gov.br/#/login",
        "instruction": "Você abre https://meu.inss.gov.br/#/login numa aba sua, que o agente não controla, e entra com a conta gov.br. Não envie senha, código ou CPF ao agente.",
        "entry_controls": ["Entrar com gov.br"],
        "expected_controls": ["Do que você precisa?"],
        "interruptions": [
            {
                "when": "A conta gov.br pede o segundo fator, a verificação em duas etapas.",
                "action": "Você digita o código só na página do gov.br, nunca aqui. O agente não pede nem aceita o código. Sem acesso ao segundo fator, o agente pausa: a recuperação acontece na conta gov.br, não neste guia."
            },
            {
                "when": "A gov.br pede consentimento para o Meu INSS usar os dados da sua conta.",
                "action": "Você lê a tela e decide. O agente não autoriza nada no seu lugar. Se você autorizar, o agente segue para a próxima etapa."
            },
            {
                "when": "Consentimento recusado: o Meu INSS não abre.",
                "action": "Para continuar, você entra de novo no Meu INSS e autoriza. Se preferir parar, diga isso: o agente encerra sem insistir."
            }
        ],
        "confirm": "Você entrou e vê o campo Do que você precisa?",
        "next_step": "search",
        "recovery": {
            "missing": "O agente para e não adivinha. Você abre o endereço oficial https://meu.inss.gov.br/ numa aba sua. Se o botão Entrar com gov.br continuar sem aparecer, o agente pede só o texto visível da tela. Não envie captura de tela nem dados pessoais. Se mesmo assim não der, o agente indica a ficha oficial https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis.",
            "ambiguous": "O agente usa só Entrar com gov.br e nunca escolhe outro botão pela posição. Se a tela não estiver clara, o agente pede só o texto visível da opção. Não envie captura de tela nem dados pessoais.",
            "session_expired": "Se o Meu INSS voltar à tela de login no meio do caminho, você entra de novo em https://meu.inss.gov.br/ numa aba sua e o agente retoma por aqui. Nada foi enviado ao agente.",
            "cancel": "Se você parar agora, pode fechar a aba. Nada foi enviado ao agente. Para retomar depois, o agente chama guide_cnis com login."
        },
        "manual_completion": false
    })
}

#[test]
fn initialize_names_the_server_and_this_build() {
    let rig = Rig::new("initialize");
    let mut wire = Wire::spawn(&rig, &[]);
    let init = wire.initialize();
    assert_eq!(init["result"]["serverInfo"]["name"], "govbr-mcp");
    assert_eq!(
        init["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    let captured = wire.finish();
    assert_eq!(captured.code, Some(0));
}

#[test]
fn tools_list_per_mode_names_schemas_and_picker_text() {
    let rig = Rig::new("tools-list");
    let pdf = synthetic_pdf("tools-list.pdf", CNIS_PAGES);
    let pdf_arg = pdf.to_str().unwrap();
    let base = ["guide_cnis", "open_service", "search_services"];
    let all = [
        "cnis_summary",
        "guide_cnis",
        "open_service",
        "search_services",
    ];
    let modes: [(Vec<&str>, &[&str]); 4] = [
        (vec![], &base),
        (vec!["--browse"], &base),
        (vec!["--cnis-pdf", pdf_arg], &all),
        (vec!["--pick-cnis"], &all),
    ];
    for (args, expected) in modes {
        let mut wire = Wire::spawn(&rig, &args);
        wire.initialize();
        let tools = wire.tools();
        let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        names.sort();
        assert_eq!(names, expected, "{args:?}");
        for tool in &tools {
            assert_eq!(
                tool["inputSchema"]["additionalProperties"],
                json!(false),
                "{args:?} {}",
                tool["name"]
            );
        }
        let summary = tools.iter().find(|t| t["name"] == "cnis_summary");
        match args.first() {
            Some(&"--cnis-pdf") => {
                assert_eq!(summary.unwrap(), &cnis_summary_preloaded());
            }
            Some(&"--pick-cnis") => assert_picker_entry(summary.unwrap()),
            _ => assert!(summary.is_none(), "{args:?} lists cnis_summary"),
        }
        wire.finish();
    }
}

#[test]
fn search_wire_examples_for_one_many_and_none() {
    let rig = Rig::new("search-wire");
    let mut wire = Wire::spawn(&rig, &[]);
    wire.initialize();

    let one = wire.tool(
        "search_services",
        json!({ "query": "Quero meu extrato do INSS" }),
    );
    assert_eq!(ids(&one), ["cnis"]);

    let (query, expected) = fixture_case("amb-01");
    assert!(expected.len() >= 2, "amb-01 must be an ambiguous case");
    let many = wire.tool("search_services", json!({ "query": query }));
    assert_eq!(ids(&many), expected);

    let none = wire.tool("search_services", json!({ "query": "passaporte" }));
    assert_eq!(none, json!({ "services": [] }));
    wire.finish();
}

#[test]
fn guide_wire_examples_pin_login_and_check_every_step() {
    let rig = Rig::new("guide-wire");
    let mut wire = Wire::spawn(&rig, &[]);
    wire.initialize();

    assert_eq!(
        wire.tool("guide_cnis", json!({ "step": "login" })),
        login_json()
    );

    let search = wire.tool("guide_cnis", json!({ "step": "search" }));
    assert_eq!(
        search["entry_controls"],
        json!(["Extrato de Contribuições (CNIS)", "Do que você precisa?"])
    );
    assert_eq!(search["expected_controls"], json!(["Baixar Documento"]));

    for step in STEPS {
        let guide = wire.tool("guide_cnis", json!({ "step": step }));
        for field in ["cancel", "session_expired"] {
            let text = guide["recovery"][field].as_str().unwrap_or_default();
            assert!(!text.is_empty(), "{step} recovery.{field} is empty");
        }
    }

    let done = wire.tool("guide_cnis", json!({ "step": "done" }));
    assert_eq!(done["manual_completion"], json!(true));
    assert!(done.get("next_step").is_none(), "{done}");
    let instruction = done["instruction"].as_str().unwrap();
    assert!(instruction.contains("--pick-cnis"), "{instruction}");
    assert!(
        !instruction.contains("download foi verificado"),
        "{instruction}"
    );
    assert!(!instruction.contains("PDF foi verificado"), "{instruction}");
    wire.finish();
}

#[test]
fn picker_summary_wire_examples_for_recognized_and_cancelled() {
    let rig = Rig::new("picker-wire");
    let pdf = secret_pdf("picker-wire");
    rig.set_pick(&pdf);
    let mut wire = Wire::spawn(&rig, &["--pick-cnis"]);
    wire.initialize();
    assert_eq!(wire.tool("cnis_summary", json!({})), recognized_json());
    rig.set_mode("cancel");
    assert_eq!(wire.tool("cnis_summary", json!({})), cancelled_json());
    let captured = wire.finish();
    assert_clean(&captured, &pdf);
}

#[test]
fn preloaded_summary_wire_example_and_no_leaks() {
    let rig = Rig::new("preloaded-wire");
    let pdf = secret_pdf("preloaded-wire");
    let mut wire = Wire::spawn(&rig, &["--cnis-pdf", pdf.to_str().unwrap()]);
    wire.initialize();
    assert_eq!(
        wire.tool("cnis_summary", json!({})),
        json!({ "status": "recognized", "pages": 2, "distinct_month_tokens": 3 })
    );
    let captured = wire.finish();
    assert_clean(&captured, &pdf);
    assert_eq!(rig.runs("zenity"), 0, "preloaded mode never opens a dialog");
}

#[test]
fn unexpected_fields_and_out_of_range_values_are_refused() {
    let rig = Rig::new("rejects");
    let pdf = secret_pdf("rejects");
    let mut plain = Wire::spawn(&rig, &[]);
    let mut preloaded = Wire::spawn(&rig, &["--cnis-pdf", pdf.to_str().unwrap()]);
    let mut picker = Wire::spawn(&rig, &["--pick-cnis"]);
    for wire in [&mut plain, &mut preloaded, &mut picker] {
        wire.initialize();
    }
    let cases = [
        ("search_services", json!({ "query": "CNIS", "extra": 1 })),
        ("open_service", json!({ "id": "cnis", "extra": 1 })),
        ("open_service", json!({ "id": "https://www.gov.br/x" })),
        ("guide_cnis", json!({ "step": "login", "extra": 1 })),
        ("guide_cnis", json!({ "step": "finish" })),
        ("cnis_summary", json!({ "extra": 1 })),
        ("cnis_summary", json!({ "path": "/tmp/x.pdf" })),
        (
            "cnis_summary",
            json!({ "url": "https://example.invalid/x.pdf" }),
        ),
    ];
    // Without a PDF mode, cnis_summary is not listed, so those rows must fail as unknown tools.
    for (name, args) in cases {
        for (label, wire) in [
            ("plain", &mut plain),
            ("preloaded", &mut preloaded),
            ("picker", &mut picker),
        ] {
            assert!(
                wire.rejected(name, args.clone()),
                "{label} accepted {name} {args}"
            );
        }
    }
    assert_eq!(rig.runs("zenity"), 0, "a refused call opened the dialog");
    for wire in [&mut plain, &mut preloaded, &mut picker] {
        wire.finish();
    }
}

#[test]
fn pick_and_cnis_pdf_are_one_choice_and_values_are_usage_errors() {
    let rig = Rig::new("flags");
    let pdf = secret_pdf("flags");
    let path = pdf.to_str().unwrap();
    let cases: [Vec<&str>; 4] = [
        vec!["--cnis-pdf", path, "--pick-cnis"],
        vec!["--pick-cnis", "--cnis-pdf", path],
        vec!["--pick-cnis", "--pick-cnis"],
        vec!["--pick-cnis", path],
    ];
    for args in cases {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
        command.args(&args).stdin(Stdio::null());
        with_fakes(&mut command, &rig);
        let out: Output = command.output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?} wrote to stdout");
        assert_eq!(String::from_utf8_lossy(&out.stderr), USAGE, "{args:?}");
    }
    assert_eq!(rig.runs("zenity"), 0, "a usage error opened the dialog");
}

#[test]
fn picker_timeout_exit_reports_its_message() {
    let rig = Rig::new("timeout");
    rig.set_mode("exit5");
    let mut wire = Wire::spawn(&rig, &["--pick-cnis"]);
    wire.initialize();
    assert_eq!(
        wire.tool("cnis_summary", json!({})),
        json!({ "status": "picker_timeout", "message": Pick::PickerTimeout.message() })
    );
    let captured = wire.finish();
    assert_eq!(captured.code, Some(0));
}

#[test]
fn second_pick_is_busy_while_one_dialog_is_open() {
    let rig = Rig::new("busy");
    rig.set_mode("hang");
    let mut wire = Wire::spawn(&rig, &["--pick-cnis"]);
    wire.initialize();

    let first = wire.start_call("cnis_summary", json!({}));
    let pid = wait_for_pid(&rig.pid_file());
    let second = wire.tool("cnis_summary", json!({}));
    assert_eq!(
        second,
        json!({ "status": "busy", "message": Pick::Busy.message() })
    );
    assert_eq!(rig.runs("zenity"), 1, "a busy call opened a second dialog");
    assert!(!wire.saw_response(first), "the first call answered early");

    wire.cancel(first);
    assert!(
        gone_within(pid, Duration::from_secs(2)),
        "dialog {pid} survived the cancel"
    );
    rig.set_mode("cancel");
    assert_eq!(wire.tool("cnis_summary", json!({})), cancelled_json());
    assert!(
        !wire.saw_response(first),
        "rmcp answered a cancelled request"
    );
    let captured = wire.finish();
    assert_eq!(captured.code, Some(0));
}

#[test]
fn one_process_journey_searches_guides_picks_cancels_and_retries() {
    let rig = Rig::new("journey");
    let pdf = secret_pdf("journey");
    rig.set_pick(&pdf);
    rig.set_mode("pick");
    let mut wire = Wire::spawn(&rig, &["--pick-cnis", "--browse"]);
    wire.initialize();

    let found = wire.tool(
        "search_services",
        json!({ "query": "Quero meu extrato do INSS" }),
    );
    assert_eq!(ids(&found), ["cnis"]);
    for step in STEPS {
        let guide = wire.tool("guide_cnis", json!({ "step": step }));
        assert_eq!(guide["step"], json!(step));
    }
    assert_eq!(rig.runs("zenity"), 0, "guide calls opened the dialog");
    assert_eq!(rig.runs("browse"), 0, "guide calls ran browse");

    assert_eq!(wire.tool("cnis_summary", json!({})), recognized_json());
    assert_eq!(rig.runs("zenity"), 1);

    rig.set_mode("cancel");
    assert_eq!(wire.tool("cnis_summary", json!({})), cancelled_json());

    rig.set_mode("hang");
    let hung = wire.start_call("cnis_summary", json!({}));
    let pid = wait_for_pid(&rig.pid_file());
    wire.cancel(hung);
    assert!(
        gone_within(pid, Duration::from_secs(2)),
        "dialog {pid} survived the cancel"
    );

    rig.set_mode("pick");
    assert_eq!(
        wire.tool("cnis_summary", json!({})),
        recognized_json(),
        "the picker stayed busy after a cancel"
    );
    assert!(
        !wire.saw_response(hung),
        "rmcp answered a cancelled request"
    );

    let captured = wire.finish();
    assert_clean(&captured, &pdf);
}

#[test]
fn cnis_pdf_value_that_looks_like_a_flag_is_a_usage_error() {
    let rig = Rig::new("flag-values");
    let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join("flag-values-cwd");
    std::fs::create_dir_all(&work).unwrap();
    // Valid synthetic CNIS files under the names the flags would take: a usage error must not read them.
    synthetic_pdf_at(&work.join("--pick-cnis"), CNIS_PAGES);
    synthetic_pdf_at(&work.join("--browse"), CNIS_PAGES);
    for args in [["--cnis-pdf", "--pick-cnis"], ["--cnis-pdf", "--browse"]] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
        command.args(args).current_dir(&work).stdin(Stdio::null());
        with_fakes(&mut command, &rig);
        let out: Output = command.output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?} wrote to stdout");
        assert_eq!(String::from_utf8_lossy(&out.stderr), USAGE, "{args:?}");
    }
    assert_eq!(rig.runs("zenity"), 0, "a usage error opened the dialog");

    // `./` makes the same name a path, so that file is read.
    let mut wire = Wire::spawn_in(&rig, &["--cnis-pdf", "./--pick-cnis"], Some(&work));
    wire.initialize();
    assert_eq!(
        wire.tool("cnis_summary", json!({})),
        json!({ "status": "recognized", "pages": 2, "distinct_month_tokens": 3 })
    );
    assert_eq!(wire.finish().code, Some(0));
}

#[test]
fn cnis_pick_is_refused_and_never_listed_in_any_mode() {
    let rig = Rig::new("cnis-pick");
    let pdf = synthetic_pdf("cnis-pick.pdf", CNIS_PAGES);
    rig.set_pick(&pdf);
    rig.set_mode("pick");
    let mut plain = Wire::spawn(&rig, &[]);
    let mut preloaded = Wire::spawn(&rig, &["--cnis-pdf", pdf.to_str().unwrap()]);
    let mut picker = Wire::spawn(&rig, &["--pick-cnis"]);
    for (label, wire) in [
        ("plain", &mut plain),
        ("preloaded", &mut preloaded),
        ("picker", &mut picker),
    ] {
        wire.initialize();
        let listed: Vec<String> = wire
            .tools()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect();
        assert!(
            !listed.iter().any(|name| name == "cnis_pick"),
            "{label} lists cnis_pick: {listed:?}"
        );
        assert!(
            wire.rejected("cnis_pick", json!({})),
            "{label} accepted cnis_pick"
        );
    }
    assert_eq!(rig.runs("zenity"), 0, "cnis_pick opened the dialog");
    for wire in [&mut plain, &mut preloaded, &mut picker] {
        assert_eq!(wire.finish().code, Some(0));
    }
}

#[test]
fn cancel_during_processing_stops_pdftotext_and_frees_the_picker() {
    let rig = Rig::new("cancel-processing");
    let pdf = synthetic_pdf("cancel-processing.pdf", CNIS_PAGES);
    rig.set_pick(&pdf);
    rig.set_mode("pick");
    rig.set_pdftotext("hang");
    let mut wire = Wire::spawn(&rig, &["--pick-cnis"]);
    wire.initialize();

    let hung = wire.start_call("cnis_summary", json!({}));
    let pid = wait_for_pid(&rig.pdftotext_pid_file());
    assert_eq!(rig.runs("zenity"), 1, "the dialog did not pick the PDF");
    wire.cancel(hung);
    // No further calls: the server itself must reap the killed pdftotext. A zombie is a failure.
    assert!(
        reaped_within(pid, Duration::from_secs(3)),
        "pdftotext {pid} was not reaped while the server was idle"
    );
    assert!(
        !wire.saw_response(hung),
        "rmcp answered a cancelled request"
    );

    rig.set_pdftotext("run");
    assert_eq!(
        wire.tool("cnis_summary", json!({})),
        recognized_json(),
        "the picker stayed busy after a cancel during processing"
    );
    let captured = wire.finish();
    assert_clean(&captured, &pdf);
}

#[test]
#[ignore = "~20 s: the pdftotext timeout, run with --ignored"]
fn timed_out_pdftotext_is_reaped_while_the_server_is_idle() {
    let rig = Rig::new("timeout-processing");
    let pdf = synthetic_pdf("timeout-processing.pdf", CNIS_PAGES);
    rig.set_pick(&pdf);
    rig.set_mode("pick");
    rig.set_pdftotext("hang");
    let mut wire = Wire::spawn(&rig, &["--pick-cnis"]);
    wire.initialize();

    let started = Instant::now();
    let hung = wire.start_call("cnis_summary", json!({}));
    let pid = wait_for_pid(&rig.pdftotext_pid_file());
    let reply = wire
        .response(hung, Duration::from_secs(22))
        .unwrap_or_else(|| panic!("the hung pdftotext {pid} never returned a summary"));
    assert!(
        started.elapsed() < Duration::from_secs(22),
        "the timeout took {:?}",
        started.elapsed()
    );
    assert_eq!(
        reply["result"]["structuredContent"]["status"],
        json!("failed")
    );

    // No further calls: the server itself must reap the timed-out pdftotext.
    assert!(
        reaped_within(pid, Duration::from_secs(3)),
        "pdftotext {pid} was not reaped while the server was idle"
    );

    rig.set_pdftotext("run");
    assert_eq!(
        wire.tool("cnis_summary", json!({})),
        recognized_json(),
        "the picker stayed busy after a timed-out pdftotext"
    );
    let captured = wire.finish();
    assert_clean(&captured, &pdf);
}

#[test]
fn client_disconnect_with_a_dialog_open_closes_the_dialog_and_exits() {
    let rig = Rig::new("disconnect");
    rig.set_mode("hang");
    let mut wire = Wire::spawn(&rig, &["--pick-cnis"]);
    wire.initialize();
    let _pending = wire.start_call("cnis_summary", json!({}));
    let pid = wait_for_pid(&rig.pid_file());

    // rmcp keeps draining in-flight requests for about 5 s after stdin closes (W9 measured 5.04 s).
    let limit = Duration::from_secs(8);
    let started = Instant::now();
    drop(wire.stdin.take());
    let status = loop {
        if let Some(status) = wire.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < limit,
            "server still running {:?} after stdin closed",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let exit = started.elapsed();
    assert!(
        gone_within(pid, limit),
        "dialog {pid} survived the server exit after {exit:?}"
    );
    assert_eq!(status.code(), Some(0), "exit after {exit:?}");
    wire.finish();
}

#[test]
fn cancelled_dialog_is_reaped_while_the_server_is_idle() {
    let rig = Rig::new("cancel-reaped");
    rig.set_mode("hang");
    let mut wire = Wire::spawn(&rig, &["--pick-cnis"]);
    wire.initialize();

    let pending = wire.start_call("cnis_summary", json!({}));
    let pid = wait_for_pid(&rig.pid_file());
    wire.cancel(pending);
    // No further calls: the server itself must reap the killed dialog. A zombie is a failure.
    assert!(
        reaped_within(pid, Duration::from_secs(3)),
        "dialog {pid} was not reaped while the server was idle"
    );
    assert!(
        !wire.saw_response(pending),
        "rmcp answered a cancelled request"
    );

    rig.set_mode("cancel");
    assert_eq!(
        wire.tool("cnis_summary", json!({})),
        cancelled_json(),
        "the picker stayed busy after a cancel"
    );
    let pdf = synthetic_pdf("cancel-reaped.pdf", CNIS_PAGES);
    let captured = wire.finish();
    assert_clean(&captured, &pdf);
}
