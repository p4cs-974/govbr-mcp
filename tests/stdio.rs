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
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, pdf).unwrap();
    path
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
