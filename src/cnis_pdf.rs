use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use crate::catalog::normalize;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_PDF_BYTES: u64 = 20 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;
const REAP_LIMIT: Duration = Duration::from_secs(2);
// Linux values; std has no named constants for them.
const O_NONBLOCK: i32 = 0o4000;
const O_NOCTTY: i32 = 0o400;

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
    summarize_with(OsStr::new("pdftotext"), path, TIMEOUT).await
}

/// Analyses one snapshot of `path`. The bytes reach `program` on stdin, never as a path.
pub(crate) async fn summarize_with(program: &OsStr, path: &Path, timeout: Duration) -> Summary {
    // One budget for the read and the tool together.
    let deadline = tokio::time::Instant::now() + timeout;
    let path = path.to_path_buf();
    let read = tokio::task::spawn_blocking(move || read_snapshot(&path));
    let Ok(Ok(Some(bytes))) = tokio::time::timeout_at(deadline, read).await else {
        return Summary::Failed;
    };
    run_pdftotext(program, bytes, deadline).await
}

/// Reads the file through one descriptor. `None` unless it stays a regular file within the limit.
fn read_snapshot(path: &Path) -> Option<Vec<u8>> {
    // Non-blocking open so a FIFO cannot hang here; the metadata check then rejects it.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK | O_NOCTTY)
        .open(path)
        .ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > MAX_PDF_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    file.by_ref()
        .take(MAX_PDF_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_PDF_BYTES {
        return None;
    }
    let after = file.metadata().ok()?;
    same_state(&before, &after).then_some(bytes)
}

/// True when two metadata reads of one open file show the same size, content time and identity.
fn same_state(before: &Metadata, after: &Metadata) -> bool {
    before.len() == after.len()
        && before.modified().ok() == after.modified().ok()
        && before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

/// Owns the pdftotext child until it has been waited for. Dropped earlier (a timeout, a failed
/// run, or a client cancel that drops the call), it kills the child and reaps it in the background:
/// a killed child nobody waits for stays a zombie under the server.
struct Pdftotext(Option<Child>);

impl Pdftotext {
    fn child(&mut self) -> &mut Child {
        self.0.as_mut().expect("the child is owned until it exits")
    }

    /// The child exited and was waited for, so Drop has nothing to kill.
    fn exited(&mut self) {
        self.0 = None;
    }
}

impl Drop for Pdftotext {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        let _ = child.start_kill();
        // Without a runtime, kill_on_drop on the command is the last resort.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = tokio::time::timeout(REAP_LIMIT, child.wait()).await;
            });
        }
    }
}

async fn run_pdftotext(program: &OsStr, bytes: Vec<u8>, deadline: tokio::time::Instant) -> Summary {
    let mut command = Command::new(program);
    command
        .args(["-q", "-enc", "UTF-8", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => return Summary::ToolMissing,
        Err(_) => return Summary::Failed,
    };
    let mut running = Pdftotext(Some(child));
    let (Some(mut stdin), Some(stdout)) =
        (running.child().stdin.take(), running.child().stdout.take())
    else {
        return Summary::Failed;
    };
    let run = async {
        let write = async move { stdin.write_all(&bytes).await.is_ok() };
        let read = async {
            let mut text = Vec::new();
            stdout
                .take(MAX_TEXT_BYTES + 1)
                .read_to_end(&mut text)
                .await
                .map(|_| text)
        };
        let (written, text) = tokio::join!(write, read);
        let text = text.ok().filter(|t| t.len() as u64 <= MAX_TEXT_BYTES)?;
        if !written {
            return None;
        }
        let status = running.child().wait().await.ok()?;
        running.exited();
        status.success().then_some(text)
    };
    match tokio::time::timeout_at(deadline, run).await {
        Ok(Some(text)) => analyze(&String::from_utf8_lossy(&text)),
        // Timeout, oversize output or a failed run: `running` drops here and reaps the child, so
        // the pick never waits on it.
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

    /// Temporary directory for one test, removed on drop.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("govbr-cnis-unit-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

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

    #[test]
    fn metadata_change_is_detected() {
        let dir = Scratch::new("state");
        let path = dir.file("a.pdf", b"abc");
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let first = file.metadata().unwrap();
        assert!(same_state(&first, &file.metadata().unwrap()));

        // Same size, later content time: the bytes may have changed under the reader.
        let later = std::time::SystemTime::now() + Duration::from_secs(3600);
        file.set_modified(later).unwrap();
        assert!(!same_state(&first, &file.metadata().unwrap()));

        // Another file with the same size and content time: the identity differs.
        let other = dir.file("b.pdf", b"abc");
        let twin = std::fs::File::options().write(true).open(&other).unwrap();
        twin.set_modified(later).unwrap();
        let twin = twin.metadata().unwrap();
        let current = file.metadata().unwrap();
        assert_eq!(twin.len(), current.len());
        assert_eq!(twin.modified().unwrap(), current.modified().unwrap());
        assert_ne!(twin.ino(), current.ino());
        assert!(!same_state(&current, &twin));

        // Size change.
        file.set_len(4).unwrap();
        assert!(!same_state(&first, &file.metadata().unwrap()));
    }

    #[tokio::test]
    async fn missing_tool_is_reported() {
        let dir = Scratch::new("tool");
        let pdf = dir.file("x.pdf", b"%PDF-1.4\n");
        let got = summarize_with(OsStr::new("/nonexistent/pdftotext"), &pdf, TIMEOUT).await;
        assert_eq!(got, Summary::ToolMissing);
    }

    #[tokio::test]
    async fn directories_and_missing_files_fail_closed() {
        let dir = Scratch::new("dirs");
        assert_eq!(summarize(&dir.0).await, Summary::Failed);
        assert_eq!(
            summarize(Path::new("/nonexistent/cnis.pdf")).await,
            Summary::Failed
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fifo_and_devices_fail_fast() {
        let dir = Scratch::new("fifo");
        let fifo = dir.0.join("pipe.pdf");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        for path in [fifo.as_path(), Path::new("/dev/zero")] {
            let got = tokio::time::timeout(Duration::from_secs(5), summarize(path)).await;
            assert_eq!(got, Ok(Summary::Failed), "{}", path.display());
        }
    }

    #[tokio::test]
    async fn size_limit_is_checked_before_pdftotext_starts() {
        let dir = Scratch::new("size");
        let limit = dir.0.join("limit.pdf");
        let over = dir.0.join("over.pdf");
        // Sparse files: no real bytes are written.
        std::fs::File::create(&limit)
            .unwrap()
            .set_len(MAX_PDF_BYTES)
            .unwrap();
        std::fs::File::create(&over)
            .unwrap()
            .set_len(MAX_PDF_BYTES + 1)
            .unwrap();
        // A missing program shows whether pdftotext was started: that gives ToolMissing.
        let missing = OsStr::new("/nonexistent/pdftotext");
        assert_eq!(
            summarize_with(missing, &limit, TIMEOUT).await,
            Summary::ToolMissing
        );
        assert_eq!(
            summarize_with(missing, &over, TIMEOUT).await,
            Summary::Failed
        );
    }
}
