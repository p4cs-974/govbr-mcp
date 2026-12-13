//! Local choice of the operator's CNIS PDF. The path comes from the file dialog only, never from MCP.

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use schemars::JsonSchema;
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdout, Command};

use crate::cnis_pdf::{self, Summary};

/// Text shown as the dialog title.
pub const NOTICE: &str = "Escolha o PDF do CNIS. O agente recebe só o reconhecimento, as páginas e a quantidade de referências MM/AAAA. Nenhum texto, valor, data ou caminho é compartilhado.";

const DIALOG: &str = "zenity";
const PDFTOTEXT: &str = "pdftotext";
const DIALOG_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_STDOUT_BYTES: u64 = 64 * 1024;
pub(crate) const MAX_STDERR_BYTES: u64 = 4 * 1024;
/// Longest wait for a killed dialog to exit, so a stuck child cannot hold the picker.
pub(crate) const REAP_LIMIT: Duration = Duration::from_secs(2);
/// GTK messages for a display it cannot open. Matched only, never returned or logged.
const NO_DISPLAY_MESSAGES: [&[u8]; 2] = [b"Failed to open display", b"cannot open display"];

/// Result of one pick. Carries no path, text or dates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Pick {
    /// O PDF escolhido parece um extrato CNIS.
    Recognized {
        pages: u32,
        /// Quantidade de tokens MM/AAAA distintos e isolados. Não é a quantidade de contribuições.
        distinct_month_tokens: u32,
    },
    /// O PDF escolhido não tem as marcas do CNIS. Nada mais é informado.
    Unrecognized,
    /// pdftotext (Poppler) não está instalado.
    ToolMissing,
    /// O arquivo escolhido não pôde ser lido como PDF dentro dos limites.
    Failed,
    /// A pessoa fechou ou cancelou o seletor sem escolher arquivo.
    Cancelled,
    /// Já existe uma seleção em andamento neste servidor.
    Busy,
    /// Não há ambiente gráfico (DISPLAY, WAYLAND_DISPLAY ou BROADWAY_DISPLAY), ou o display não pôde ser alcançado.
    NoDesktop,
    /// O seletor (Zenity) não está instalado.
    PickerMissing,
    /// O seletor ficou aberto além do tempo limite e foi fechado.
    PickerTimeout,
    /// O seletor terminou com erro ou devolveu uma resposta inválida.
    PickerFailed,
}

impl From<Summary> for Pick {
    fn from(summary: Summary) -> Self {
        match summary {
            Summary::Recognized {
                pages,
                distinct_month_tokens,
            } => Pick::Recognized {
                pages,
                distinct_month_tokens,
            },
            Summary::Unrecognized => Pick::Unrecognized,
            Summary::ToolMissing => Pick::ToolMissing,
            Summary::Failed => Pick::Failed,
        }
    }
}

impl Pick {
    /// Mensagem curta em português para o agente repassar.
    pub fn message(&self) -> &'static str {
        match self {
            Pick::Recognized { .. } => {
                "PDF reconhecido como extrato CNIS. Isso não comprova origem, titularidade, autenticidade, tempo de contribuição nem direito a benefício."
            }
            Pick::Unrecognized => "O arquivo escolhido não parece um extrato CNIS.",
            Pick::ToolMissing => "Instale o Poppler (pdftotext) para conferir o PDF.",
            Pick::Failed => {
                "Não foi possível ler o arquivo como PDF dentro dos limites (até 20 MiB e 20 s)."
            }
            Pick::Cancelled => "Nenhum arquivo foi escolhido. Nada foi lido.",
            Pick::Busy => {
                "Já há um seletor aberto. Conclua ou cancele essa escolha antes de pedir outra."
            }
            Pick::NoDesktop => {
                "Sem ambiente gráfico para abrir o seletor. Reinicie o servidor com --cnis-pdf CAMINHO para conferir um arquivo."
            }
            Pick::PickerMissing => {
                "Seletor de arquivos indisponível (instale o Zenity) ou reinicie o servidor com --cnis-pdf CAMINHO."
            }
            Pick::PickerTimeout => {
                "O seletor ficou aberto por tempo demais e foi fechado. Nada foi lido."
            }
            Pick::PickerFailed => "O seletor de arquivos falhou. Nada foi lido.",
        }
    }
}

/// Opens one local file dialog and summarises the chosen file. Clones share one busy flag.
#[derive(Clone)]
pub struct Picker {
    inner: Arc<Inner>,
}

struct Inner {
    busy: AtomicBool,
    dialog: OsString,
    pdftotext: OsString,
    dialog_timeout: Duration,
    read_timeout: Duration,
}

impl Picker {
    /// Zenity and pdftotext from PATH, 120 s for the dialog and 20 s for processing.
    pub fn new() -> Self {
        Self::with_tools(DIALOG, PDFTOTEXT, DIALOG_TIMEOUT, cnis_pdf::TIMEOUT)
    }

    /// Same flow with other programs and limits (tests and other installs).
    pub fn with_tools(
        dialog: impl Into<OsString>,
        pdftotext: impl Into<OsString>,
        dialog_timeout: Duration,
        read_timeout: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                busy: AtomicBool::new(false),
                dialog: dialog.into(),
                pdftotext: pdftotext.into(),
                dialog_timeout,
                read_timeout,
            }),
        }
    }

    /// Opens one dialog, reads the one chosen file and returns only its summary.
    /// Never accepts a path from the caller. Nothing is cached between calls.
    pub async fn pick(&self) -> Pick {
        let Some(_busy) = Busy::acquire(&self.inner.busy) else {
            return Pick::Busy;
        };
        let path = match self.choose().await {
            Ok(path) => path,
            Err(pick) => return pick,
        };
        cnis_pdf::summarize_with(&self.inner.pdftotext, &path, self.inner.read_timeout)
            .await
            .into()
    }

    async fn choose(&self) -> Result<PathBuf, Pick> {
        if !has_display(|name| std::env::var_os(name)) {
            return Err(Pick::NoDesktop);
        }
        let child = Command::new(&self.inner.dialog)
            .arg("--file-selection")
            // Zenity closes itself if the server is killed and never drops this dialog.
            .arg(format!(
                "--timeout={}",
                dialog_timeout_arg(self.inner.dialog_timeout)
            ))
            .arg(format!("--title={NOTICE}"))
            .arg("--file-filter=PDF | *.pdf *.PDF")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // GTK may print paths here: stderr is only matched, never returned or logged.
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| match e.kind() {
                ErrorKind::NotFound => Pick::PickerMissing,
                _ => Pick::PickerFailed,
            })?;
        let mut dialog = Dialog::new(child);
        let (Some(stdout), Some(stderr)) =
            (dialog.child().stdout.take(), dialog.child().stderr.take())
        else {
            dialog.kill_and_reap().await;
            return Err(Pick::PickerFailed);
        };
        let outcome = tokio::time::timeout(
            self.inner.dialog_timeout,
            dialog_output(dialog.child(), stdout, stderr),
        )
        .await;
        let (out, err, status) = match outcome {
            Ok(Ok(Some(output))) => {
                dialog.exited();
                output
            }
            Ok(Ok(None)) | Ok(Err(_)) => {
                dialog.kill_and_reap().await;
                return Err(Pick::PickerFailed);
            }
            Err(_) => {
                dialog.kill_and_reap().await;
                return Err(Pick::PickerTimeout);
            }
        };
        exit_outcome(status.code(), &err)?;
        parse_path(&out)
    }
}

impl Default for Picker {
    fn default() -> Self {
        Self::new()
    }
}

/// Owns the dialog until it has been waited for. Dropped earlier (a cancelled pick), it kills the
/// dialog and reaps it in the background: a killed child nobody waits for stays a zombie under
/// the server until the next dialog.
pub(crate) struct Dialog(Option<Child>);

impl Dialog {
    pub(crate) fn new(child: Child) -> Self {
        Self(Some(child))
    }

    pub(crate) fn child(&mut self) -> &mut Child {
        self.0.as_mut().expect("the dialog is owned until it exits")
    }

    /// The dialog exited and was waited for, so Drop has nothing to kill.
    pub(crate) fn exited(&mut self) {
        self.0 = None;
    }

    /// Kills the dialog and waits for it, at most REAP_LIMIT. If that wait times out, Drop
    /// still reaps it in the background.
    pub(crate) async fn kill_and_reap(&mut self) {
        let Some(child) = self.0.as_mut() else {
            return;
        };
        let _ = child.start_kill();
        let reaped = matches!(
            tokio::time::timeout(REAP_LIMIT, child.wait()).await,
            Ok(Ok(_))
        );
        if reaped {
            self.exited();
        }
    }
}

impl Drop for Dialog {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        let _ = child.start_kill();
        // Without a runtime, kill_on_drop on the child is the last resort.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = tokio::time::timeout(REAP_LIMIT, child.wait()).await;
            });
        }
    }
}

/// Drains stdout (capped at 64 KiB) and stderr at once, then waits. Stderr keeps its first 4 KiB
/// for the no-display check; the rest is read and discarded, never stored, so the dialog cannot
/// block on a full pipe. `None` when stdout is over the cap.
async fn dialog_output(
    child: &mut Child,
    stdout: ChildStdout,
    stderr: ChildStderr,
) -> io::Result<Option<(Vec<u8>, Vec<u8>, ExitStatus)>> {
    let mut out = Vec::new();
    let mut stdout = stdout.take(MAX_STDOUT_BYTES + 1);
    let (read_out, err) = tokio::join!(stdout.read_to_end(&mut out), capture_stderr(stderr));
    read_out?;
    if out.len() as u64 > MAX_STDOUT_BYTES {
        return Ok(None);
    }
    Ok(Some((out, err, child.wait().await?)))
}

/// Drains a dialog's stderr to its end. Keeps only the first 4 KiB, for the no-display check.
pub(crate) async fn capture_stderr(mut stderr: ChildStderr) -> Vec<u8> {
    let mut err = Vec::new();
    let _ = (&mut stderr)
        .take(MAX_STDERR_BYTES)
        .read_to_end(&mut err)
        .await;
    let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    err
}

/// Maps the dialog's exit to an outcome. Exit 1 is Cancel, but GTK also exits 1 when it cannot
/// reach a display, and then it says so on stderr.
fn exit_outcome(code: Option<i32>, stderr: &[u8]) -> Result<(), Pick> {
    match code {
        Some(0) => Ok(()),
        Some(1) if names_missing_display(stderr) => Err(Pick::NoDesktop),
        Some(1) => Err(Pick::Cancelled),
        Some(5) => Err(Pick::PickerTimeout),
        _ => Err(Pick::PickerFailed),
    }
}

pub(crate) fn names_missing_display(stderr: &[u8]) -> bool {
    NO_DISPLAY_MESSAGES
        .iter()
        .any(|needle| stderr.windows(needle.len()).any(|window| window == *needle))
}

/// Accepts exactly one absolute path line, as raw bytes so any non-UTF-8 name still works.
fn parse_path(out: &[u8]) -> Result<PathBuf, Pick> {
    let body = out.strip_suffix(b"\n").ok_or(Pick::PickerFailed)?;
    let valid = body.first() == Some(&b'/') && !body.contains(&b'\n') && !body.contains(&0);
    if !valid {
        return Err(Pick::PickerFailed);
    }
    Ok(PathBuf::from(OsString::from_vec(body.to_vec())))
}

/// Zenity's `--timeout` in whole seconds, rounded up, at least 1.
pub(crate) fn dialog_timeout_arg(limit: Duration) -> String {
    let secs = limit.as_secs() + u64::from(limit.subsec_nanos() > 0);
    secs.max(1).to_string()
}

pub(crate) fn has_display(var: impl Fn(&str) -> Option<OsString>) -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY", "BROADWAY_DISPLAY"]
        .into_iter()
        .any(|name| var(name).is_some_and(|value| !value.is_empty()))
}

/// Holds the busy flag for one pick. Dropping it releases the flag, even when the future is cancelled.
struct Busy<'a>(&'a AtomicBool);

impl Busy<'_> {
    fn acquire(flag: &AtomicBool) -> Option<Busy<'_>> {
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
            .then_some(Busy(flag))
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_map_to_outcomes() {
        assert_eq!(exit_outcome(Some(0), b""), Ok(()));
        assert_eq!(exit_outcome(Some(1), b""), Err(Pick::Cancelled));
        assert_eq!(exit_outcome(Some(5), b""), Err(Pick::PickerTimeout));
        assert_eq!(exit_outcome(Some(3), b""), Err(Pick::PickerFailed));
        assert_eq!(exit_outcome(None, b""), Err(Pick::PickerFailed));
    }

    #[test]
    fn exit_one_without_a_display_is_no_desktop() {
        let gtk = b"Gtk-WARNING **: 12:00: Failed to open display";
        assert_eq!(exit_outcome(Some(1), gtk), Err(Pick::NoDesktop));
        let broadway = b"Gtk-WARNING **: cannot open display: :99";
        assert_eq!(exit_outcome(Some(1), broadway), Err(Pick::NoDesktop));
        // Same exit code, other GTK message: the operator closed the dialog.
        let other = b"Gtk-Message: GtkDialog mapped without a transient parent";
        assert_eq!(exit_outcome(Some(1), other), Err(Pick::Cancelled));
        assert_eq!(exit_outcome(Some(1), b""), Err(Pick::Cancelled));
    }

    #[test]
    fn stdout_must_be_one_absolute_line() {
        assert_eq!(
            parse_path(b"/home/pessoa/cnis.pdf\n"),
            Ok(PathBuf::from("/home/pessoa/cnis.pdf"))
        );
        // Non-UTF-8 names are kept byte for byte.
        assert_eq!(
            parse_path(b"/tmp/\xff.pdf\n")
                .unwrap()
                .as_os_str()
                .as_encoded_bytes(),
            b"/tmp/\xff.pdf"
        );
        let bad: [&[u8]; 8] = [
            b"",
            b"\n",
            b"relativo.pdf\n",
            b"/a.pdf",
            b"/a.pdf\n\n",
            b"/a.pdf\n/b.pdf\n",
            b"/a\0.pdf\n",
            b"file:///a.pdf\n",
        ];
        for bad in bad {
            assert_eq!(parse_path(bad), Err(Pick::PickerFailed), "{bad:?}");
        }
    }

    #[test]
    fn desktop_needs_one_nonempty_display_variable() {
        let only = |name: &str| (name == "BROADWAY_DISPLAY").then(|| OsString::from(":3"));
        assert!(has_display(only));
        let empty = |name: &str| (name == "DISPLAY").then(OsString::new);
        assert!(!has_display(empty));
        assert!(!has_display(|_| None));
    }

    #[test]
    fn dialog_timeout_is_rounded_up_to_whole_seconds() {
        assert_eq!(dialog_timeout_arg(Duration::from_secs(120)), "120");
        assert_eq!(dialog_timeout_arg(Duration::from_millis(300)), "1");
        assert_eq!(dialog_timeout_arg(Duration::from_millis(1200)), "2");
        assert_eq!(dialog_timeout_arg(Duration::ZERO), "1");
    }

    #[test]
    fn busy_flag_is_released_on_drop() {
        let flag = AtomicBool::new(false);
        let first = Busy::acquire(&flag).expect("free flag");
        assert!(Busy::acquire(&flag).is_none());
        drop(first);
        assert!(Busy::acquire(&flag).is_some());
    }
}
