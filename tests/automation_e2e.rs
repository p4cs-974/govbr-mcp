use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PROTOCOL: &str = "2025-06-18";
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
const STATE_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

const CANARIES: &[&str] = &[
    "CANARY_SECRET_CPF_98765432100",
    "CANARY_SIGNIN_PASS_777",
    "CANARY_PORTAL_BODY_444",
    "CANARY_EVIL_ORIGIN_888",
    "CANARY_QUERY_123",
    "CANARY_CONSOLE_555",
    "CANARY_TITLE_666",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PortalMode {
    ShortcutHome,
    SearchHome,
    UnverifiedChoice,
    DuplicateBaixar,
    ExpiryChoices,
    EvilLink,
    DelayedRender,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DelayedPhase {
    PortalSignIn,
    Loading,
    Choices,
}

struct PortalState {
    mode: PortalMode,
    authenticated: bool,
    expired: bool,
    delayed_phase: DelayedPhase,
    evil_port: Option<u16>,
    test_pid: u32,
    home_hits: usize,
    signin_hits: usize,
    baixar_clicks: usize,
    choices_rendered: usize,
    download_requests: usize,
    noop_choice_clicks: usize,
    loading_hits: usize,
}

impl PortalState {
    fn new(mode: PortalMode, authenticated: bool, test_pid: u32) -> Self {
        Self {
            mode,
            authenticated,
            expired: false,
            delayed_phase: DelayedPhase::PortalSignIn,
            evil_port: None,
            test_pid,
            home_hits: 0,
            signin_hits: 0,
            baixar_clicks: 0,
            choices_rendered: 0,
            download_requests: 0,
            noop_choice_clicks: 0,
            loading_hits: 0,
        }
    }
}

struct PortalServer {
    port: u16,
    state: Arc<Mutex<PortalState>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl PortalServer {
    fn start(mode: PortalMode, authenticated: bool) -> Self {
        let v4 = TcpListener::bind(("127.0.0.1", 0)).expect("bind 127.0.0.1:0");
        let port = v4.local_addr().unwrap().port();
        v4.set_nonblocking(true).unwrap();

        let state = Arc::new(Mutex::new(PortalState::new(
            mode,
            authenticated,
            std::process::id(),
        )));
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();

        threads.push(spawn_accept_loop(
            v4,
            port,
            Arc::clone(&state),
            Arc::clone(&stop),
        ));

        if let Ok(v6) = TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
            v6.set_nonblocking(true).unwrap();
            threads.push(spawn_accept_loop(
                v6,
                port,
                Arc::clone(&state),
                Arc::clone(&stop),
            ));
        }

        Self {
            port,
            state,
            stop,
            threads,
        }
    }

    fn wait_until<F>(&self, desc: &str, pred: F)
    where
        F: Fn(&PortalState) -> bool,
    {
        let deadline = Instant::now() + STATE_WAIT_TIMEOUT;
        while Instant::now() < deadline {
            {
                let guard = self.state.lock().unwrap();
                if pred(&guard) {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out waiting for portal state: {desc}");
    }
}

impl Drop for PortalServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

struct EvilServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EvilServer {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind evil 127.0.0.1:0");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 2048];
                        let _ = stream.read(&mut buf);
                        let body = "<html><head><title>Evil CANARY_EVIL_ORIGIN_888</title></head><body>CANARY_EVIL_ORIGIN_888</body></html>";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for EvilServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_accept_loop(
    listener: TcpListener,
    port: u16,
    state: Arc<Mutex<PortalState>>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let st = Arc::clone(&state);
                    std::thread::spawn(move || handle_connection(stream, port, st));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    })
}

fn handle_connection(mut stream: TcpStream, port: u16, state: Arc<Mutex<PortalState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
                if raw.len() > 64 * 1024 {
                    return;
                }
            }
            Err(_) => return,
        }
    };

    let head = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let _method = parts.next().unwrap_or("GET");
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };

    let mut host = String::new();
    for line in lines {
        if let Some((name, val)) = line.split_once(':')
            && name.eq_ignore_ascii_case("host")
        {
            host = val.trim().to_ascii_lowercase();
        }
    }

    if path == "/favicon.ico" {
        write_response(&mut stream, "204 No Content", "text/plain", &[], &[]);
        return;
    }

    let is_signin_host = host.starts_with("localhost");
    if is_signin_host {
        handle_signin_host(&mut stream, port, path, &state);
    } else {
        handle_portal_host(&mut stream, port, path, query, &state);
    }
}

fn handle_signin_host(
    stream: &mut TcpStream,
    port: u16,
    path: &str,
    state: &Arc<Mutex<PortalState>>,
) {
    match path {
        "/signin" => {
            {
                let mut st = state.lock().unwrap();
                st.signin_hits += 1;
            }
            let body = format!(
                r#"<!doctype html>
<html lang="pt-BR">
<head>
  <meta charset="utf-8">
  <title>Gov.br SignIn CANARY_TITLE_666</title>
</head>
<body>
  <h1>Acesso Gov.br</h1>
  <p>CANARY_SIGNIN_PASS_777 CANARY_SECRET_CPF_98765432100</p>
  <script>
    console.log("CANARY_CONSOLE_555");
    setInterval(async () => {{
      try {{
        const r = await fetch('/auth-check');
        const j = await r.json();
        if (j.authenticated) {{
          window.location.href = 'http://127.0.0.1:{port}/home?canary=CANARY_QUERY_123';
        }}
      }} catch {{}}
    }}, 100);
  </script>
</body>
</html>"#
            );
            write_html(stream, &body);
        }
        "/auth-check" => {
            let auth = state.lock().unwrap().authenticated;
            let body = format!(r#"{{"authenticated":{auth}}}"#);
            write_response(
                stream,
                "200 OK",
                "application/json; charset=utf-8",
                &[("Cache-Control", "no-store")],
                body.as_bytes(),
            );
        }
        _ => write_response(stream, "404 Not Found", "text/plain", &[], b"not found"),
    }
}

fn handle_portal_host(
    stream: &mut TcpStream,
    port: u16,
    path: &str,
    query: &str,
    state: &Arc<Mutex<PortalState>>,
) {
    let (mode, authenticated, expired, delayed_phase, evil_port, test_pid) = {
        let st = state.lock().unwrap();
        (
            st.mode,
            st.authenticated,
            st.expired,
            st.delayed_phase,
            st.evil_port,
            st.test_pid,
        )
    };

    match path {
        "/" => match mode {
            PortalMode::ShortcutHome => {
                if !authenticated {
                    let loc = format!("http://localhost:{port}/signin?canary=CANARY_QUERY_123");
                    write_response(
                        stream,
                        "302 Found",
                        "text/plain",
                        &[("Location", &loc), ("Cache-Control", "no-store")],
                        b"redirect",
                    );
                } else {
                    render_shortcut_home(stream);
                }
            }
            PortalMode::SearchHome => {
                let body = portal_html(
                    "Meu INSS Home",
                    r#"<h1>Meu INSS</h1>
<form onsubmit="event.preventDefault(); if (document.getElementById('q').value.trim() === 'CNIS') { window.location.href = '/cnis?from=search&canary=CANARY_QUERY_123'; }">
  <input id="q" type="search" placeholder="Do que você precisa?">
</form>"#,
                );
                write_html(stream, &body);
            }
            PortalMode::UnverifiedChoice => {
                render_choices_page(stream, mode, test_pid, false);
            }
            PortalMode::DuplicateBaixar => {
                let body = portal_html(
                    "CNIS Duplicado",
                    r#"<h1>Extrato CNIS</h1>
<button type="button" onclick="fetch('/baixar-hit',{method:'POST'})">Baixar Documento</button>
<button type="button" onclick="fetch('/baixar-hit',{method:'POST'})">Baixar Documento</button>"#,
                );
                write_html(stream, &body);
            }
            PortalMode::ExpiryChoices => {
                render_choices_page(stream, mode, test_pid, false);
            }
            PortalMode::EvilLink => {
                let other = evil_port.expect("evil_port set");
                let body = portal_html(
                    "Meu INSS Evil Link",
                    &format!(
                        r#"<h1>Meu INSS</h1>
<a href="http://127.0.0.1:{other}/CANARY_EVIL_ORIGIN_888">Extrato de Contribuições (CNIS)</a>"#
                    ),
                );
                write_html(stream, &body);
            }
            PortalMode::DelayedRender => {
                let body = portal_html(
                    "Portal SignIn",
                    r#"<h1>Meu INSS</h1>
<button type="button">Entrar com gov.br</button>
<script>
  setInterval(async () => {
    try {
      const r = await fetch('/render-phase');
      const j = await r.json();
      if (j.phase === 'loading') {
        window.location.href = '/loading?canary=CANARY_QUERY_123';
      }
    } catch {}
  }, 80);
</script>"#,
                );
                write_html(stream, &body);
            }
        },
        "/home" => {
            state.lock().unwrap().home_hits += 1;
            render_shortcut_home(stream);
        }
        "/cnis" => {
            let body = portal_html(
                "CNIS",
                r#"<h1>Extrato de Contribuições</h1>
<button type="button" onclick="window.location.href='/choices?from=baixar&canary=CANARY_QUERY_123'">Baixar Documento</button>"#,
            );
            write_html(stream, &body);
        }
        "/choices" => {
            {
                let mut st = state.lock().unwrap();
                st.choices_rendered += 1;
                if query.contains("from=baixar") {
                    st.baixar_clicks += 1;
                }
            }
            render_choices_page(stream, mode, test_pid, false);
        }
        "/baixar-hit" => {
            state.lock().unwrap().baixar_clicks += 1;
            write_response(stream, "204 No Content", "text/plain", &[], &[]);
        }
        "/noop-choice" => {
            state.lock().unwrap().noop_choice_clicks += 1;
            write_response(stream, "204 No Content", "text/plain", &[], &[]);
        }
        "/download-http.pdf" => {
            state.lock().unwrap().download_requests += 1;
            let pdf = minimal_pdf_bytes();
            let filename = format!("govbr-v107-e2e-{test_pid}-http.pdf");
            let disp = format!("attachment; filename=\"{filename}\"");
            write_response(
                stream,
                "200 OK",
                "application/pdf",
                &[
                    ("Content-Disposition", &disp),
                    ("Cache-Control", "no-store"),
                ],
                &pdf,
            );
        }
        "/expire-check" => {
            let body = format!(r#"{{"expired":{expired}}}"#);
            write_response(
                stream,
                "200 OK",
                "application/json; charset=utf-8",
                &[("Cache-Control", "no-store")],
                body.as_bytes(),
            );
        }
        "/render-phase" => {
            let phase_str = match delayed_phase {
                DelayedPhase::PortalSignIn => "portal_signin",
                DelayedPhase::Loading => "loading",
                DelayedPhase::Choices => "choices",
            };
            let body = format!(r#"{{"phase":"{phase_str}"}}"#);
            write_response(
                stream,
                "200 OK",
                "application/json; charset=utf-8",
                &[("Cache-Control", "no-store")],
                body.as_bytes(),
            );
        }
        "/loading" => {
            state.lock().unwrap().loading_hits += 1;
            let body = portal_html(
                "Carregando",
                r#"<div id="root">loading</div>
<script>
  setInterval(async () => {
    try {
      const r = await fetch('/render-phase');
      const j = await r.json();
      if (j.phase === 'choices') {
        window.location.href = '/choices?canary=CANARY_QUERY_123';
      }
    } catch {}
  }, 80);
</script>"#,
            );
            write_html(stream, &body);
        }
        _ => write_response(stream, "404 Not Found", "text/plain", &[], b"not found"),
    }
}

fn render_shortcut_home(stream: &mut TcpStream) {
    let body = portal_html(
        "Meu INSS Home",
        r#"<h1>Meu INSS</h1>
<button type="button" onclick="window.location.href='/cnis?canary=CANARY_QUERY_123'">Extrato de Contribuições (CNIS)</button>"#,
    );
    write_html(stream, &body);
}

fn render_choices_page(stream: &mut TcpStream, mode: PortalMode, test_pid: u32, _unused: bool) {
    let content = match mode {
        PortalMode::SearchHome => {
            let blob_name = format!("govbr-v107-e2e-{test_pid}-blob.pdf");
            format!(
                r#"<h1>Opções do CNIS</h1>
<button type="button">Contribuições por Ano Civil (a partir de 11/2019)</button>
<button type="button">Vínculos, contribuições e remunerações</button>
<button type="button" onclick="triggerBlob()">Vínculos e contribuições</button>
<script>
  function triggerBlob() {{
    const blob = new Blob(["%PDF-1.4\n%synthetic-blob\n"], {{ type: "application/pdf" }});
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "{blob_name}";
    document.body.appendChild(a);
    a.click();
    a.remove();
  }}
</script>"#
            )
        }
        PortalMode::UnverifiedChoice => r#"<h1>Opções do CNIS</h1>
<button type="button">Vínculos e contribuições</button>
<button type="button">Vínculos, contribuições e remunerações</button>
<button type="button" onclick="fetch('/noop-choice?canary=CANARY_QUERY_123', {method:'POST'})">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
            .to_string(),
        PortalMode::ExpiryChoices => r#"<h1>Opções do CNIS</h1>
<button type="button">Vínculos e contribuições</button>
<button type="button">Vínculos, contribuições e remunerações</button>
<button type="button">Contribuições por Ano Civil (a partir de 11/2019)</button>
<script>
  setInterval(async () => {
    try {
      const r = await fetch('/expire-check');
      const j = await r.json();
      if (j.expired) {
        window.location.href = 'http://localhost:' + window.location.port + '/signin?canary=CANARY_QUERY_123';
      }
    } catch {}
  }, 80);
</script>"#
            .to_string(),
        _ => r#"<h1>Opções do CNIS</h1>
<button type="button">Vínculos e contribuições</button>
<a href="/download-http.pdf?canary=CANARY_QUERY_123">Vínculos, contribuições e remunerações</a>
<button type="button">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
            .to_string(),
    };
    let body = portal_html("Opções do Extrato", &content);
    write_html(stream, &body);
}

fn portal_html(title: &str, inner: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="pt-BR">
<head>
  <meta charset="utf-8">
  <title>{title} CANARY_TITLE_666</title>
</head>
<body>
  <p>CANARY_PORTAL_BODY_444 CANARY_SECRET_CPF_98765432100</p>
  {inner}
  <script>console.log("CANARY_CONSOLE_555");</script>
</body>
</html>"#
    )
}

fn minimal_pdf_bytes() -> Vec<u8> {
    let body = "BT /F1 12 Tf 50 750 Td (CNIS) Tj ET\n";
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
    pdf.into_bytes()
}

fn write_html(stream: &mut TcpStream, body: &str) {
    write_response(
        stream,
        "200 OK",
        "text/html; charset=utf-8",
        &[("Cache-Control", "no-store")],
        body.as_bytes(),
    );
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        header.push_str(&format!("{k}: {v}\r\n"));
    }
    header.push_str("\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

struct Wire {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    next_id: u64,
    transcript: Vec<Value>,
}

/// A fake `zenity` on the server's PATH. It never shows a dialog: it records each call and exits with
/// `exit_code` (0 is Sim, 1 is Não). Tests that reach the salary confirmation use it, never the real one.
struct FakeZenity {
    dir: PathBuf,
    calls: PathBuf,
}

impl FakeZenity {
    fn new(tag: &str, exit_code: u8) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("automation-e2e-zenity")
            .join(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let calls = dir.join("calls.log");
        let script = dir.join("zenity");
        let body = format!(
            "#!/bin/sh\necho called >> '{}'\nexit {exit_code}\n",
            calls.display()
        );
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir, calls }
    }

    fn call_count(&self) -> usize {
        std::fs::read_to_string(&self.calls)
            .map(|raw| raw.lines().count())
            .unwrap_or(0)
    }
}

impl Wire {
    fn spawn(portal_port: u16, zenity: Option<&FakeZenity>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_govbr-mcp"));
        command
            .arg("--automate-cnis")
            .env("GOVBR_MCP_E2E_PORTAL_PORT", portal_port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(zenity) = zenity {
            // Dummy display so the server reaches the fake zenity, and no real desktop variables.
            let mut paths = vec![zenity.dir.clone()];
            paths.extend(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            ));
            command
                .env("PATH", std::env::join_paths(paths).unwrap())
                .env("BROADWAY_DISPLAY", ":99")
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY");
        }
        let mut child = command.spawn().expect("spawn govbr-mcp");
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
            transcript: Vec::new(),
        }
    }

    fn server_pid(&self) -> u32 {
        self.child.id()
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn send_request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    fn try_wait_response(&mut self, id: u64, timeout: Duration) -> Option<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let Ok(line) = self.lines.recv_timeout(left) else {
                return None;
            };
            let msg: Value = serde_json::from_str(&line).expect("stdout line is JSON");
            self.transcript.push(msg.clone());
            if msg["id"] == json!(id) {
                return Some(msg);
            }
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_request(method, params);
        self.try_wait_response(id, REPLY_TIMEOUT)
            .unwrap_or_else(|| panic!("no response to {method} (id={id}) within {REPLY_TIMEOUT:?}"))
    }

    fn initialize(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "automation-e2e-test", "version": "0" }
            }),
        );
        self.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        init
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let reply = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            reply.get("error").is_none() && reply["result"]["isError"] != json!(true),
            "{name} {arguments} failed: {reply}"
        );
        reply["result"]["structuredContent"].clone()
    }

    fn finish(&mut self) -> (Option<i32>, Vec<u8>, Vec<Value>) {
        drop(self.stdin.take());
        let drain_deadline = Instant::now() + Duration::from_secs(5);
        while let Some(left) = drain_deadline.checked_duration_since(Instant::now()) {
            if left.is_zero() {
                break;
            }
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    if let Ok(msg) = serde_json::from_str::<Value>(&line) {
                        self.transcript.push(msg);
                    }
                }
                Err(_) => break,
            }
        }
        let code = self.child.wait().unwrap().code();
        let stderr = self.stderr.take().unwrap().join().unwrap();
        let transcript = std::mem::take(&mut self.transcript);
        (code, stderr, transcript)
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let until = Instant::now() + Duration::from_secs(4);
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

struct E2eHarness {
    server: PortalServer,
    wire: Option<Wire>,
    group: String,
    download_prefix: String,
}

impl E2eHarness {
    fn new(mode: PortalMode, authenticated: bool, evil_port: Option<u16>) -> Self {
        Self::build(mode, authenticated, evil_port, None)
    }

    fn with_consent(mode: PortalMode, authenticated: bool, zenity: &FakeZenity) -> Self {
        Self::build(mode, authenticated, None, Some(zenity))
    }

    fn build(
        mode: PortalMode,
        authenticated: bool,
        evil_port: Option<u16>,
        zenity: Option<&FakeZenity>,
    ) -> Self {
        let server = PortalServer::start(mode, authenticated);
        if let Some(ep) = evil_port {
            server.state.lock().unwrap().evil_port = Some(ep);
        }
        let mut wire = Wire::spawn(server.port, zenity);
        wire.initialize();
        let group = format!("govbr-mcp-cnis-{}", wire.server_pid());
        let download_prefix = format!("govbr-v107-e2e-{}-", std::process::id());
        Self {
            server,
            wire: Some(wire),
            group,
            download_prefix,
        }
    }

    fn wire(&mut self) -> &mut Wire {
        self.wire.as_mut().expect("wire active")
    }

    fn call_automation(&mut self, args: Value) -> Value {
        self.wire().tool("cnis_automation", args)
    }

    fn assert_tabs_count(&self, expected: usize) {
        let tabs = browse_tabs_in_group(&self.group);
        assert_eq!(
            tabs.len(),
            expected,
            "expected {expected} tabs in group {}, found: {tabs:?}",
            self.group
        );
    }

    fn finish_and_assert_clean(&mut self, extra_forbidden: &[String]) {
        let mut wire = self.wire.take().expect("wire not finished yet");
        let (code, stderr, transcript) = wire.finish();
        assert_eq!(code, Some(0), "govbr-mcp exited with non-zero code");

        let stderr_str = String::from_utf8_lossy(&stderr);
        for canary in CANARIES {
            assert!(
                !stderr_str.contains(canary),
                "canary {canary} leaked in stderr: {stderr_str}"
            );
            for msg in &transcript {
                let s = msg.to_string();
                assert!(
                    !s.contains(canary),
                    "canary {canary} leaked in MCP response: {s}"
                );
            }
        }
        for forbidden in extra_forbidden {
            assert!(
                !stderr_str.contains(forbidden),
                "forbidden string {forbidden} leaked in stderr: {stderr_str}"
            );
            for msg in &transcript {
                let s = msg.to_string();
                assert!(
                    !s.contains(forbidden),
                    "forbidden string {forbidden} leaked in MCP response: {s}"
                );
            }
        }

        self.assert_tabs_count(0);
        cleanup_test_downloads(&self.download_prefix);
    }
}

impl Drop for E2eHarness {
    fn drop(&mut self) {
        // Ensure child exits before verifying/closing any leftover group tabs on panic.
        drop(self.wire.take());
        let leftover = browse_tabs_in_group(&self.group);
        if !leftover.is_empty() {
            let _ = Command::new("browse")
                .args(["tabs", "--action", "close", "--group", &self.group])
                .output();
        }
        cleanup_test_downloads(&self.download_prefix);
    }
}

fn browse_tabs_in_group(group: &str) -> Vec<Value> {
    let out = Command::new("browse")
        .args(["tabs", "--action", "list", "--group", group])
        .output()
        .expect("run browse tabs --action list");
    assert!(
        out.status.success(),
        "browse tabs list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid browse tabs JSON");
    parsed["tabs"].as_array().cloned().unwrap_or_default()
}

fn downloads_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Downloads"))
}

fn cleanup_test_downloads(prefix: &str) {
    let Some(dir) = downloads_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_shortcut_login_handoff_salary_gate_http_download_and_stop() {
    let zenity = FakeZenity::new("approve", 0);
    let mut h = E2eHarness::with_consent(PortalMode::ShortcutHome, false, &zenity);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    assert_eq!(start["screen"], "sign_in");
    assert_eq!(start["acted"], true);
    h.assert_tabs_count(1);

    // Flip authentication in server state only; never touch the sign-in DOM.
    h.server.state.lock().unwrap().authenticated = true;
    h.server
        .wait_until("sign-in page redirects to /home", |st| st.home_hits > 0);

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "choice_required");
    assert_eq!(resume["screen"], "choices");
    assert_eq!(resume["acted"], true);

    let salary_gate = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": false
    }));
    assert_eq!(salary_gate["status"], "salary_confirmation_required");
    assert_eq!(salary_gate["acted"], false);
    assert_eq!(salary_gate["download"], "none");
    assert_eq!(h.server.state.lock().unwrap().download_requests, 0);

    // Sim in the local confirmation (fake zenity exit 0): one click, after exactly one ask.
    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": true
    }));
    assert_eq!(dl["status"], "download_observed");
    assert_eq!(dl["download"], "observed");
    assert_eq!(dl["acted"], true);
    assert_eq!(h.server.state.lock().unwrap().download_requests, 1);
    assert_eq!(zenity.call_count(), 1);

    let dl_repeat = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": true
    }));
    assert_eq!(dl_repeat["status"], "download_already_requested");
    assert_eq!(dl_repeat["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().download_requests, 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_salary_consent_decline_clicks_nothing() {
    // Não in the local confirmation (fake zenity exit 1): the salary option is never clicked.
    let zenity = FakeZenity::new("decline", 1);
    let mut h = E2eHarness::with_consent(PortalMode::ShortcutHome, false, &zenity);

    assert_eq!(
        h.call_automation(json!({ "action": "start" }))["status"],
        "sign_in_required"
    );
    h.server.state.lock().unwrap().authenticated = true;
    h.server
        .wait_until("sign-in page redirects to /home", |st| st.home_hits > 0);
    assert_eq!(
        h.call_automation(json!({ "action": "resume" }))["status"],
        "choice_required"
    );

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": true
    }));
    assert_eq!(dl["status"], "salary_consent_declined");
    assert_eq!(dl["download"], "none");
    assert_eq!(dl["acted"], false);
    assert_eq!(zenity.call_count(), 1);
    assert_eq!(h.server.state.lock().unwrap().download_requests, 0);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_search_reordered_choices_blob_download_and_idempotency() {
    let mut h = E2eHarness::new(PortalMode::SearchHome, true, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");
    assert_eq!(start["screen"], "choices");
    assert_eq!(start["acted"], true);
    assert_eq!(h.server.state.lock().unwrap().baixar_clicks, 1);

    let start_repeat = h.call_automation(json!({ "action": "start" }));
    h.assert_tabs_count(1);
    assert_eq!(start_repeat["status"], "choice_required");
    assert_eq!(start_repeat["acted"], false);

    let resume_repeat = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume_repeat["status"], "choice_required");
    assert_eq!(resume_repeat["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().baixar_clicks, 1);

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes"
    }));
    assert_eq!(dl["status"], "download_observed");
    assert_eq!(dl["download"], "observed");
    assert_eq!(dl["acted"], true);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_unverified_download_distinguished_from_observed() {
    let mut h = E2eHarness::new(PortalMode::UnverifiedChoice, true, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");
    assert_eq!(start["screen"], "choices");

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "contribuicoes_ano_civil"
    }));
    assert_eq!(dl["status"], "download_requested_unverified");
    assert_eq!(dl["download"], "requested_unverified");
    assert_eq!(dl["acted"], true);
    assert_eq!(h.server.state.lock().unwrap().noop_choice_clicks, 1);

    let dl_repeat = h.call_automation(json!({
        "action": "download",
        "choice": "contribuicoes_ano_civil"
    }));
    assert_eq!(dl_repeat["status"], "download_already_requested");
    assert_eq!(dl_repeat["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().noop_choice_clicks, 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_duplicate_baixar_stops_with_ambiguous_control() {
    let mut h = E2eHarness::new(PortalMode::DuplicateBaixar, true, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "ambiguous_control");
    assert_eq!(start["screen"], "cnis");
    assert_eq!(h.server.state.lock().unwrap().baixar_clicks, 0);

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "ambiguous_control");
    assert_eq!(resume["screen"], "cnis");
    assert_eq!(resume["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().baixar_clicks, 0);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_session_expiry_mid_journey() {
    let mut h = E2eHarness::new(PortalMode::ExpiryChoices, true, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");
    assert_eq!(start["screen"], "choices");

    {
        let mut st = h.server.state.lock().unwrap();
        st.authenticated = false;
        st.expired = true;
    }
    h.server
        .wait_until("choices page redirects to /signin on expiry", |st| {
            st.signin_hits > 0
        });

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "session_expired");
    assert_eq!(resume["acted"], false);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_wrong_origin_redirect_blocked_as_untrusted_origin() {
    let evil = EvilServer::start();
    let evil_port = evil.port;
    let mut h = E2eHarness::new(PortalMode::EvilLink, true, Some(evil_port));

    let started = Instant::now();
    let start = h.call_automation(json!({ "action": "start" }));
    let elapsed = started.elapsed();
    eprintln!("[e2e_wrong_origin] start returned in {elapsed:?}: {start}");

    assert_eq!(start["status"], "untrusted_origin");
    assert_eq!(start["screen"], "untrusted");

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[evil_port.to_string()]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_client_cancel_mid_call_then_resume_succeeds() {
    let mut h = E2eHarness::new(PortalMode::DelayedRender, false, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    assert_eq!(start["screen"], "portal_sign_in");
    assert_eq!(start["acted"], true);

    h.server.state.lock().unwrap().delayed_phase = DelayedPhase::Loading;
    h.server
        .wait_until("page navigated to /loading", |st| st.loading_hits > 0);

    let cancelled_id = h.wire().send_request(
        "tools/call",
        json!({
            "name": "cnis_automation",
            "arguments": { "action": "resume" }
        }),
    );
    std::thread::sleep(Duration::from_millis(500));
    h.wire().send(json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {
            "requestId": cancelled_id,
            "reason": "client cancelled mid-observe"
        }
    }));

    assert!(
        h.wire()
            .try_wait_response(cancelled_id, Duration::from_millis(1200))
            .is_none(),
        "cancelled request {cancelled_id} should not emit a response"
    );

    h.server.state.lock().unwrap().delayed_phase = DelayedPhase::Choices;
    h.server
        .wait_until("page rendered /choices", |st| st.choices_rendered > 0);

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "choice_required");
    assert_eq!(resume["screen"], "choices");
    assert!(
        !h.wire()
            .transcript
            .iter()
            .any(|msg| msg["id"] == json!(cancelled_id)),
        "cancelled request {cancelled_id} received a late response"
    );

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}
