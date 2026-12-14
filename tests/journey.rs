//! V1-03 journey: the CNIS guide and browse behaviour, driven over stdio like a real MCP client.
//! Written against the contract in DESIGN.md, not against the current wording in src/.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService, ServiceExt};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};
use tokio::process::Command;

type Client = RunningService<RoleClient, ()>;

const OFFICIAL_PAGE: &str = "https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis";
const CNIS_LABEL: &str = "Extrato de Contribuições (CNIS)";
const SEARCH_LABEL: &str = "Do que você precisa?";
const SESSION_LABEL: &str = "Entrar com gov.br";
const STEPS: [&str; 5] = ["login", "search", "select", "download", "done"];
const FORBIDDEN: [&str; 6] = ["cpf", "senha", "codigo", "cookie", "captura", "print"];
/// Sentence-level markers that make a request for sensitive data a refusal or a page-only note.
const NEGATIONS: [&str; 7] = [
    "nao envie",
    "nunca",
    "nao peca",
    "nao pede",
    "somente na pagina",
    "so na pagina",
    "apenas na pagina",
];

async fn connect_with(args: &[&str], path: Option<&str>) -> Client {
    let mut command = Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
    command.args(args);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    ().serve(TokioChildProcess::new(command).unwrap())
        .await
        .unwrap()
}

async fn call(client: &Client, name: &'static str, args: Value) -> CallToolResult {
    let params = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    client.call_tool(params).await.unwrap()
}

async fn guide(client: &Client, step: &str) -> Value {
    call(client, "guide_cnis", json!({ "step": step }))
        .await
        .structured_content
        .unwrap()
}

/// The text content of a result.
fn content_text(result: &CallToolResult) -> String {
    let content = serde_json::to_value(&result.content).unwrap();
    content[0]["text"].as_str().unwrap().to_string()
}

/// A fresh directory for one test's fake `browse`, and the PATH that puts it first. The fake
/// writes its pid to `dir/pid` before running `body`.
fn fake_browse(test: &str, body: &str) -> (PathBuf, String) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("journey-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("browse");
    let script = format!(
        "#!/bin/sh\necho $$ > '{}'\n{body}",
        dir.join("pid").display()
    );
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (dir, path)
}

fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

fn strings_in(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| strings_in(v, out)),
        Value::Object(map) => map.values().for_each(|v| strings_in(v, out)),
        _ => {}
    }
}

/// Splits at ! ? and ; and at ". ", so a dot inside "gov.br" does not end a sentence.
fn sentences(text: &str) -> Vec<&str> {
    text.split(['!', '?', ';'])
        .flat_map(|part| part.split(". "))
        .collect()
}

fn enum_values(schema: &Value, node: &Value) -> Vec<String> {
    let node = match node.get("$ref").and_then(Value::as_str) {
        Some(reference) => &schema["$defs"][reference.rsplit('/').next().unwrap()],
        None => node,
    };
    node["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    Ready,
    Missing,
    Ambiguous,
    SessionExpired,
}

/// Client-side reading of a user's visible labels against one step's guide. Returns the kind of
/// screen and the recovery text that applies (empty when ready).
fn classify(guide: &Value, labels: &[&str]) -> (Kind, String) {
    let says = |v: &Value| v.as_str().unwrap().to_string();
    let recovery = &guide["recovery"];
    let count = |label: &str| labels.iter().filter(|l| **l == label).count();
    if guide["step"] != "login" && count(SESSION_LABEL) > 0 {
        return (Kind::SessionExpired, says(&recovery["session_expired"]));
    }
    if let Some(entry) = guide.get("entry_controls") {
        let counts: Vec<usize> = entry
            .as_array()
            .unwrap()
            .iter()
            .map(|c| count(c.as_str().unwrap()))
            .collect();
        if counts.iter().all(|&n| n == 0) {
            return (Kind::Missing, says(&recovery["missing"]));
        }
        if counts.iter().any(|&n| n > 1) {
            return (Kind::Ambiguous, says(&recovery["ambiguous"]));
        }
    }
    let expected: Vec<usize> = guide["expected_controls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| count(c.as_str().unwrap()))
        .collect();
    if expected.iter().any(|&n| n > 1) {
        return (Kind::Ambiguous, says(&recovery["ambiguous"]));
    }
    if expected.contains(&0) {
        return (Kind::Missing, says(&recovery["missing"]));
    }
    (Kind::Ready, String::new())
}

#[tokio::test]
async fn replays_the_journey_twenty_times_in_one_process() {
    let client = connect_with(&[], None).await;
    for round in 0..20 {
        let mut step = "login".to_string();
        let mut seen = Vec::new();
        loop {
            let body = guide(&client, &step).await;
            assert_eq!(guide(&client, &step).await, body, "round {round} {step}");
            assert_eq!(body["step"], json!(step));
            seen.push(step.clone());
            match body.get("next_step") {
                Some(next) => {
                    assert_ne!(step, "done");
                    assert!(body["confirm"].is_string(), "{step} advances unasked");
                    assert_eq!(body["manual_completion"], json!(false));
                    step = next.as_str().unwrap().to_string();
                }
                None => {
                    assert_eq!(step, "done");
                    assert!(body.get("confirm").is_none());
                    assert_eq!(body["manual_completion"], json!(true));
                    break;
                }
            }
        }
        assert_eq!(seen, STEPS, "round {round}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn repeated_steps_open_no_tab_even_with_browse() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("journey-no-tab-{}", std::process::id()));
    let marker = dir.join("opened");
    let (_, path) = fake_browse("no-tab", &format!(": > '{}'\nexit 1\n", marker.display()));
    let client = connect_with(&["--browse"], Some(&path)).await;
    for _ in 0..3 {
        for step in STEPS {
            guide(&client, step).await;
        }
        call(&client, "search_services", json!({ "query": "CNIS" })).await;
    }
    assert!(!marker.exists(), "a step ran the browse executable");

    let opened = call(&client, "open_service", json!({ "id": "cnis" }))
        .await
        .structured_content
        .unwrap();
    assert_eq!(opened["url"], json!(OFFICIAL_PAGE));
    assert!(
        marker.exists(),
        "the fake browse was not reached, so the test proves nothing"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn wire_shape_keeps_the_tool_and_adds_the_recovery_fields() {
    let client = connect_with(&[], None).await;
    let tools = client.list_all_tools().await.unwrap();
    let tool = tools.iter().find(|t| t.name == "guide_cnis").unwrap();
    let schema = serde_json::to_value(&*tool.input_schema).unwrap();
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["required"], json!(["step"]));
    assert_eq!(enum_values(&schema, &schema["properties"]["step"]), STEPS);

    for step in STEPS {
        let result = call(&client, "guide_cnis", json!({ "step": step })).await;
        let body = result.structured_content.clone().unwrap();
        let text = content_text(&result);

        assert!(
            body["instruction"].as_str().is_some_and(|s| !s.is_empty()),
            "{step} instruction empty"
        );
        for key in ["missing", "ambiguous", "session_expired", "cancel"] {
            let value = body["recovery"][key].as_str();
            assert!(
                value.is_some_and(|v| !v.is_empty()),
                "{step} recovery.{key} empty"
            );
        }

        // Keys with empty lists are skipped on the wire; the struct order is not observable
        // because the server serializes the object with sorted keys.
        assert!(
            serde_json::from_str::<Value>(&text).is_ok(),
            "{step} content is not JSON"
        );

        match step {
            "search" => {
                assert_eq!(body["entry_controls"], json!([CNIS_LABEL, SEARCH_LABEL]));
                assert_eq!(body["expected_controls"], json!(["Baixar Documento"]));
            }
            // The login button starts the step; the search box is what the user should see after it.
            "login" => {
                assert_eq!(body["entry_controls"], json!([SESSION_LABEL]));
                assert_eq!(body["expected_controls"], json!([SEARCH_LABEL]));
            }
            _ => assert!(
                body.get("entry_controls").is_none(),
                "{step} has entry_controls"
            ),
        }
        if step == "login" {
            let interruptions = body["interruptions"].as_array().unwrap();
            assert_eq!(interruptions.len(), 3);
            for item in interruptions {
                assert!(item["when"].as_str().is_some_and(|s| !s.is_empty()));
                assert!(item["action"].as_str().is_some_and(|s| !s.is_empty()));
            }
            let when: Vec<String> = interruptions
                .iter()
                .map(|i| fold(i["when"].as_str().unwrap()))
                .collect();
            assert!(
                when[0].contains("segundo fator") || when[0].contains("duas etapas"),
                "first interruption: {}",
                when[0]
            );
            assert!(
                when[1].contains("consentimento"),
                "second interruption: {}",
                when[1]
            );
            assert!(when[2].contains("recus"), "third interruption: {}", when[2]);
        } else {
            assert!(
                body.get("interruptions").is_none(),
                "{step} has interruptions"
            );
        }
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn missing_and_ambiguous_ask_only_for_the_visible_label() {
    let client = connect_with(&[], None).await;
    // Steps with screen controls: a missing control asks for the visible text and names the official page.
    for step in ["login", "search", "select", "download"] {
        let body = guide(&client, step).await;
        let missing = body["recovery"]["missing"].as_str().unwrap();
        assert!(
            fold(missing).contains("texto"),
            "{step} missing does not ask for the visible text: {missing}"
        );
        assert!(
            missing.contains(OFFICIAL_PAGE),
            "{step} missing lacks the official page"
        );
    }
    // Ambiguous controls ask for the visible text too, and never choose by position.
    for step in ["login", "search", "select"] {
        let body = guide(&client, step).await;
        let ambiguous = body["recovery"]["ambiguous"].as_str().unwrap();
        assert!(
            fold(ambiguous).contains("texto"),
            "{step} ambiguous does not ask for the visible text: {ambiguous}"
        );
        if step == "select" {
            assert!(
                ambiguous.contains("nunca escolhe por posição"),
                "select ambiguous may choose by position: {ambiguous}"
            );
        }
    }
    // A missing download confirmation routes back to the download step.
    let done = guide(&client, "done").await;
    assert!(
        done["recovery"]["missing"]
            .as_str()
            .unwrap()
            .contains("download")
    );
    // Two similar PDFs: the agent never asks for the file name or the file itself.
    for step in ["download", "done"] {
        let body = guide(&client, step).await;
        let ambiguous = body["recovery"]["ambiguous"].as_str().unwrap();
        for sentence in sentences(ambiguous) {
            let folded = fold(sentence);
            if folded.contains("nome do arquivo") {
                assert!(
                    NEGATIONS.iter().any(|n| folded.contains(n)),
                    "{step} asks for the file name: {sentence}"
                );
            }
        }
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn synthetic_screens_route_to_the_right_recovery() {
    let client = connect_with(&[], None).await;
    let login = guide(&client, "login").await;
    let search = guide(&client, "search").await;
    let select = guide(&client, "select").await;
    let download = guide(&client, "download").await;
    let done = guide(&client, "done").await;
    client.cancel().await.unwrap();

    // Missing: one of three options is gone.
    // Login: the entry button alone is not the expected screen; the search box confirms the step.
    assert_eq!(classify(&login, &[]).0, Kind::Missing);
    assert_eq!(classify(&login, &[SESSION_LABEL]).0, Kind::Missing);
    let login_twice = [SESSION_LABEL, SESSION_LABEL, SEARCH_LABEL];
    assert_eq!(classify(&login, &login_twice).0, Kind::Ambiguous);
    assert_eq!(
        classify(&login, &[SESSION_LABEL, SEARCH_LABEL]),
        (Kind::Ready, String::new())
    );

    let (kind, text) = classify(
        &select,
        &[
            "Vínculos e contribuições",
            "Contribuições por Ano Civil (a partir de 11/2019)",
        ],
    );
    assert_eq!(kind, Kind::Missing);
    assert_eq!(text, select["recovery"]["missing"]);
    assert!(text.contains("digita CNIS"));
    assert!(text.contains(OFFICIAL_PAGE));

    // Search entry: either control alone is enough; without one, or without Baixar Documento, the screen is missing.
    assert_eq!(
        classify(&search, &[CNIS_LABEL, "Baixar Documento"]),
        (Kind::Ready, String::new())
    );
    assert_eq!(
        classify(&search, &[SEARCH_LABEL, "Baixar Documento"]).0,
        Kind::Ready
    );
    assert_eq!(classify(&search, &["Baixar Documento"]).0, Kind::Missing);
    assert_eq!(classify(&search, &[SEARCH_LABEL]).0, Kind::Missing);

    // Ambiguous: the same control twice, never chosen by position.
    let twice = [SEARCH_LABEL, "Baixar Documento", "Baixar Documento"];
    assert_eq!(classify(&search, &twice).0, Kind::Ambiguous);
    let entry_twice = [SEARCH_LABEL, SEARCH_LABEL, "Baixar Documento"];
    let (kind, text) = classify(&search, &entry_twice);
    assert_eq!(kind, Kind::Ambiguous);
    assert_eq!(text, search["recovery"]["ambiguous"]);
    assert!(text.contains("CNIS"));
    let (kind, text) = classify(
        &select,
        &[
            "Vínculos e contribuições",
            "Vínculos e contribuições",
            "Vínculos, contribuições e remunerações",
            "Contribuições por Ano Civil (a partir de 11/2019)",
        ],
    );
    assert_eq!(kind, Kind::Ambiguous);
    assert_eq!(text, select["recovery"]["ambiguous"]);

    // Reordered options plus an unrelated label is still the same screen.
    let reordered = [
        "Sair",
        "Contribuições por Ano Civil (a partir de 11/2019)",
        "Vínculos, contribuições e remunerações",
        "Vínculos e contribuições",
    ];
    assert_eq!(classify(&select, &reordered), (Kind::Ready, String::new()));
    assert_eq!(
        classify(&search, &[SEARCH_LABEL, "Baixar Documento", "Sair"]),
        (Kind::Ready, String::new())
    );

    // Session expired: the login button is back in the middle of the journey.
    for (guide, step) in [
        (&search, "search"),
        (&select, "select"),
        (&download, "download"),
    ] {
        let (kind, text) = classify(guide, &[SESSION_LABEL]);
        assert_eq!(kind, Kind::SessionExpired, "{step}");
        assert!(text.contains("meu.inss.gov.br"), "{step}: {text}");
        assert_eq!(text, guide["recovery"]["session_expired"]);
    }

    // Consent refused: login interruption #3 says how to continue, or stop without insisting.
    let refused = &login["interruptions"][2];
    assert!(fold(refused["when"].as_str().unwrap()).contains("recus"));
    let action = fold(refused["action"].as_str().unwrap());
    assert!(
        action.contains("entra de novo") && action.contains("sem insistir"),
        "{action}"
    );

    // Second factor: the user types the code only on gov.br; without it the agent pauses.
    let factor = &login["interruptions"][0];
    assert!(fold(factor["when"].as_str().unwrap()).contains("segundo fator"));
    let action = fold(factor["action"].as_str().unwrap());
    assert!(action.contains("nao pede nem aceita"), "{action}");
    assert!(action.contains("pausa"), "{action}");

    // Download and done have no expected labels, so no label screen can mark them missing.
    assert_eq!(classify(&download, &[]), (Kind::Ready, String::new()));
    assert_eq!(classify(&done, &[]), (Kind::Ready, String::new()));
}

#[tokio::test]
async fn cancel_text_says_how_to_stop_without_asking_for_an_open() {
    let client = connect_with(&[], None).await;
    for step in STEPS {
        let body = guide(&client, step).await;
        let text = body["recovery"]["cancel"].as_str().unwrap();
        assert!(!text.is_empty(), "{step} cancel empty");
        let folded = fold(text);
        assert!(
            !folded.contains("automatic") && !folded.contains("abrir sozinho"),
            "{step} cancel asks for an automatic open: {text}"
        );
        assert!(
            folded.contains("nova aba")
                || folded.contains("pode fechar")
                || folded.contains("parar")
                || folded.contains("pare"),
            "{step} cancel does not say how to stop: {text}"
        );
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn no_step_asks_for_sensitive_data_outside_a_refusal() {
    let client = connect_with(&[], None).await;
    for step in STEPS {
        let body = guide(&client, step).await;
        let mut strings = Vec::new();
        strings_in(&body, &mut strings);
        for text in strings {
            for sentence in sentences(&text) {
                let folded = fold(sentence);
                if FORBIDDEN.iter().any(|f| folded.contains(f)) {
                    assert!(
                        NEGATIONS.iter().any(|n| folded.contains(n)),
                        "{step} asks for sensitive data: {sentence}"
                    );
                }
            }
        }
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn done_and_select_say_who_decided_and_what_the_options_mean() {
    let client = connect_with(&[], None).await;
    let done = guide(&client, "done").await;
    let text = done["instruction"].as_str().unwrap();
    for phrase in [
        "o usuário confirmou que o PDF foi salvo",
        "confirmado por ele, não verificado pelo govbr-mcp",
        "não abriu",
        "não leu",
        "o agente volta à etapa download",
    ] {
        assert!(text.contains(phrase), "done lacks {phrase:?}: {text}");
    }

    let select = guide(&client, "select").await;
    let text = select["instruction"].as_str().unwrap();
    for phrase in [
        "remunerações",
        "sem valores de salário",
        "pelo nome",
        "o agente não escolhe por você",
        "o download começa",
    ] {
        assert!(text.contains(phrase), "select lacks {phrase:?}: {text}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn browse_disconnected_returns_the_link_quickly() {
    let (_, path) = fake_browse("disconnected", "exit 1\n");
    let client = connect_with(&["--browse"], Some(&path)).await;
    let started = Instant::now();
    let body = call(&client, "open_service", json!({ "id": "cnis" }))
        .await
        .structured_content
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(body["opened"], json!(false));
    assert_eq!(body["url"], json!(OFFICIAL_PAGE));
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("Abra manualmente")
    );
    eprintln!("browse disconnected: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    client.cancel().await.unwrap();
}

#[tokio::test]
#[ignore = "~20 s; V1-03 cost gate, run with --ignored"]
async fn browse_silent_returns_the_link_after_the_call_limit() {
    let (dir, path) = fake_browse("silent", "exec sleep 60\n");
    let client = connect_with(&["--browse"], Some(&path)).await;
    let started = Instant::now();
    let body = call(&client, "open_service", json!({ "id": "cnis" }))
        .await
        .structured_content
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(body["opened"], json!(false));
    assert_eq!(body["url"], json!(OFFICIAL_PAGE));
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("Abra manualmente")
    );
    eprintln!("browse silent: {elapsed:?}");
    assert!(
        elapsed >= Duration::from_secs(19),
        "returned early: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(22), "too slow: {elapsed:?}");
    assert_fake_gone(&dir).await;
    client.cancel().await.unwrap();
}

/// Waits up to 3 s for the fake `browse` whose pid is in `dir/pid` to be gone.
async fn assert_fake_gone(dir: &Path) {
    let pid = std::fs::read_to_string(dir.join("pid")).unwrap();
    let proc = Path::new("/proc").join(pid.trim());
    let until = Instant::now() + Duration::from_secs(3);
    while proc.exists() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!proc.exists(), "fake browse {} survived", pid.trim());
}

#[tokio::test]
async fn browse_that_answers_then_hangs_on_shutdown_still_reports_opened() {
    // Answers initialize and tools/call, ignores stdin EOF and SIGTERM, then sleeps.
    let script = r#"trap '' TERM
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"0"}}}\n' "$id" ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"tab: 7"}],"isError":false}}\n' "$id" ;;
  esac
done
exec sleep 61
"#;
    let (dir, path) = fake_browse("hangs", script);
    let client = connect_with(&["--browse"], Some(&path)).await;
    let started = Instant::now();
    let body = call(&client, "open_service", json!({ "id": "cnis" }))
        .await
        .structured_content
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(body["opened"], json!(true));
    eprintln!("browse hangs on shutdown: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(15), "took {elapsed:?}");
    assert_fake_gone(&dir).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn step_wording_follows_the_contract() {
    let client = connect_with(&[], None).await;
    let login = guide(&client, "login").await;
    assert_eq!(login["url"], json!("https://meu.inss.gov.br/#/login"));
    assert_eq!(login["entry_controls"], json!(["Entrar com gov.br"]));
    assert_eq!(login["expected_controls"], json!(["Do que você precisa?"]));
    let text = login["instruction"].as_str().unwrap();
    assert!(text.contains("aba sua"), "login: {text}");
    assert!(
        text.contains("Não envie senha, código ou CPF ao agente."),
        "login: {text}"
    );

    let search = guide(&client, "search").await;
    let text = search["instruction"].as_str().unwrap();
    assert!(
        text.contains("Baixar Documento") && text.contains("ainda não escolhe"),
        "search: {text}"
    );

    let download = guide(&client, "download").await;
    assert_eq!(
        download["confirm"],
        json!("O PDF está salvo no seu computador?")
    );
    let text = download["instruction"].as_str().unwrap();
    assert!(text.contains("Não envie o arquivo ao agente."), "{text}");

    let done = guide(&client, "done").await;
    let text = done["instruction"].as_str().unwrap();
    for phrase in ["--cnis-pdf", "cnis_summary", "encerra sem abrir arquivos"] {
        assert!(text.contains(phrase), "done lacks {phrase:?}: {text}");
    }
    client.cancel().await.unwrap();
}
