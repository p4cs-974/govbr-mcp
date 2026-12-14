use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService, ServiceExt};
use rmcp::transport::TokioChildProcess;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

#[derive(Deserialize)]
struct Fixture {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    kind: String,
    query: String,
    expected: Vec<String>,
}

fn fixture() -> Vec<Case> {
    serde_json::from_str::<Fixture>(include_str!("fixtures/queries.json"))
        .unwrap()
        .cases
}

async fn connect(args: &[&OsStr], path: Option<&OsStr>) -> RunningService<RoleClient, ()> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
    command.args(args);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    ().serve(TokioChildProcess::new(command).unwrap())
        .await
        .unwrap()
}

async fn call(
    client: &RunningService<RoleClient, ()>,
    name: &'static str,
    args: Value,
) -> Result<CallToolResult, String> {
    let params = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    client.call_tool(params).await.map_err(|e| e.to_string())
}

/// The `services` array returned by search_services for one query.
async fn services(client: &RunningService<RoleClient, ()>, query: &str) -> Vec<Value> {
    let body = call(client, "search_services", json!({ "query": query }))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    body["services"].as_array().unwrap().clone()
}

fn ids(services: &[Value]) -> Vec<&str> {
    services.iter().map(|s| s["id"].as_str().unwrap()).collect()
}

/// Pass rules from tests/fixtures/queries.json.
fn passes(case: &Case, services: &[Value]) -> bool {
    let got = ids(services);
    match case.kind.as_str() {
        "specific" => got.first().copied() == case.expected.first().map(String::as_str),
        "ambiguous" => {
            let want: BTreeSet<&str> = case.expected.iter().map(String::as_str).collect();
            let have: BTreeSet<&str> = got.iter().copied().collect();
            got.is_empty() || have == want
        }
        "uncovered" => got.is_empty(),
        _ => false,
    }
}

/// Removes the directory on drop, including after a failed assertion.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("govbr-discovery-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn fixture_composition_is_frozen() {
    let cases = fixture();
    assert_eq!(cases.len(), 50);

    let unique: BTreeSet<&str> = cases.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(unique.len(), 50, "duplicate case ids");

    let count = |kind: &str| cases.iter().filter(|c| c.kind == kind).count();
    assert_eq!(count("specific"), 40);
    assert_eq!(count("ambiguous"), 5);
    assert_eq!(count("uncovered"), 5);

    for id in ["cpf", "fiscal", "cnis", "ctps", "ir"] {
        let prefix = format!("{id}-");
        let specific: Vec<&Case> = cases
            .iter()
            .filter(|c| c.kind == "specific" && c.id.starts_with(&prefix))
            .collect();
        assert_eq!(specific.len(), 8, "{id} needs eight specific cases");
        assert!(
            specific
                .iter()
                .all(|c| c.expected.len() == 1 && c.expected[0] == id),
            "{id} has a specific case with the wrong expected id"
        );
    }
    for c in cases.iter().filter(|c| c.kind == "ambiguous") {
        assert!(c.expected.len() >= 2, "{} needs two or more ids", c.id);
    }
    for c in cases.iter().filter(|c| c.kind == "uncovered") {
        assert!(c.expected.is_empty(), "{} must expect no services", c.id);
    }

    let find = |query: &str| {
        cases
            .iter()
            .find(|c| c.query == query)
            .unwrap_or_else(|| panic!("mandatory query missing: {query}"))
    };
    assert_eq!(find("meu extrato").kind, "ambiguous");
    let vinculos = find("meus vínculos sem salários");
    assert_eq!(vinculos.kind, "specific");
    assert_eq!(vinculos.expected, ["cnis"]);
    let irpf = find("IRPF");
    assert_eq!(irpf.kind, "specific");
    assert_eq!(irpf.expected, ["ir"]);
    assert_eq!(find("passaporte").kind, "uncovered");
}

#[tokio::test]
async fn search_quality_meets_the_v1_bar() {
    let cases = fixture();
    let client = connect(&[], None).await;

    // (passed, total) per kind.
    let mut score: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut failures = Vec::new();
    for case in &cases {
        let found = services(&client, &case.query).await;
        let pass = passes(case, &found);
        let entry = score.entry(case.kind.as_str()).or_default();
        entry.1 += 1;
        if pass {
            entry.0 += 1;
        } else {
            failures.push((
                case.kind.as_str(),
                format!(
                    "{} | {} | [{}] | [{}]",
                    case.id,
                    case.query,
                    case.expected.join(", "),
                    ids(&found).join(", ")
                ),
            ));
        }
    }
    client.cancel().await.unwrap();

    let (specific_pass, specific_total) = score["specific"];
    let (ambiguous_pass, ambiguous_total) = score["ambiguous"];
    let (uncovered_pass, uncovered_total) = score["uncovered"];
    let total_pass = specific_pass + ambiguous_pass + uncovered_pass;
    let summary = format!(
        "discovery score: specific {specific_pass}/{specific_total} (min 38), ambiguous {ambiguous_pass}/{ambiguous_total}, uncovered {uncovered_pass}/{uncovered_total}, total {total_pass}/50"
    );
    println!("{summary}");

    let table: String = failures
        .iter()
        .map(|(_, line)| format!("\n  {line}"))
        .collect();
    if !failures.is_empty() {
        println!("failing cases (id | query | expected | got):{table}");
    }

    let hard_failures = failures
        .iter()
        .filter(|(kind, _)| *kind != "specific")
        .count();
    assert!(
        specific_pass >= 38 && hard_failures == 0,
        "{summary}\nfailing cases (id | query | expected | got):{table}"
    );
}

#[tokio::test]
async fn clarification_flow_from_the_v1_example() {
    let client = connect(&[], None).await;

    let ambiguous = services(&client, "meu extrato").await;
    let got = ids(&ambiguous);
    assert!(
        got.len() >= 2 && got.contains(&"cnis"),
        "\"meu extrato\" must clarify with cnis among 2+ services, got {got:?}"
    );

    let contributions = services(&client, "contribuições do INSS").await;
    assert_eq!(ids(&contributions).first().copied(), Some("cnis"));

    let passport = call(&client, "search_services", json!({ "query": "passaporte" }))
        .await
        .unwrap();
    assert_eq!(
        passport.structured_content.unwrap(),
        json!({ "services": [] })
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn minimum_wage_question_is_not_a_cnis_request() {
    let client = connect(&[], None).await;
    for query in [
        "INSS salário mínimo",
        "valor do salário mínimo INSS",
        "pensão por morte salário mínimo INSS",
    ] {
        assert_eq!(
            services(&client, query).await,
            Vec::<Value>::new(),
            "{query}"
        );
    }
    for query in [
        "meu CNIS mostra salário mínimo",
        "salário mínimo INSS extrato",
        "meus vínculos e salário mínimo no INSS",
    ] {
        let found = services(&client, query).await;
        assert_eq!(ids(&found), ["cnis"], "{query}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn search_never_opens_a_browser() {
    let dir = TempDir::new();
    let marker = dir.0.join("opened");
    let fake = dir.0.join("browse");
    std::fs::write(
        &fake,
        format!("#!/bin/sh\nprintf 'opened\\n' >> '{}'\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let original = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(dir.0.clone()).chain(std::env::split_paths(&original)),
    )
    .unwrap();

    let client = connect(&["--browse".as_ref()], Some(&path)).await;
    let cases = fixture();
    for _ in 0..2 {
        for case in &cases {
            services(&client, &case.query).await;
        }
    }
    client.cancel().await.unwrap();

    assert!(
        !marker.exists(),
        "search_services ran the browse command: {}",
        marker.display()
    );
}

#[tokio::test]
async fn wire_shape_is_stable_and_deterministic() {
    let cases = fixture();
    let client = connect(&[], None).await;

    let mut first = Vec::new();
    for case in &cases {
        let found = services(&client, &case.query).await;
        for service in &found {
            let keys: BTreeSet<&str> = service
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(
                keys,
                BTreeSet::from(["id", "instructions", "title", "url"]),
                "{}: unexpected keys in {service}",
                case.id
            );
            let url = service["url"].as_str().unwrap();
            assert!(
                url.starts_with("https://www.gov.br/pt-br/servicos/"),
                "{}: unexpected url {url}",
                case.id
            );
        }
        first.push(found);
    }

    for (case, before) in cases.iter().zip(&first) {
        assert_eq!(
            &services(&client, &case.query).await,
            before,
            "{} changed between calls",
            case.id
        );
    }
    client.cancel().await.unwrap();
}
