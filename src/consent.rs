//! Confirmação local de salários: um diálogo Zenity na tela do usuário, pedido só antes de o
//! download com remunerações ser clicado. Só a saída 0 (Sim) aprova; qualquer outra coisa falha fechada.

use std::ffi::OsString;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::picker::{
    Dialog, capture_stderr, dialog_timeout_arg, has_display, names_missing_display,
};

const TITLE: &str = "govbr-mcp: confirmar extrato com salários";
const TEXT: &str = "O agente pediu para baixar o extrato CNIS “Vínculos, contribuições e remunerações” na janela do Meu INSS aberta pelo govbr-mcp.\n\nEsse extrato inclui os valores de salário (remunerações) de cada vínculo.\n\nSó confirme se você quer baixar esses valores agora. Se você não responder, nada será baixado.";
const OK_LABEL: &str = "Sim, baixar com salários";
const CANCEL_LABEL: &str = "Não baixar";
const PROGRAM: &str = "zenity";
/// Zenity's own `--timeout`: the person has this long to answer before the dialog closes.
const DIALOG_TIMEOUT: Duration = Duration::from_secs(90);
/// Extra wait on our side, so Zenity can close itself first on a slow desktop.
const GRACE: Duration = Duration::from_secs(5);

/// Answer of the local confirmation. Only `Approved` lets the download click happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SalaryConsent {
    /// O usuário clicou em Sim na janela local.
    Approved,
    /// Não, fechou a janela, ou o tempo acabou.
    Declined,
    /// Não foi possível mostrar a confirmação (sem ambiente gráfico, sem Zenity ou falha do diálogo).
    Unavailable,
}

/// Opens one Zenity question dialog. The program, timeout and display probe are injectable for tests.
pub(crate) struct Zenity {
    program: OsString,
    /// Arguments placed before the dialog's own: empty in production, the fake script in tests.
    leading: Vec<OsString>,
    dialog_timeout: Duration,
    grace: Duration,
    display: fn(&str) -> Option<OsString>,
}

fn process_display(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

impl Zenity {
    /// Zenity from PATH, 90 s on the dialog and 5 s of grace, the process environment for displays.
    pub(crate) fn new() -> Self {
        Self::with_program(PROGRAM, DIALOG_TIMEOUT, GRACE, process_display)
    }

    pub(crate) fn with_program(
        program: impl Into<OsString>,
        dialog_timeout: Duration,
        grace: Duration,
        display: fn(&str) -> Option<OsString>,
    ) -> Self {
        Self {
            program: program.into(),
            leading: Vec::new(),
            dialog_timeout,
            grace,
            display,
        }
    }

    /// Shows the question and waits for the answer. Nothing is stored: each call asks again.
    pub(crate) async fn ask(&self) -> SalaryConsent {
        if !has_display(self.display) {
            return SalaryConsent::Unavailable;
        }
        let Ok(child) = Command::new(&self.program)
            .args(&self.leading)
            .args(dialog_args(self.dialog_timeout))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // GTK may print here: stderr is only matched, never returned or logged.
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        else {
            return SalaryConsent::Unavailable;
        };
        let mut dialog = Dialog::new(child);
        let Some(stderr) = dialog.child().stderr.take() else {
            dialog.kill_and_reap().await;
            return SalaryConsent::Unavailable;
        };
        let limit = self.dialog_timeout + self.grace;
        let outcome = tokio::time::timeout(limit, async {
            let child = dialog.child();
            let (err, status) = tokio::join!(capture_stderr(stderr), child.wait());
            status.map(|status| (status, err))
        })
        .await;
        match outcome {
            Ok(Ok((status, err))) => {
                dialog.exited();
                consent_outcome(status.code(), &err)
            }
            Ok(Err(_)) => {
                dialog.kill_and_reap().await;
                SalaryConsent::Unavailable
            }
            Err(_) => {
                dialog.kill_and_reap().await;
                SalaryConsent::Declined
            }
        }
    }
}

fn dialog_args(timeout: Duration) -> Vec<String> {
    vec![
        "--question".into(),
        "--default-cancel".into(),
        "--no-markup".into(),
        format!("--timeout={}", dialog_timeout_arg(timeout)),
        format!("--title={TITLE}"),
        format!("--text={TEXT}"),
        format!("--ok-label={OK_LABEL}"),
        format!("--cancel-label={CANCEL_LABEL}"),
    ]
}

/// Maps the dialog's exit to an answer. Anything not listed fails closed as Unavailable.
fn consent_outcome(code: Option<i32>, stderr: &[u8]) -> SalaryConsent {
    match code {
        Some(0) => SalaryConsent::Approved,
        Some(1) if names_missing_display(stderr) => SalaryConsent::Unavailable,
        // 1: No, Escape or the window closed. 5: Zenity's own timeout.
        Some(1 | 5) => SalaryConsent::Declined,
        _ => SalaryConsent::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    const SOME_DISPLAY: fn(&str) -> Option<OsString> = |_| Some(OsString::from(":99"));
    const NO_DISPLAY: fn(&str) -> Option<OsString> = |_| None;

    fn scratch(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("govbr-consent-{}-{tag}", std::process::id()))
    }

    /// Writes a fake zenity script. It runs as `/bin/sh <script>`, so it needs no exec bit: spawning
    /// a just-written executable can fail with ETXTBSY while another test forks.
    fn fake(tag: &str, body: &str) -> PathBuf {
        let path = scratch(&format!("{tag}.sh"));
        std::fs::write(&path, format!("{body}\n")).unwrap();
        path
    }

    fn zenity(script: &Path, display: fn(&str) -> Option<OsString>) -> Zenity {
        shell_zenity(script, Duration::from_secs(90), GRACE, display)
    }

    fn shell_zenity(
        script: &Path,
        dialog_timeout: Duration,
        grace: Duration,
        display: fn(&str) -> Option<OsString>,
    ) -> Zenity {
        let mut zenity = Zenity::with_program("/bin/sh", dialog_timeout, grace, display);
        zenity.leading.push(script.as_os_str().to_owned());
        zenity
    }

    #[test]
    fn only_exit_zero_approves() {
        assert_eq!(consent_outcome(Some(0), b""), SalaryConsent::Approved);
        for code in [1, 2, 3, 4, 5, 6, 127, 255] {
            assert_ne!(
                consent_outcome(Some(code), b""),
                SalaryConsent::Approved,
                "{code}"
            );
        }
        assert_eq!(consent_outcome(None, b""), SalaryConsent::Unavailable);
    }

    #[test]
    fn exit_codes_map_to_declined_or_unavailable() {
        assert_eq!(consent_outcome(Some(1), b""), SalaryConsent::Declined);
        assert_eq!(consent_outcome(Some(5), b""), SalaryConsent::Declined);
        assert_eq!(consent_outcome(Some(3), b""), SalaryConsent::Unavailable);
        let gtk = b"Gtk-WARNING **: 12:00: Failed to open display";
        assert_eq!(consent_outcome(Some(1), gtk), SalaryConsent::Unavailable);
        let other = b"Gtk-Message: GtkDialog mapped without a transient parent";
        assert_eq!(consent_outcome(Some(1), other), SalaryConsent::Declined);
    }

    #[tokio::test]
    async fn exit_zero_approves_and_exit_one_declines() {
        let yes = fake("yes", "exit 0");
        assert_eq!(
            zenity(&yes, SOME_DISPLAY).ask().await,
            SalaryConsent::Approved
        );
        let no = fake("no", "exit 1");
        assert_eq!(
            zenity(&no, SOME_DISPLAY).ask().await,
            SalaryConsent::Declined
        );
        let timed_out = fake("timeout5", "exit 5");
        assert_eq!(
            zenity(&timed_out, SOME_DISPLAY).ask().await,
            SalaryConsent::Declined
        );
        for path in [yes, no, timed_out] {
            let _ = std::fs::remove_file(path);
        }
    }

    #[tokio::test]
    async fn gtk_display_failure_and_other_codes_are_unavailable() {
        let gtk = fake(
            "gtk",
            "echo 'Gtk-WARNING **: cannot open display: :99' >&2\nexit 1",
        );
        assert_eq!(
            zenity(&gtk, SOME_DISPLAY).ask().await,
            SalaryConsent::Unavailable
        );
        let odd = fake("code3", "exit 3");
        assert_eq!(
            zenity(&odd, SOME_DISPLAY).ask().await,
            SalaryConsent::Unavailable
        );
        let signalled = fake("signal", "kill -9 $$");
        assert_eq!(
            zenity(&signalled, SOME_DISPLAY).ask().await,
            SalaryConsent::Unavailable
        );
        for path in [gtk, odd, signalled] {
            let _ = std::fs::remove_file(path);
        }
    }

    #[tokio::test]
    async fn missing_program_is_unavailable() {
        let missing = Zenity::with_program(
            scratch("does-not-exist/zenity").as_os_str(),
            Duration::from_secs(90),
            GRACE,
            SOME_DISPLAY,
        );
        assert_eq!(missing.ask().await, SalaryConsent::Unavailable);
    }

    #[tokio::test]
    async fn no_display_is_unavailable_without_spawning() {
        let marker = scratch("no-display-ran");
        let _ = std::fs::remove_file(&marker);
        let body = format!("touch '{}'\nexit 0", marker.display());
        let program = fake("no-display", &body);
        assert_eq!(
            zenity(&program, NO_DISPLAY).ask().await,
            SalaryConsent::Unavailable
        );
        assert!(
            !marker.exists(),
            "the fake zenity must not run without a display"
        );
        let _ = std::fs::remove_file(program);
    }

    #[tokio::test]
    async fn hanging_dialog_is_declined_at_timeout_and_reaped() {
        let pid_file = scratch("hang.pid");
        // `exec` makes the sleeping process the one we spawned, so its pid tells us whether it was reaped.
        let body = format!("echo $$ > '{}'\nexec sleep 30", pid_file.display());
        let program = fake("hang", &body);
        let short = shell_zenity(
            &program,
            Duration::from_millis(100),
            Duration::from_millis(400),
            SOME_DISPLAY,
        );
        assert_eq!(short.ask().await, SalaryConsent::Declined);

        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let proc = Path::new("/proc").join(pid.trim());
        assert!(!proc.exists(), "hung dialog {} survived", pid.trim());
        let _ = std::fs::remove_file(pid_file);
        let _ = std::fs::remove_file(program);
    }

    #[tokio::test]
    async fn argv_is_a_question_with_the_exact_texts_and_timeout() {
        let argv_file = scratch("argv");
        let body = format!(
            "for a in \"$@\"; do printf '%s\\0' \"$a\"; done > '{}'\nexit 0",
            argv_file.display()
        );
        let program = fake("argv", &body);
        assert_eq!(
            zenity(&program, SOME_DISPLAY).ask().await,
            SalaryConsent::Approved
        );
        let raw = std::fs::read(&argv_file).unwrap();
        let argv: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8(part.to_vec()).unwrap())
            .collect();
        assert_eq!(
            argv,
            vec![
                "--question".to_string(),
                "--default-cancel".into(),
                "--no-markup".into(),
                "--timeout=90".into(),
                "--title=govbr-mcp: confirmar extrato com salários".into(),
                "--text=O agente pediu para baixar o extrato CNIS “Vínculos, contribuições e remunerações” na janela do Meu INSS aberta pelo govbr-mcp.\n\nEsse extrato inclui os valores de salário (remunerações) de cada vínculo.\n\nSó confirme se você quer baixar esses valores agora. Se você não responder, nada será baixado.".into(),
                "--ok-label=Sim, baixar com salários".into(),
                "--cancel-label=Não baixar".into(),
            ]
        );
        let _ = std::fs::remove_file(argv_file);
        let _ = std::fs::remove_file(program);
    }
}
