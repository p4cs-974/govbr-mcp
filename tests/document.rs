//! Picker and CNIS PDF checks through the public API only.
//!
//! The dialog and pdftotext are fake `#!/bin/sh` scripts written once per test process.
//! Picker cases need desktop variables. Edition 2024 makes `std::env::set_var` unsafe, so instead
//! of setting them in-process, each case runs in a child process: this test binary again, with the
//! variables set on that child's `Command`.

use std::ffi::OsStr;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use govbr_mcp::cnis_pdf::{self, Summary};
use govbr_mcp::picker::{NOTICE, Pick, Picker};
use serde_json::{Value, json};

/// Set in the child process to the case it must run.
const CHILD_CASE: &str = "GOVBR_DOCUMENT_CASE";
const LONG: Duration = Duration::from_secs(10);
const MAX_PDF_BYTES: u64 = 20 * 1024 * 1024;
/// Fictitious markers that must never reach child output.
const LEAK_MARKERS: [&str; 4] = [
    "MARCADOR-FICTICIO-V104",
    "FULANO DE TESTE",
    "000.000.000-00",
    "MARCADOR-CAMINHO-V104",
];

/// Two pages, three distinct MM/AAAA tokens.
const CNIS_2P: &[&[&str]] = &[
    &[
        "CNIS - Cadastro Nacional de Informacoes Sociais",
        "Extrato Previdenciario",
        "01/2020 1.234,56",
    ],
    &["02/2020 1.300,00", "03/2020 1.000,00"],
];

const ZENITY_SH: &str = r#"#!/bin/sh
# Fake zenity. Call k runs action k of $FAKE_PLAN (default: pick). Argv and call count go to $FAKE_LOG_DIR.
# pick: sleeps $FAKE_SLEEP, optionally replaces $FAKE_PICK with $FAKE_SWAP (atomic mv), logs the
# path on stderr, then prints $FAKE_OUT (or $FAKE_PICK). cancel: exit 1. exit: exit $FAKE_EXIT.
# hang: records its pid in dialog.pid and sleeps. nodisplay: GTK noise on stderr, exit 1 (display
# unreachable). noisycancel: GTK noise on stderr, exit 1 (the user cancelled). bigstderr: 200 KiB
# of GTK noise on stderr, then the pick on stdout, exit 0.
log="$FAKE_LOG_DIR"
printf '%s\n' "$@" > "$log/argv"
n=$(( $(cat "$log/calls" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$log/calls"
case "$(printf '%s' "${FAKE_PLAN:-pick}" | cut -d, -f"$n")" in
  pick)
    sleep "${FAKE_SLEEP:-0}"
    if [ -n "${FAKE_SWAP:-}" ]; then
      cp "$FAKE_SWAP" "$FAKE_PICK.new" && mv -f "$FAKE_PICK.new" "$FAKE_PICK"
    fi
    printf '%s\n' "$FAKE_PICK" >&2
    if [ -n "${FAKE_OUT+x}" ]; then printf '%b' "$FAKE_OUT"; else printf '%s\n' "$FAKE_PICK"; fi
    ;;
  nodisplay)
    printf '%s\n' '(zenity:123): Gtk-WARNING **: 12:00:00.000: Failed to open display' >&2
    exit 1 ;;
  noisycancel)
    printf '%s\n' 'Gtk-Message: 12:00:00.000: GtkDialog mapped without a transient parent. This is discouraged.' >&2
    exit 1 ;;
  bigstderr)
    head -c 204800 /dev/zero | tr '\0' 'x' >&2
    printf '%s\n' "$FAKE_PICK"
    exit 0 ;;
  cancel) exit 1 ;;
  exit) exit "${FAKE_EXIT:-0}" ;;
  hang) echo $$ > "$log/dialog.pid"; exec sleep 30 ;;
  *) exit 1 ;;
esac
"#;

const PDFTOTEXT_HANG_SH: &str = r#"#!/bin/sh
# Fake pdftotext that never finishes. Its pid goes to pdftotext.pid.
echo $$ > "$FAKE_LOG_DIR/pdftotext.pid"
exec sleep 30
"#;

const PDFTOTEXT_RECORD_SH: &str = r#"#!/bin/sh
# Fake pdftotext that records each start, then runs the real tool.
echo started >> "$FAKE_LOG_DIR/pdftotext.log"
exec pdftotext "$@"
"#;

const SCRIPTS: [(&str, &str); 3] = [
    ("zenity.sh", ZENITY_SH),
    ("pdftotext-hang.sh", PDFTOTEXT_HANG_SH),
    ("pdftotext-record.sh", PDFTOTEXT_RECORD_SH),
];

#[derive(Clone, Copy)]
enum Desktop {
    /// BROADWAY_DISPLAY set; DISPLAY and WAYLAND_DISPLAY removed.
    Broadway,
    /// No display variable at all.
    Absent,
}

struct Outcome {
    /// The value the case computed (the child prints it as `RESULT <json>`).
    value: Value,
    /// Child stdout and stderr together. Empty when this process is the child itself.
    output: String,
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("document-fixture")
}

fn script(name: &str) -> std::ffi::OsString {
    fixture_dir().join(name).into_os_string()
}

/// Writes the fake tools once, before any of them is spawned (writing a script that another
/// thread is executing or forking would fail with ETXTBSY). Only the parent writes: a child
/// process runs one case and must not rewrite scripts that another case may be executing.
fn ensure_fixture() {
    if std::env::var_os(CHILD_CASE).is_some() {
        return;
    }
    static READY: OnceLock<()> = OnceLock::new();
    READY.get_or_init(|| {
        let dir = fixture_dir();
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in SCRIPTS {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    });
}

fn case_dir(case: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("document")
        .join(case)
}

fn fresh_dir(case: &str) -> PathBuf {
    let dir = case_dir(case);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes a synthetic PDF with one page per entry, each line drawn as Helvetica text.
/// Same generator as tests/stdio.rs.
fn write_pdf(path: &Path, pages: &[&[&str]]) {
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

fn zenity_picker() -> Picker {
    Picker::with_tools(script("zenity.sh"), "pdftotext", LONG, LONG)
}

fn recognized_2p() -> Value {
    json!({ "status": "recognized", "pages": 2, "distinct_month_tokens": 3 })
}

/// Runs `body` as the picker case `case`. In the parent it spawns this test binary with the
/// desktop variables for that desktop and reads the child's `RESULT` line. In the child it runs
/// `body` and prints the result. The test's own assertions run in both.
async fn scenario<F: Future<Output = Value>>(
    case: &str,
    desktop: Desktop,
    env: &[(&str, &OsStr)],
    body: F,
) -> Outcome {
    if std::env::var(CHILD_CASE).is_ok_and(|v| v == case) {
        let value = body.await;
        println!("RESULT {value}");
        return Outcome {
            value,
            output: String::new(),
        };
    }
    ensure_fixture();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", case, "--nocapture", "--test-threads=1"])
        .env(CHILD_CASE, case)
        .env("FAKE_LOG_DIR", case_dir(case))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("BROADWAY_DISPLAY")
        .envs(env.iter().copied());
    if matches!(desktop, Desktop::Broadway) {
        command.env("BROADWAY_DISPLAY", ":fake");
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "child case {case} failed ({})\n--- stdout\n{stdout}\n--- stderr\n{stderr}",
        output.status
    );
    let json = stdout
        .lines()
        .find_map(|line| line.split_once("RESULT ").map(|(_, json)| json))
        .expect("child printed no RESULT line");
    Outcome {
        value: serde_json::from_str(json).unwrap(),
        output: stdout + &stderr,
    }
}

/// True once the pid in `pid_file` has no /proc entry at all. A zombie (`Z`) is not reaped.
/// Async, so the runtime can run a reaping task while this waits. Polls for up to 3 s.
async fn process_reaped(pid_file: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    let pid: u32 = loop {
        let parsed = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|text| text.trim().parse().ok());
        if let Some(pid) = parsed {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "hung fake never recorded its pid in {}",
            pid_file.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let entry = PathBuf::from(format!("/proc/{pid}"));
    loop {
        if !entry.exists() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// True when the pid in `pid_file` has no /proc entry. Blocking on purpose: call it right after
/// `pick()` returns, with no `.await` in between, so the runtime gets no turn to reap an orphan.
/// Only a reap done by `pick()` itself can pass. Polls for at most 500 ms.
fn reaped_now(pid_file: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    let pid: u32 = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or_else(|| panic!("hung fake never recorded its pid in {}", pid_file.display()));
    let entry = PathBuf::from(format!("/proc/{pid}"));
    loop {
        if !entry.exists() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Picker cases. Each runs in a child process; the body is what the child computes.

#[tokio::test]
async fn selecting_a_cnis_pdf_returns_its_summary() {
    let case = "selecting_a_cnis_pdf_returns_its_summary";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, recognized_2p());
}

#[tokio::test]
async fn cancel_then_pick_again_gives_fresh_results() {
    let case = "cancel_then_pick_again_gives_fresh_results";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[
            ("FAKE_PICK", pdf.as_os_str()),
            ("FAKE_PLAN", OsStr::new("pick,cancel,pick")),
        ],
        async {
            let picker = zenity_picker();
            json!([
                picker.pick().await,
                picker.pick().await,
                picker.pick().await
            ])
        },
    )
    .await;
    assert_eq!(
        run.value,
        json!([recognized_2p(), { "status": "cancelled" }, recognized_2p()])
    );
}

#[tokio::test]
async fn second_pick_while_dialog_is_open_is_busy() {
    let case = "second_pick_while_dialog_is_open_is_busy";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[
            ("FAKE_PICK", pdf.as_os_str()),
            ("FAKE_SLEEP", OsStr::new("1")),
        ],
        async {
            let picker = zenity_picker();
            let (first, second) = tokio::join!(picker.pick(), async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let started = Instant::now();
                let second = picker.pick().await;
                assert!(
                    started.elapsed() < Duration::from_millis(500),
                    "Busy must not wait for the open dialog"
                );
                second
            });
            json!([first, second])
        },
    )
    .await;
    assert_eq!(run.value, json!([recognized_2p(), { "status": "busy" }]));
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert_eq!(calls.trim(), "1", "exactly one dialog must be launched");
}

#[tokio::test]
async fn file_replaced_by_the_dialog_is_read_as_it_is_then() {
    let case = "file_replaced_by_the_dialog_is_read_as_it_is_then";
    let dir = fresh_dir(case);
    let pdf = dir.join("escolhido.pdf");
    let swap = dir.join("fatura.pdf");
    write_pdf(&pdf, CNIS_2P);
    write_pdf(&swap, &[&["Fatura do cartao", "Vencimento 01/2025"]]);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[
            ("FAKE_PICK", pdf.as_os_str()),
            ("FAKE_SWAP", swap.as_os_str()),
        ],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "unrecognized" }));
}

#[tokio::test]
async fn same_path_changed_between_picks_is_read_again() {
    let case = "same_path_changed_between_picks_is_read_again";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[
            ("FAKE_PICK", pdf.as_os_str()),
            ("FAKE_PLAN", OsStr::new("pick,pick")),
        ],
        async {
            let picker = zenity_picker();
            let first = picker.pick().await;
            write_pdf(
                &pdf,
                &[&["CNIS", "Extrato Previdenciario", "04/2021 1.000,00"]],
            );
            json!([first, picker.pick().await])
        },
    )
    .await;
    assert_eq!(
        run.value,
        json!([
            recognized_2p(),
            { "status": "recognized", "pages": 1, "distinct_month_tokens": 1 }
        ])
    );
}

#[tokio::test]
async fn pdf_without_text_is_unrecognized() {
    let case = "pdf_without_text_is_unrecognized";
    let dir = fresh_dir(case);
    let pdf = dir.join("vazio.pdf");
    write_pdf(&pdf, &[&[], &[]]);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "unrecognized" }));
}

#[tokio::test]
async fn oversize_file_fails_before_pdftotext_starts() {
    let case = "oversize_file_fails_before_pdftotext_starts";
    let dir = fresh_dir(case);
    let big = dir.join("grande.pdf");
    // Sparse file: one byte over the limit, no real data written.
    std::fs::File::create(&big)
        .unwrap()
        .set_len(MAX_PDF_BYTES + 1)
        .unwrap();
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", big.as_os_str())],
        async {
            let picker = Picker::with_tools(
                script("zenity.sh"),
                script("pdftotext-record.sh"),
                LONG,
                LONG,
            );
            json!(picker.pick().await)
        },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "failed" }));
    assert!(
        !dir.join("pdftotext.log").exists(),
        "pdftotext must not start for an oversize file"
    );
}

#[tokio::test]
async fn dialog_exit_3_is_picker_failed() {
    let case = "dialog_exit_3_is_picker_failed";
    fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[
            ("FAKE_PLAN", OsStr::new("exit")),
            ("FAKE_EXIT", OsStr::new("3")),
        ],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "picker_failed" }));
}

#[tokio::test]
async fn dialog_exit_5_is_picker_timeout() {
    let case = "dialog_exit_5_is_picker_timeout";
    fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[
            ("FAKE_PLAN", OsStr::new("exit")),
            ("FAKE_EXIT", OsStr::new("5")),
        ],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "picker_timeout" }));
}

#[tokio::test]
async fn relative_path_from_dialog_is_picker_failed() {
    let case = "relative_path_from_dialog_is_picker_failed";
    fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_OUT", OsStr::new("relativo.pdf\n"))],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "picker_failed" }));
}

#[tokio::test]
async fn unreachable_display_is_no_desktop() {
    let case = "unreachable_display_is_no_desktop";
    fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PLAN", OsStr::new("nodisplay"))],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "no_desktop" }));
    assert!(
        !run.output.contains("Failed to open display"),
        "GTK output must never reach child output"
    );
}

#[tokio::test]
async fn cancel_with_gtk_noise_is_cancelled() {
    let case = "cancel_with_gtk_noise_is_cancelled";
    fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PLAN", OsStr::new("noisycancel"))],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "cancelled" }));
    assert!(
        !run.output.contains("GtkDialog mapped"),
        "GTK output must never reach child output"
    );
}

#[tokio::test]
async fn dialog_flooding_stderr_still_returns_its_choice() {
    let case = "dialog_flooding_stderr_still_returns_its_choice";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let started = Instant::now();
    let run = scenario(
        case,
        Desktop::Broadway,
        &[
            ("FAKE_PLAN", OsStr::new("bigstderr")),
            ("FAKE_PICK", pdf.as_os_str()),
        ],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, recognized_2p());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a dialog writing 200 KiB to stderr must not block until the dialog timeout"
    );
}

#[tokio::test]
async fn missing_dialog_program_is_picker_missing() {
    let case = "missing_dialog_program_is_picker_missing";
    fresh_dir(case);
    let run = scenario(case, Desktop::Broadway, &[], async {
        let picker = Picker::with_tools("/nonexistent/zenity", "pdftotext", LONG, LONG);
        json!(picker.pick().await)
    })
    .await;
    assert_eq!(run.value, json!({ "status": "picker_missing" }));
}

#[tokio::test]
async fn missing_pdftotext_is_tool_missing() {
    let case = "missing_pdftotext_is_tool_missing";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async {
            let picker =
                Picker::with_tools(script("zenity.sh"), "/nonexistent/pdftotext", LONG, LONG);
            json!(picker.pick().await)
        },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "tool_missing" }));
}

#[tokio::test]
async fn failing_pdftotext_is_failed() {
    let case = "failing_pdftotext_is_failed";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async {
            let picker = Picker::with_tools(script("zenity.sh"), "false", LONG, LONG);
            json!(picker.pick().await)
        },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "failed" }));
}

#[tokio::test]
async fn directory_chosen_is_failed() {
    let case = "directory_chosen_is_failed";
    let dir = fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", dir.as_os_str())],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "failed" }));
}

#[tokio::test]
async fn fifo_chosen_is_failed_quickly() {
    let case = "fifo_chosen_is_failed_quickly";
    let dir = fresh_dir(case);
    let fifo = dir.join("pipe.pdf");
    ensure_fixture();
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", fifo.as_os_str())],
        async {
            let pick = tokio::time::timeout(Duration::from_secs(5), zenity_picker().pick())
                .await
                .expect("a FIFO must not block the pick");
            json!(pick)
        },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "failed" }));
}

#[tokio::test]
async fn dialog_that_hangs_is_timed_out_and_killed() {
    let case = "dialog_that_hangs_is_timed_out_and_killed";
    let dir = fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PLAN", OsStr::new("hang"))],
        async {
            let started = Instant::now();
            let picker = Picker::with_tools(
                script("zenity.sh"),
                "pdftotext",
                Duration::from_millis(300),
                LONG,
            );
            let pick = picker.pick().await;
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(
                reaped_now(&case_dir(case).join("dialog.pid")),
                "the hung dialog was not reaped when pick() returned"
            );
            json!(pick)
        },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "picker_timeout" }));
    assert!(dir.join("dialog.pid").exists());
}

#[tokio::test]
async fn pdftotext_that_hangs_fails_quickly_and_is_killed() {
    let case = "pdftotext_that_hangs_fails_quickly_and_is_killed";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async {
            let started = Instant::now();
            let picker = Picker::with_tools(
                script("zenity.sh"),
                script("pdftotext-hang.sh"),
                LONG,
                Duration::from_millis(300),
            );
            let pick = picker.pick().await;
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(
                process_reaped(&case_dir(case).join("pdftotext.pid")).await,
                "the hung pdftotext was not reaped after its timeout"
            );
            json!(pick)
        },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "failed" }));
}

#[tokio::test]
async fn dropped_pick_during_pdftotext_reaps_it_and_frees_the_picker() {
    let case = "dropped_pick_during_pdftotext_reaps_it_and_frees_the_picker";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async {
            let picker =
                Picker::with_tools(script("zenity.sh"), script("pdftotext-hang.sh"), LONG, LONG);
            // The dialog answers at once; pdftotext hangs until the pick is dropped.
            let dropped = tokio::time::timeout(Duration::from_millis(1500), picker.pick()).await;
            assert!(
                dropped.is_err(),
                "the hung pdftotext should outlive the drop"
            );
            assert!(
                process_reaped(&case_dir(case).join("pdftotext.pid")).await,
                "pdftotext was not reaped when the pick was dropped"
            );
            // No call between the check and this one: the picker must already be idle,
            // so the next pick runs a dialog instead of returning Busy at once.
            let next = tokio::time::timeout(Duration::from_millis(500), picker.pick()).await;
            json!(next.ok())
        },
    )
    .await;
    assert_eq!(
        run.value,
        Value::Null,
        "the picker stayed busy after a dropped pick"
    );
}

#[tokio::test]
async fn dropped_pick_kills_dialog_and_frees_the_picker() {
    let case = "dropped_pick_kills_dialog_and_frees_the_picker";
    fresh_dir(case);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PLAN", OsStr::new("hang,cancel"))],
        async {
            let picker = zenity_picker();
            // The first dialog hangs, so the timeout drops the pick future.
            let dropped = tokio::time::timeout(Duration::from_millis(300), picker.pick()).await;
            assert!(
                dropped.is_err(),
                "the hung dialog should outlive the timeout"
            );
            assert!(
                process_reaped(&case_dir(case).join("dialog.pid")).await,
                "the dialog was not reaped after the dropped pick"
            );
            // No call between the check and this one: the picker must already be idle.
            // The second call must run a dialog (cancel), not return Busy.
            json!(picker.pick().await)
        },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "cancelled" }));
}

#[tokio::test]
async fn no_desktop_runs_no_dialog() {
    let case = "no_desktop_runs_no_dialog";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Absent,
        &[("FAKE_PICK", pdf.as_os_str())],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, json!({ "status": "no_desktop" }));
    assert!(
        !dir.join("calls").exists(),
        "no dialog may start without a desktop"
    );
}

#[tokio::test]
async fn leak_markers_stay_out_of_child_output() {
    let case = "leak_markers_stay_out_of_child_output";
    let dir = fresh_dir(case);
    let pdf = dir.join("MARCADOR-CAMINHO-V104").join("cnis.pdf");
    std::fs::create_dir_all(pdf.parent().unwrap()).unwrap();
    write_pdf(
        &pdf,
        &[&[
            "CNIS",
            "Extrato Previdenciario",
            "Nome FULANO DE TESTE MARCADOR-FICTICIO-V104",
            "CPF 000.000.000-00",
            "01/2020 1.000,00",
        ]],
    );
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async {
            let pick = zenity_picker().pick().await;
            println!("{}", pick.message());
            let debug = format!("{pick:?}");
            for marker in LEAK_MARKERS {
                assert!(!debug.contains(marker), "{marker} in Debug output");
            }
            json!(pick)
        },
    )
    .await;
    assert_eq!(run.value["status"], "recognized");
    for marker in LEAK_MARKERS {
        assert!(
            !run.output.contains(marker),
            "{marker} leaked into child output"
        );
    }
}

#[tokio::test]
async fn dialog_gets_only_file_selection_with_pdf_filter() {
    let case = "dialog_gets_only_file_selection_with_pdf_filter";
    let dir = fresh_dir(case);
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    let run = scenario(
        case,
        Desktop::Broadway,
        &[("FAKE_PICK", pdf.as_os_str())],
        async { json!(zenity_picker().pick().await) },
    )
    .await;
    assert_eq!(run.value, recognized_2p());
    let argv: Vec<String> = std::fs::read_to_string(dir.join("argv"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        argv,
        [
            "--file-selection".to_string(),
            "--timeout=10".to_string(),
            format!("--title={NOTICE}"),
            "--file-filter=PDF | *.pdf *.PDF".to_string(),
        ]
    );
}

// Public contract and in-process checks: no dialog, no child process.

#[test]
fn json_contract_and_messages_are_stable() {
    let all = [
        Pick::Recognized {
            pages: 2,
            distinct_month_tokens: 3,
        },
        Pick::Unrecognized,
        Pick::ToolMissing,
        Pick::Failed,
        Pick::Cancelled,
        Pick::Busy,
        Pick::NoDesktop,
        Pick::PickerMissing,
        Pick::PickerTimeout,
        Pick::PickerFailed,
    ];
    let statuses = [
        "recognized",
        "unrecognized",
        "tool_missing",
        "failed",
        "cancelled",
        "busy",
        "no_desktop",
        "picker_missing",
        "picker_timeout",
        "picker_failed",
    ];
    assert_eq!(
        all.len(),
        statuses.len(),
        "every variant needs a status string"
    );
    for (pick, status) in all.iter().zip(statuses) {
        assert_eq!(serde_json::to_value(pick).unwrap()["status"], status);
        let message = pick.message();
        assert!(!message.is_empty() && !message.contains('\n'), "{pick:?}");
    }
    assert_eq!(
        serde_json::to_value(Pick::Cancelled).unwrap(),
        json!({ "status": "cancelled" })
    );
    assert_eq!(
        serde_json::to_value(Pick::Recognized {
            pages: 2,
            distinct_month_tokens: 3
        })
        .unwrap(),
        recognized_2p()
    );
    assert_eq!(
        Pick::from(Summary::Recognized {
            pages: 2,
            distinct_month_tokens: 3
        }),
        Pick::Recognized {
            pages: 2,
            distinct_month_tokens: 3
        }
    );
    assert_eq!(Pick::from(Summary::Unrecognized), Pick::Unrecognized);
    assert_eq!(Pick::from(Summary::ToolMissing), Pick::ToolMissing);
    assert_eq!(Pick::from(Summary::Failed), Pick::Failed);
}

#[tokio::test]
async fn preloaded_summary_is_unchanged() {
    ensure_fixture();
    let dir = fresh_dir("preloaded_summary_is_unchanged");
    let pdf = dir.join("cnis.pdf");
    write_pdf(&pdf, CNIS_2P);
    assert_eq!(
        cnis_pdf::summarize(&pdf).await,
        Summary::Recognized {
            pages: 2,
            distinct_month_tokens: 3
        }
    );
}

/// Real Zenity and pdftotext. Needs a graphical session and an external driver that picks the
/// file in the first dialog and cancels the second. Writes only status JSON to GOVBR_E2E_DIR.
#[tokio::test]
#[ignore = "real Zenity: needs a desktop, an AT-SPI driver and GOVBR_E2E_DIR"]
async fn real_zenity_select_then_cancel() {
    let dir = PathBuf::from(
        std::env::var_os("GOVBR_E2E_DIR").expect("GOVBR_E2E_DIR must name an output folder"),
    );
    std::fs::create_dir_all(&dir).unwrap();
    write_pdf(
        &dir.join("sintetico-cnis-2p.pdf"),
        &[
            &["CNIS", "Extrato Previdenciario", "01/2020 1.000,00"],
            &["02/2020 1.000,00", "03/2020 1.000,00"],
        ],
    );
    let picker = Picker::new();
    let first = picker.pick().await;
    std::fs::write(
        dir.join("result-1.json"),
        serde_json::to_string(&first).unwrap(),
    )
    .unwrap();
    assert_eq!(
        first,
        Pick::Recognized {
            pages: 2,
            distinct_month_tokens: 3
        }
    );
    let second = picker.pick().await;
    std::fs::write(
        dir.join("result-2.json"),
        serde_json::to_string(&second).unwrap(),
    )
    .unwrap();
    assert_eq!(second, Pick::Cancelled);
}
