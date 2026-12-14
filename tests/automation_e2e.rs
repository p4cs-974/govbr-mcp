use std::fs::{self, DirBuilder, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PROTOCOL: &str = "2025-06-18";
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
const STATE_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const E2E_PORTAL_PORT_ENV: &str = "GOVBR_MCP_E2E_PORTAL_PORT";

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
    LiveCnisRender,
    SearchHome,
    UnverifiedChoice,
    DuplicateBaixar,
    ExpiryChoices,
    EvilLink,
    DelayedRender,
    LandingShortcutAndEntrar,
    DuplicateChoiceLabel,
    PartialChoices,
    InlinePdfChoice,
    UntrustedChoiceHref,
    UntrustedBaseHref,
    UntrustedFormAction,
    JavascriptControl,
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
    choice_clicks: usize,
    inline_pdf_hits: usize,
    /// Makes the attachment choice answer only after a delay (cancel-during-download scenario).
    slow_attachment: bool,
    /// Sign-in page hands the tab to the evil origin once authenticated.
    signin_redirect_evil: bool,
    signin_evil_attempts: usize,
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
            choice_clicks: 0,
            inline_pdf_hits: 0,
            slow_attachment: false,
            signin_redirect_evil: false,
            signin_evil_attempts: 0,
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

/// Stands in for the attacker origin. A hit is an HTTP request that actually reached it (bytes read
/// on an accepted socket): that is the page-level leak the Browse allowlist must prevent. Bare TCP
/// connections with no request (browser preconnect) are counted separately as `connections`.
struct EvilServer {
    port: u16,
    connections: Arc<AtomicUsize>,
    hits: Arc<AtomicUsize>,
    request_lines: Arc<Mutex<Vec<String>>>,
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
        let connections = Arc::new(AtomicUsize::new(0));
        let connection_counter = Arc::clone(&connections);
        let hits = Arc::new(AtomicUsize::new(0));
        let hit_counter = Arc::clone(&hits);
        let request_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let lines_sink = Arc::clone(&request_lines);
        let thread = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        connection_counter.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 2048];
                        if let Ok(n) = stream.read(&mut buf)
                            && n > 0
                        {
                            hit_counter.fetch_add(1, Ordering::SeqCst);
                            let first = String::from_utf8_lossy(&buf[..n]).replace("\r\n", " | ");
                            lines_sink.lock().unwrap().push(first);
                        }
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
            connections,
            hits,
            request_lines,
            stop,
            thread: Some(thread),
        }
    }

    /// HTTP requests that reached the evil origin.
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    /// Request lines received by the evil origin (test-local diagnostics, never sent to govbr-mcp output).
    fn request_lines(&self) -> Vec<String> {
        self.request_lines.lock().unwrap().clone()
    }

    /// TCP connections accepted, with or without a request (diagnostic only).
    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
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
            // One-shot: after the first navigation the script stops, so a refused navigation is tried once.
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
    let done = false;
    const timer = setInterval(async () => {{
      if (done) {{ return; }}
      try {{
        const r = await fetch('/auth-check', {{ cache: 'no-store' }});
        const j = await r.json();
        if (j.authenticated) {{
          done = true;
          clearInterval(timer);
          if (j.evil) {{
            await fetch('/signin-evil-attempt', {{ method: 'POST' }});
            window.location.href = j.evil;
          }} else {{
            window.location.href = 'http://127.0.0.1:{port}/home?canary=CANARY_QUERY_123';
          }}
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
            let (auth, evil_target) = {
                let st = state.lock().unwrap();
                let evil_target = if st.signin_redirect_evil {
                    st.evil_port
                } else {
                    None
                };
                (st.authenticated, evil_target)
            };
            let evil = match (auth, evil_target) {
                (true, Some(ep)) => {
                    format!(
                        "\"http://127.0.0.1:{ep}/CANARY_EVIL_ORIGIN_888?canary=CANARY_QUERY_123\""
                    )
                }
                _ => "null".to_string(),
            };
            let body = format!(r#"{{"authenticated":{auth},"evil":{evil}}}"#);
            write_response(
                stream,
                "200 OK",
                "application/json; charset=utf-8",
                &[("Cache-Control", "no-store")],
                body.as_bytes(),
            );
        }
        "/signin-evil-attempt" => {
            state.lock().unwrap().signin_evil_attempts += 1;
            write_response(stream, "204 No Content", "text/plain", &[], &[]);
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
    let (mode, authenticated, expired, delayed_phase, evil_port, test_pid, slow) = {
        let st = state.lock().unwrap();
        (
            st.mode,
            st.authenticated,
            st.expired,
            st.delayed_phase,
            st.evil_port,
            st.test_pid,
            st.slow_attachment,
        )
    };

    match path {
        "/" | "/home" if mode == PortalMode::LiveCnisRender && authenticated => {
            state.lock().unwrap().home_hits += 1;
            let body = portal_html(
                "Meu INSS",
                r##"<main>
  <div role="button" tabindex="0" onclick="location.hash = '#/extrato-previdenciario'">
    <div>Extrato de Contribuições (CNIS)</div>
  </div>
</main>
<template id="cnis">
  <nav><span aria-current="page">Extrato de Contribuições (CNIS)</span></nav>
  <header><h2 id="cnis-title" tabindex="-1">Extrato de Contribuições (CNIS)</h2></header>
</template>
<template id="baixar">
  <button class="br-button" type="button">Baixar Documento</button>
</template>
<div role="dialog" hidden>
  <button type="button"></button>
  <div role="button" onclick="location.href = '/download-http.pdf?canary=CANARY_QUERY_123'">
    <label>Vínculos e contribuições</label>
  </div>
  <div role="button"><label>Vínculos, contribuições e remunerações</label></div>
  <div role="button"><label>Contribuições por Ano Civil (a partir de 11/2019)</label></div>
</div>
<script>
  const main = document.querySelector('main');
  const dialog = document.querySelector('[role="dialog"]');
  window.addEventListener('hashchange', () => {
    main.replaceChildren(document.querySelector('#cnis').content.cloneNode(true));
    // Baixar renders after the 1.5 s post-click settle, as on the live cold load; the observe deadline still covers it.
    setTimeout(() => {
      const baixar = document.querySelector('#baixar').content.firstElementChild.cloneNode(true);
      baixar.addEventListener('click', () => {
        fetch('/baixar-hit', {method: 'POST'});
        main.setAttribute('aria-hidden', 'true');
        dialog.hidden = false;
      });
      main.append(baixar);
    }, 3000);
  });
</script>"##,
            );
            write_html(stream, &body);
        }
        "/" => match mode {
            PortalMode::LandingShortcutAndEntrar => {
                if authenticated {
                    render_shortcut_home(stream);
                } else {
                    // Public landing: the CNIS shortcut leads to sign-in, and gov.br login is offered too.
                    let body = portal_html(
                        "Meu INSS",
                        &format!(
                            r#"<h1>Meu INSS</h1>
<button type="button" onclick="window.location.href='http://localhost:{port}/signin?canary=CANARY_QUERY_123'">Extrato de Contribuições (CNIS)</button>
<button type="button">Entrar com gov.br</button>"#
                        ),
                    );
                    write_html(stream, &body);
                }
            }
            PortalMode::JavascriptControl => {
                let body = portal_html(
                    "Meu INSS JS Control",
                    r#"<h1>Meu INSS</h1>
<a href="javascript:void(0)" onclick="window.location.href='/cnis?canary=CANARY_QUERY_123'">Extrato de Contribuições (CNIS)</a>"#,
                );
                write_html(stream, &body);
            }
            PortalMode::DuplicateChoiceLabel
            | PortalMode::PartialChoices
            | PortalMode::InlinePdfChoice
            | PortalMode::UntrustedChoiceHref
            | PortalMode::UntrustedBaseHref
            | PortalMode::UntrustedFormAction => {
                render_choices_page(stream, mode, port, evil_port, test_pid, slow);
            }
            PortalMode::ShortcutHome | PortalMode::LiveCnisRender => {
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
                render_choices_page(stream, mode, port, evil_port, test_pid, false);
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
                render_choices_page(stream, mode, port, evil_port, test_pid, false);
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
            render_choices_page(stream, mode, port, evil_port, test_pid, slow);
        }
        "/baixar-hit" => {
            state.lock().unwrap().baixar_clicks += 1;
            write_response(stream, "204 No Content", "text/plain", &[], &[]);
        }
        "/noop-choice" => {
            state.lock().unwrap().noop_choice_clicks += 1;
            write_response(stream, "204 No Content", "text/plain", &[], &[]);
        }
        "/choice-hit" => {
            state.lock().unwrap().choice_clicks += 1;
            write_response(stream, "204 No Content", "text/plain", &[], &[]);
        }
        "/inline-pdf.pdf" => {
            // Same-tab navigation to a PDF shown inline: no Content-Disposition, so it is not a download.
            state.lock().unwrap().inline_pdf_hits += 1;
            write_response(
                stream,
                "200 OK",
                "application/pdf",
                &[("Cache-Control", "no-store")],
                &minimal_pdf_bytes(),
            );
        }
        "/download-slow.pdf" => {
            // Counts the request when the click reaches the server, then answers late so a client
            // cancel can land while the download is still in flight.
            state.lock().unwrap().download_requests += 1;
            std::thread::sleep(Duration::from_secs(3));
            let filename = format!("govbr-v107-e2e-{test_pid}-slow.pdf");
            let disp = format!("attachment; filename=\"{filename}\"");
            write_response(
                stream,
                "200 OK",
                "application/pdf",
                &[
                    ("Content-Disposition", &disp),
                    ("Cache-Control", "no-store"),
                ],
                &minimal_pdf_bytes(),
            );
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

fn render_choices_page(
    stream: &mut TcpStream,
    mode: PortalMode,
    portal_port: u16,
    evil_port: Option<u16>,
    test_pid: u32,
    slow: bool,
) {
    let (head_extra, content) = match mode {
        PortalMode::UntrustedChoiceHref => {
            let other = evil_port.expect("evil_port set");
            (
                String::new(),
                format!(
                    r#"<h1>Opções do CNIS</h1>
<a href="http://127.0.0.1:{other}/CANARY_EVIL_ORIGIN_888" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {{method:'POST'}})">Vínculos e contribuições</a>
<button type="button">Vínculos, contribuições e remunerações</button>
<button type="button">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
                ),
            )
        }
        PortalMode::UntrustedBaseHref => {
            let other = evil_port.expect("evil_port set");
            (
                format!(r#"<base href="http://127.0.0.1:{other}/">"#),
                format!(
                    r#"<h1>Opções do CNIS</h1>
<a href="/CANARY_EVIL_ORIGIN_888" onclick="fetch('http://127.0.0.1:{portal_port}/choice-hit?canary=CANARY_QUERY_123', {{method:'POST'}})">Vínculos e contribuições</a>
<button type="button">Vínculos, contribuições e remunerações</button>
<button type="button">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
                ),
            )
        }
        PortalMode::UntrustedFormAction => {
            let other = evil_port.expect("evil_port set");
            (
                String::new(),
                format!(
                    r#"<h1>Opções do CNIS</h1>
<form action="/choice-hit?canary=CANARY_QUERY_123" method="post" onsubmit="event.preventDefault(); fetch('/choice-hit?canary=CANARY_QUERY_123', {{method:'POST'}});">
  <label for="evil-choice-submit">Vínculos e contribuições</label>
  <button id="evil-choice-submit" type="submit" formaction="http://127.0.0.1:{other}/CANARY_EVIL_ORIGIN_888"></button>
</form>
<button type="button">Vínculos, contribuições e remunerações</button>
<button type="button">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
                ),
            )
        }
        _ => (String::new(), choices_content(mode, test_pid, slow)),
    };
    let body = portal_html_with_head("Opções do Extrato", &head_extra, &content);
    write_html(stream, &body);
}

/// Inner markup of the choices page. The attachment choice (default arm) is a plain same-tab link.
fn choices_content(mode: PortalMode, test_pid: u32, slow: bool) -> String {
    match mode {
        PortalMode::DuplicateChoiceLabel => r#"<h1>Opções do CNIS</h1>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Vínculos e contribuições</button>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Vínculos e contribuições</button>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Vínculos, contribuições e remunerações</button>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
            .to_string(),
        PortalMode::PartialChoices => r#"<h1>Opções do CNIS</h1>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Vínculos e contribuições</button>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
            .to_string(),
        PortalMode::InlinePdfChoice => r#"<h1>Opções do CNIS</h1>
<a href="/inline-pdf.pdf?canary=CANARY_QUERY_123">Vínculos e contribuições</a>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Vínculos, contribuições e remunerações</button>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {method:'POST'})">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
            .to_string(),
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
        _ => {
            let href = if slow {
                "/download-slow.pdf"
            } else {
                "/download-http.pdf"
            };
            format!(
                r#"<h1>Opções do CNIS</h1>
<button type="button" onclick="fetch('/choice-hit?canary=CANARY_QUERY_123', {{method:'POST'}})">Vínculos e contribuições</button>
<a href="{href}?canary=CANARY_QUERY_123">Vínculos, contribuições e remunerações</a>
<button type="button">Contribuições por Ano Civil (a partir de 11/2019)</button>"#
            )
        }
    }
}

/// Network-only evidence (A5): the attachment choice is a plain `<a href>` with no `download` attribute,
/// no onclick and no blob or data URL, so the page's blob and data hooks cannot fire. A download observed
/// for it can only come from the `content-disposition: attachment` response, which is the signal we count.
#[test]
fn attachment_fixture_is_plain_link_so_download_evidence_is_network_only() {
    for slow in [false, true] {
        let html = choices_content(PortalMode::ShortcutHome, 4242, slow);
        let attachment = if slow {
            "/download-slow.pdf"
        } else {
            "/download-http.pdf"
        };
        let open = format!("<a href=\"{attachment}?canary=");
        let start = html
            .find(&open)
            .unwrap_or_else(|| panic!("attachment choice is not a plain link: {html}"));
        let end = start + html[start..].find("</a>").expect("anchor closes");
        let anchor = &html[start..end];
        assert!(
            !anchor.contains(" download"),
            "anchor has a download attribute: {anchor}"
        );
        assert!(
            !anchor.contains("onclick"),
            "anchor has a click handler: {anchor}"
        );
        for hook in ["createObjectURL", "Blob", "data:", "blob:"] {
            assert!(
                !html.contains(hook),
                "choices page has {hook}, which would feed the page hooks"
            );
        }
    }
}

fn portal_html(title: &str, inner: &str) -> String {
    portal_html_with_head(title, "", inner)
}

fn portal_html_with_head(title: &str, head_extra: &str, inner: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="pt-BR">
<head>
  <meta charset="utf-8">
  {head_extra}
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

fn pin_e2e_binary(source: &Path) -> io::Result<File> {
    let bytes = fs::read(source)?;
    let marker = E2E_PORTAL_PORT_ENV.as_bytes();
    if !bytes.windows(marker.len()).any(|window| window == marker) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} lacks the e2e-portal build marker", source.display()),
        ));
    }

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("automation-e2e-bin-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&dir)?;
    let copy = dir.join("govbr-mcp");
    let pinned = (|| {
        fs::write(&copy, bytes)?;
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o500))?;
        File::open(&copy)
    })();
    fs::remove_dir_all(&dir)?;
    pinned
}

fn e2e_binary() -> PathBuf {
    static PINNED: OnceLock<io::Result<File>> = OnceLock::new();
    let file = PINNED
        .get_or_init(|| pin_e2e_binary(Path::new(env!("CARGO_BIN_EXE_govbr-mcp"))))
        .as_ref()
        .unwrap_or_else(|err| panic!("refusing to spawn govbr-mcp for real Browse: {err}"));

    // On Linux the open descriptor keeps the unlinked copy executable until the test process exits.
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        file.as_raw_fd()
    ))
}

#[test]
fn e2e_binary_guard_rejects_missing_marker_and_pins_feature_build() {
    let err = pin_e2e_binary(Path::new("/dev/null")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);

    let path = e2e_binary();
    let metadata = fs::metadata(path).unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o500);
}

/// A fake `zenity` on the server's PATH. It never shows a dialog: it records each call and exits with
/// `exit_code` (0 is Sim, 1 is Não). Tests that reach the salary confirmation use it, never the real one.
struct FakeZenity {
    dir: PathBuf,
    calls: PathBuf,
}

impl FakeZenity {
    fn dir_for(tag: &str) -> PathBuf {
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("automation-e2e-zenity")
            .join(format!("{}-{tag}", std::process::id()))
    }

    fn with_script(tag: &str, body: &str) -> Self {
        let dir = Self::dir_for(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let calls = dir.join("calls.log");
        let script = dir.join("zenity");
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir, calls }
    }

    fn new(tag: &str, exit_code: u8) -> Self {
        let dir = Self::dir_for(tag);
        let calls = dir.join("calls.log");
        let body = format!(
            "#!/bin/sh\necho called >> '{}'\nexit {exit_code}\n",
            calls.display()
        );
        Self::with_script(tag, &body)
    }

    /// First invocation records itself, creates `started`, and sleeps until reaped on cancel.
    /// Subsequent invocations record themselves and approve (`exit 0`).
    fn hang_then_approve(tag: &str) -> (Self, PathBuf) {
        let dir = Self::dir_for(tag);
        let calls = dir.join("calls.log");
        let started = dir.join("started");
        let body = format!(
            "#!/bin/sh\necho called >> '{}'\nif [ ! -f '{}' ]; then\n  : > '{}'\n  exec sleep 30\nfi\nexit 0\n",
            calls.display(),
            started.display(),
            started.display(),
        );
        (Self::with_script(tag, &body), started)
    }

    fn call_count(&self) -> usize {
        std::fs::read_to_string(&self.calls)
            .map(|raw| raw.lines().count())
            .unwrap_or(0)
    }
}

impl Drop for FakeZenity {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Wire {
    fn spawn(portal_port: u16, zenity: Option<&FakeZenity>) -> Self {
        let mut command = Command::new(e2e_binary());
        command
            .arg("--automate-cnis")
            .env(E2E_PORTAL_PORT_ENV, portal_port.to_string())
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

        // The portal and sign-in origins are the test's own URLs: no response or stderr line may carry them.
        let port = self.server.port;
        let mut forbidden: Vec<String> = extra_forbidden.to_vec();
        forbidden.push(format!("127.0.0.1:{port}"));
        forbidden.push(format!("localhost:{port}"));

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
        for forbidden in &forbidden {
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
        // Cleanup guard: runs on panic too, so it must never panic itself (a second panic aborts).
        // Ensure child exits before closing any leftover group tabs.
        drop(self.wire.take());
        if let Some(leftover) = try_browse_tabs_in_group(&self.group)
            && !leftover.is_empty()
        {
            let _ = Command::new("browse")
                .args(["tabs", "--action", "close", "--group", &self.group])
                .output();
        }
        cleanup_test_downloads(&self.download_prefix);
    }
}

/// Lists the tabs of one group. `None` when the Browse call itself fails.
fn try_browse_tabs_in_group(group: &str) -> Option<Vec<Value>> {
    let out = Command::new("browse")
        .args(["tabs", "--action", "list", "--group", group])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(parsed["tabs"].as_array().cloned().unwrap_or_default())
}

fn browse_tabs_in_group(group: &str) -> Vec<Value> {
    try_browse_tabs_in_group(group).expect("browse tabs --action list failed")
}

/// Fails if any tab of our group sits on the attacker origin. Reads only the url Browse reports for our tabs.
fn assert_tab_not_on_port(group: &str, port: u16) {
    let tabs = browse_tabs_in_group(group);
    for tab in &tabs {
        let url = tab["url"].as_str().expect("tabs list gives each tab a url");
        let on_attacker = [format!("127.0.0.1:{port}/"), format!("127.0.0.1:{port}?")]
            .iter()
            .any(|prefix| url.contains(prefix.as_str()))
            || url.ends_with(&format!("127.0.0.1:{port}"));
        assert!(!on_attacker, "a tab of our group is on the attacker origin");
    }
}

/// User-side close of one group, exactly as the user would close our window: only that group.
fn browse_close_group_as_user(group: &str) {
    let args = json!({ "action": "close", "group": group }).to_string();
    let out = Command::new("browse")
        .args(["tabs", "--json", &args])
        .output()
        .expect("run browse tabs --json close");
    assert!(
        out.status.success(),
        "browse tabs close of {group} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn wait_until_path(desc: &str, path: &Path) {
    let deadline = Instant::now() + STATE_WAIT_TIMEOUT;
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for file ({desc}): {}", path.display());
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
    assert_eq!(stop["download"], "observed");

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
fn e2e_resume_reaches_cnis_dialog_after_live_render_order() {
    let mut h = E2eHarness::new(PortalMode::LiveCnisRender, false, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    h.server.state.lock().unwrap().authenticated = true;
    h.server
        .wait_until("sign-in page redirects to /home", |st| st.home_hits > 0);

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "choice_required", "{resume}");
    assert_eq!(resume["screen"], "choices");
    h.server
        .wait_until("Baixar click reaches portal", |st| st.baixar_clicks > 0);
    assert_eq!(h.server.state.lock().unwrap().baixar_clicks, 1);

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes"
    }));
    assert_eq!(dl["status"], "download_observed");
    assert_eq!(dl["download"], "observed");
    assert_eq!(dl["acted"], true);
    assert_eq!(h.server.state.lock().unwrap().download_requests, 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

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
    // The untrusted href is refused before the click, so no request reaches the attacker origin.
    assert_eq!(
        evil.hits(),
        0,
        "evil origin received requests {:?} (connections: {})",
        evil.request_lines(),
        evil.connections()
    );

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);
    assert_eq!(
        evil.hits(),
        0,
        "evil origin received requests after stop {:?} (connections: {})",
        evil.request_lines(),
        evil.connections()
    );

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

    let cancelled = h.call_automation(json!({ "action": "status" }));
    assert_eq!(cancelled["status"], "cancelled");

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

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_inline_pdf_choice_is_unverified_not_observed() {
    let mut h = E2eHarness::new(PortalMode::InlinePdfChoice, true, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");
    assert_eq!(start["screen"], "choices");

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes"
    }));
    assert_eq!(
        dl["status"], "download_requested_unverified",
        "an inline PDF in the same tab is not a download: {dl}"
    );
    assert_eq!(dl["download"], "requested_unverified");
    assert_eq!(dl["acted"], true);
    h.server
        .wait_until("choice navigated the tab to the inline PDF", |st| {
            st.inline_pdf_hits > 0
        });

    let repeat = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes"
    }));
    assert_eq!(repeat["status"], "download_already_requested");
    assert_eq!(repeat["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().inline_pdf_hits, 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_landing_shortcut_and_entrar_is_sign_in_required_on_first_login() {
    let mut h = E2eHarness::new(PortalMode::LandingShortcutAndEntrar, false, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(
        start["status"], "sign_in_required",
        "first login must not read as an expired session: {start}"
    );
    assert_eq!(start["screen"], "sign_in");
    assert_eq!(start["acted"], true);
    h.assert_tabs_count(1);

    h.server.state.lock().unwrap().authenticated = true;
    h.server
        .wait_until("sign-in page redirects to /home", |st| st.home_hits > 0);

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "choice_required");
    assert_eq!(resume["screen"], "choices");
    assert_eq!(resume["acted"], true);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_duplicate_choice_label_is_ambiguous_with_no_clicks() {
    let mut h = E2eHarness::new(PortalMode::DuplicateChoiceLabel, true, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "ambiguous_control");
    assert_eq!(start["screen"], "choices");

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes"
    }));
    assert_eq!(dl["status"], "ambiguous_control");
    assert_eq!(dl["download"], "none");
    assert_eq!(dl["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().choice_clicks, 0);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_partial_choice_set_is_unrecognized_with_no_clicks() {
    let mut h = E2eHarness::new(PortalMode::PartialChoices, true, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "unrecognized_screen");
    assert_eq!(start["screen"], "unknown");

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes"
    }));
    assert_eq!(dl["status"], "unrecognized_screen");
    assert_eq!(dl["download"], "none");
    assert_eq!(dl["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().choice_clicks, 0);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_sign_in_side_redirect_to_evil_origin_is_untrusted() {
    let evil = EvilServer::start();
    let evil_port = evil.port;
    let mut h = E2eHarness::new(PortalMode::ShortcutHome, false, Some(evil_port));
    h.server.state.lock().unwrap().signin_redirect_evil = true;

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    assert_eq!(start["screen"], "sign_in");

    h.server.state.lock().unwrap().authenticated = true;
    h.server.wait_until(
        "sign-in page tried to hand the tab to the evil origin",
        |st| st.signin_evil_attempts > 0,
    );
    // Let the refused navigation settle before the engine looks at the tab.
    std::thread::sleep(Duration::from_secs(1));

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "untrusted_origin", "{resume}");
    assert_eq!(resume["acted"], false);
    // The redirect is the page's own navigation, not a click of ours, so no pre-check can stop it and
    // Browse stops it only after its first request. What must hold: the tab is not left on the attacker.
    assert_tab_not_on_port(&h.group, evil_port);
    // Recorded, not forbidden: the first request may reach the attacker origin before Browse refuses it.
    eprintln!(
        "[e2e_sign_in_redirect] evil origin hits after the page-initiated redirect: {} (connections: {})",
        evil.hits(),
        evil.connections()
    );

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[evil_port.to_string()]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_stdin_close_with_live_tab_closes_group_and_exits() {
    let mut h = E2eHarness::new(PortalMode::ShortcutHome, false, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    h.assert_tabs_count(1);

    // No stop: closing stdin is the only shutdown signal. Clean exit and an empty group are both required.
    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_user_closed_window_is_tab_lost_then_stop_is_idempotent() {
    let mut h = E2eHarness::new(PortalMode::ShortcutHome, false, None);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "sign_in_required");
    h.assert_tabs_count(1);

    let group = h.group.clone();
    browse_close_group_as_user(&group);
    h.assert_tabs_count(0);

    let resume = h.call_automation(json!({ "action": "resume" }));
    assert_eq!(resume["status"], "tab_lost");
    assert_eq!(resume["download"], "none");
    assert_eq!(resume["acted"], false);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], false);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_stop_start_then_same_choice_download_is_refused() {
    let zenity = FakeZenity::new("stop-start-latch", 0);
    let mut h = E2eHarness::with_consent(PortalMode::ShortcutHome, true, &zenity);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");

    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": true
    }));
    assert_eq!(dl["status"], "download_observed");
    assert_eq!(h.server.state.lock().unwrap().download_requests, 1);
    assert_eq!(zenity.call_count(), 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    let restart = h.call_automation(json!({ "action": "start" }));
    assert_eq!(restart["status"], "choice_required");
    assert_eq!(restart["acted"], true);
    h.assert_tabs_count(1);

    let again = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": true
    }));
    assert_eq!(
        again["status"], "download_already_requested",
        "the same choice must not be clicked again after stop and start: {again}"
    );
    assert_eq!(again["acted"], false);
    assert_eq!(h.server.state.lock().unwrap().download_requests, 1);
    // Process latch blocks before spawning Zenity a second time.
    assert_eq!(zenity.call_count(), 1);

    // Cross-session latch hit on the salary choice must NOT block a different choice in the new session.
    let other = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes"
    }));
    assert_eq!(other["status"], "download_requested_unverified", "{other}");
    assert_eq!(other["download"], "requested_unverified");
    assert_eq!(other["acted"], true);
    h.server
        .wait_until("second-session choice click hit /choice-hit", |st| {
            st.choice_clicks == 1
        });
    assert_eq!(h.server.state.lock().unwrap().download_requests, 1);
    assert_eq!(zenity.call_count(), 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_cancel_mid_download_then_download_again_does_not_click() {
    let zenity = FakeZenity::new("cancel-mid-dl", 0);
    let mut h = E2eHarness::with_consent(PortalMode::ShortcutHome, true, &zenity);
    h.server.state.lock().unwrap().slow_attachment = true;

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");

    let cancelled_id = h.wire().send_request(
        "tools/call",
        json!({
            "name": "cnis_automation",
            "arguments": {
                "action": "download",
                "choice": "vinculos_contribuicoes_remuneracoes",
                "salary_confirmed": true
            }
        }),
    );
    // Cancel only once Zenity approved and the click has reached the server.
    h.server
        .wait_until("choice click reached the slow attachment", |st| {
            st.download_requests > 0
        });
    assert_eq!(zenity.call_count(), 1);
    h.wire().send(json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {
            "requestId": cancelled_id,
            "reason": "client cancelled mid-download"
        }
    }));
    // rmcp suppresses the wire response for a cancelled request, while server.rs invokes
    // automation.cancelled() (Status::Cancelled, leaving the tab open instead of stopping).
    // The next status call reports cancelled, with the screen and download recorded at the cancel.
    assert!(
        h.wire()
            .try_wait_response(cancelled_id, Duration::from_millis(1200))
            .is_none(),
        "cancelled download {cancelled_id} should not emit a response"
    );
    h.assert_tabs_count(1);

    let status_after = h.call_automation(json!({ "action": "status" }));
    assert_ne!(status_after["status"], "stopped");
    assert_eq!(status_after["status"], "cancelled", "{status_after}");
    assert_eq!(status_after["screen"], "choices");
    assert_eq!(status_after["download"], "requested_unverified");
    assert_eq!(status_after["acted"], false);
    assert!(
        status_after["message"]
            .as_str()
            .is_some_and(|m| m.contains("pode ter acontecido")),
        "{status_after}"
    );

    let again = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": true
    }));
    assert_eq!(again["status"], "download_already_requested", "{again}");
    assert_eq!(again["acted"], false);
    assert_eq!(zenity.call_count(), 1);

    // Let the slow attachment finish, then confirm no second click ever reached the portal.
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        h.server.state.lock().unwrap().download_requests,
        1,
        "a second click reached the portal"
    );
    assert_eq!(zenity.call_count(), 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_untrusted_target_href_base_uri_and_formaction_refused_before_click() {
    let evil = EvilServer::start();
    let evil_port = evil.port;

    for mode in [
        PortalMode::UntrustedChoiceHref,
        PortalMode::UntrustedBaseHref,
        PortalMode::UntrustedFormAction,
    ] {
        let mut h = E2eHarness::new(mode, true, Some(evil_port));

        let start = h.call_automation(json!({ "action": "start" }));
        assert_eq!(start["status"], "choice_required");
        assert_eq!(start["screen"], "choices");

        let dl = h.call_automation(json!({
            "action": "download",
            "choice": "vinculos_contribuicoes"
        }));
        assert_eq!(dl["status"], "untrusted_origin", "{dl}");
        assert_eq!(dl["screen"], "untrusted", "{dl}");
        assert_eq!(dl["download"], "none", "{dl}");
        assert_eq!(dl["acted"], false, "{dl}");
        assert_eq!(
            evil.hits(),
            0,
            "evil origin received requests {:?} (connections: {})",
            evil.request_lines(),
            evil.connections()
        );
        assert_eq!(
            h.server.state.lock().unwrap().choice_clicks,
            0,
            "untrusted target should never be clicked"
        );

        let stop = h.call_automation(json!({ "action": "stop" }));
        assert_eq!(stop["status"], "stopped");
        assert_eq!(stop["acted"], true);
        h.finish_and_assert_clean(&[evil_port.to_string()]);
    }

    // Inert javascript:void(0) portal controls must continue working normally.
    let mut h = E2eHarness::new(PortalMode::JavascriptControl, true, None);
    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required", "{start}");
    assert_eq!(start["screen"], "choices");
    assert_eq!(start["acted"], true);
    assert_eq!(h.server.state.lock().unwrap().baixar_clicks, 1);
    assert_eq!(evil.hits(), 0);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);
    h.finish_and_assert_clean(&[]);
}

#[test]
#[ignore = "real Browse E2E; run with --features e2e-portal --test automation_e2e -- --ignored --test-threads=1"]
fn e2e_status_and_cancel_while_salary_consent_open_preserves_session_and_does_not_latch() {
    let (zenity, started) = FakeZenity::hang_then_approve("status-cancel-consent");
    let mut h = E2eHarness::with_consent(PortalMode::ShortcutHome, true, &zenity);

    let start = h.call_automation(json!({ "action": "start" }));
    assert_eq!(start["status"], "choice_required");
    assert_eq!(start["screen"], "choices");
    assert_eq!(start["download"], "none");

    let cancelled_id = h.wire().send_request(
        "tools/call",
        json!({
            "name": "cnis_automation",
            "arguments": {
                "action": "download",
                "choice": "vinculos_contribuicoes_remuneracoes",
                "salary_confirmed": true
            }
        }),
    );
    wait_until_path("fake zenity consent dialog opened", &started);
    assert_eq!(zenity.call_count(), 1);

    // Lock-free Snapshot must answer immediately with choice_required while Zenity holds the session lock.
    let status_open = h.call_automation(json!({ "action": "status" }));
    assert_eq!(status_open["status"], "choice_required", "{status_open}");
    assert_eq!(status_open["screen"], "choices");
    assert_eq!(status_open["download"], "none");
    assert_eq!(status_open["acted"], false);
    assert_ne!(status_open["status"], "busy");

    h.wire().send(json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {
            "requestId": cancelled_id,
            "reason": "client cancelled while consent dialog open"
        }
    }));
    assert!(
        h.wire()
            .try_wait_response(cancelled_id, Duration::from_millis(1200))
            .is_none(),
        "cancelled download {cancelled_id} should not emit a response"
    );
    h.assert_tabs_count(1);

    let status_after = h.call_automation(json!({ "action": "status" }));
    assert_ne!(status_after["status"], "stopped");
    assert_eq!(status_after["status"], "cancelled", "{status_after}");
    assert_eq!(status_after["screen"], "choices");
    assert_eq!(status_after["download"], "none");
    assert_eq!(status_after["acted"], false);
    assert!(
        status_after["message"]
            .as_str()
            .is_some_and(|m| m.contains("Nenhum download foi pedido nesta sessão")),
        "{status_after}"
    );
    assert_eq!(h.server.state.lock().unwrap().download_requests, 0);

    // Cancel during consent must NOT set the latch: a subsequent download re-prompts and succeeds.
    let dl = h.call_automation(json!({
        "action": "download",
        "choice": "vinculos_contribuicoes_remuneracoes",
        "salary_confirmed": true
    }));
    assert_eq!(dl["status"], "download_observed", "{dl}");
    assert_eq!(dl["download"], "observed");
    assert_eq!(dl["acted"], true);
    assert_eq!(zenity.call_count(), 2);
    assert_eq!(h.server.state.lock().unwrap().download_requests, 1);

    let stop = h.call_automation(json!({ "action": "stop" }));
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["acted"], true);

    h.finish_and_assert_clean(&[]);
}
