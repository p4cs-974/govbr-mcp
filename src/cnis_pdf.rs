use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::catalog::normalize;

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_PDF_BYTES: u64 = 20 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;

/// What the server learned from the operator's PDF. Carries no dates, values, text or path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Summary {
    /// O PDF parece um extrato CNIS.
    Recognized {
        pages: u32,
        /// Quantidade de tokens MM/AAAA distintos e isolados. Não é a quantidade de contribuições.
        distinct_month_tokens: u32,
    },
    /// O PDF não tem as marcas do CNIS. Nada mais é informado.
    Unrecognized,
    /// pdftotext não está instalado.
    ToolMissing,
    /// O arquivo não pôde ser lido como PDF dentro dos limites.
    Failed,
}

pub async fn summarize(path: &Path) -> Summary {
    summarize_with("pdftotext", path, TIMEOUT).await
}

async fn summarize_with(program: &str, path: &Path, timeout: Duration) -> Summary {
    // An absolute path never starts with '-', so pdftotext cannot read it as an option.
    let Ok(path) = std::fs::canonicalize(path) else {
        return Summary::Failed;
    };
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_PDF_BYTES => {}
        _ => return Summary::Failed,
    }
    let mut command = Command::new(program);
    command
        .args(["-q", "-enc", "UTF-8"])
        .arg(&path)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => return Summary::ToolMissing,
        Err(_) => return Summary::Failed,
    };
    let Some(stdout) = child.stdout.take() else {
        return Summary::Failed;
    };
    let run = async {
        let mut text = Vec::new();
        stdout
            .take(MAX_TEXT_BYTES + 1)
            .read_to_end(&mut text)
            .await
            .ok()?;
        if text.len() as u64 > MAX_TEXT_BYTES {
            return None;
        }
        child.wait().await.ok()?.success().then_some(text)
    };
    // Dropping the child on timeout or oversize output kills it.
    match tokio::time::timeout(timeout, run).await {
        Ok(Some(text)) => analyze(&String::from_utf8_lossy(&text)),
        _ => Summary::Failed,
    }
}

fn analyze(text: &str) -> Summary {
    let words = format!(" {} ", normalize(text));
    let cnis = words.contains(" cnis ")
        && (words.contains(" extrato previdenciario ")
            || words.contains(" cadastro nacional de informacoes sociais "));
    if !cnis {
        return Summary::Unrecognized;
    }
    Summary::Recognized {
        // pdftotext ends every page with a form feed.
        pages: text.matches('\x0c').count() as u32,
        distinct_month_tokens: month_tokens(text) as u32,
    }
}

/// Counts distinct MM/YYYY tokens not glued to digits or slashes, so a DD/MM/YYYY date adds none.
fn month_tokens(text: &str) -> usize {
    let b = text.as_bytes();
    let glued = |i: usize| b.get(i).is_some_and(|c| c.is_ascii_digit() || *c == b'/');
    let mut seen = HashSet::new();
    for i in 0..b.len().saturating_sub(6) {
        let w = &b[i..i + 7];
        let shape = w[2] == b'/'
            && w[..2].iter().chain(&w[3..]).all(u8::is_ascii_digit)
            && matches!(&w[..2], [b'0', b'1'..=b'9'] | [b'1', b'0'..=b'2'])
            && matches!(&w[3..5], b"19" | b"20");
        if shape && (i == 0 || !glued(i - 1)) && !glued(i + 7) {
            seen.insert(w);
        }
    }
    seen.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CNIS: &str = "CNIS - Cadastro Nacional de Informações Sociais\nExtrato Previdenciário\n";

    #[test]
    fn needs_cnis_and_a_second_marker() {
        assert_eq!(
            analyze("Cadastro Nacional de Informações Sociais\x0c"),
            Summary::Unrecognized
        );
        assert_eq!(analyze("CNIS\x0c"), Summary::Unrecognized);
        assert_eq!(
            analyze("Fatura do cartão 01/2024\x0c"),
            Summary::Unrecognized
        );
        assert!(matches!(
            analyze(&format!("{CNIS}\x0c\x0c")),
            Summary::Recognized { pages: 2, .. }
        ));
    }

    #[test]
    fn counts_distinct_standalone_month_tokens() {
        let text =
            "01/2020 01/2020 12/2019 (03/2021) 13/2020 00/2020 15/03/2022 03/20221 1/2020 07/1850";
        assert_eq!(month_tokens(text), 3);
        assert_eq!(month_tokens("02/2020"), 1);
        assert_eq!(month_tokens(""), 0);
    }

    #[tokio::test]
    async fn missing_tool_is_reported() {
        let pdf = std::env::current_exe().unwrap();
        let got = summarize_with("/nonexistent/pdftotext", &pdf, TIMEOUT).await;
        assert_eq!(got, Summary::ToolMissing);
    }

    #[tokio::test]
    async fn directories_and_missing_files_fail_closed() {
        let dir = std::env::temp_dir();
        assert_eq!(summarize(&dir).await, Summary::Failed);
        assert_eq!(
            summarize(Path::new("/nonexistent/cnis.pdf")).await,
            Summary::Failed
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failing_or_silent_tool_fails_closed() {
        let pdf = std::env::current_exe().unwrap();
        assert_eq!(
            summarize_with("false", &pdf, TIMEOUT).await,
            Summary::Failed
        );

        let silent = pdf.with_file_name(format!("silent-pdftotext-{}", std::process::id()));
        std::fs::write(&silent, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&silent, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let started = std::time::Instant::now();
        let got = summarize_with(silent.to_str().unwrap(), &pdf, Duration::from_millis(300)).await;
        std::fs::remove_file(&silent).unwrap();
        assert_eq!(got, Summary::Failed);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
