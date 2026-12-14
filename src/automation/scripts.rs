//! Destinos fixos e scripts JS do Browse. Nada daqui vem do chamador.

use serde_json::Value;

use super::Choice;

const MAX_COUNT: u64 = 99;

/// Origens e endereço de entrada. Em produção são constantes; só o harness `e2e-portal` troca.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Destinations {
    pub entry_url: String,
    pub portal_origin: String,
    pub sign_in_origins: Vec<String>,
}

impl Destinations {
    /// Todas as origens permitidas na aba do Browse: portal seguido das origens de entrada.
    pub(crate) fn allowed_origins(&self) -> Vec<String> {
        let mut allowed = Vec::with_capacity(1 + self.sign_in_origins.len());
        allowed.push(self.portal_origin.clone());
        allowed.extend(self.sign_in_origins.iter().cloned());
        allowed
    }
}

/// Destinos usados pelo motor. Sem a feature `e2e-portal`, só valem os de produção.
pub(crate) fn destinations() -> Destinations {
    #[cfg(feature = "e2e-portal")]
    {
        if let Some(port) = e2e_portal_port() {
            return Destinations {
                entry_url: format!("http://127.0.0.1:{port}/"),
                portal_origin: format!("http://127.0.0.1:{port}"),
                sign_in_origins: vec![format!("http://localhost:{port}")],
            };
        }
    }
    production()
}

fn production() -> Destinations {
    Destinations {
        entry_url: "https://meu.inss.gov.br/".into(),
        portal_origin: "https://meu.inss.gov.br".into(),
        sign_in_origins: vec!["https://sso.acesso.gov.br".into()],
    }
}

/// Porta do harness, só com a feature `e2e-portal`. Aceita apenas dígitos e porta diferente de zero.
#[cfg(feature = "e2e-portal")]
fn e2e_portal_port() -> Option<u16> {
    let raw = std::env::var("GOVBR_MCP_E2E_PORTAL_PORT").ok()?;
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u16>().ok().filter(|port| *port != 0)
}

/// Alvo de um clique por texto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Shortcut,
    Baixar,
}

/// Scripts fixos. Só as origens e as chaves de rótulo entram como substituição.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script {
    Observe,
    Click(Target),
    SearchCnis,
    ClickChoice(Choice),
}

impl Script {
    /// Código JS completo do script, já com as origens do destino.
    pub(crate) fn code(&self, d: &Destinations) -> String {
        let prelude = origin_prelude(d);
        match self {
            Script::Observe => format!("{prelude}\n{OBSERVE_HEAD}{DOM_HELPERS}\n{OBSERVE_TAIL}"),
            Script::Click(target) => {
                let key = match target {
                    Target::Shortcut => "\"shortcut\"",
                    Target::Baixar => "\"baixar\"",
                };
                format!(
                    "{prelude}\nconst TARGET_KEY = {key};\n{TARGET_CLEANUP_FN}\n{CLICK_HEAD}{DOM_HELPERS}\n{CLICK_TAIL}"
                )
            }
            Script::SearchCnis => {
                format!("{prelude}\n{TARGET_CLEANUP_FN}\n{SEARCH_HEAD}{DOM_HELPERS}\n{SEARCH_TAIL}")
            }
            Script::ClickChoice(choice) => {
                let key = match choice {
                    Choice::VinculosContribuicoes => "\"vc\"",
                    Choice::VinculosContribuicoesRemuneracoes => "\"vcr\"",
                    Choice::ContribuicoesAnoCivil => "\"ano\"",
                };
                format!(
                    "{prelude}\nconst CHOICE_KEY = {key};\n{RESTORE_CHOICE_FN}\n{CLICK_CHOICE_HEAD}{DOM_HELPERS}\n{CLICK_CHOICE_TAIL}"
                )
            }
        }
    }

    /// Prazo do script em milissegundos, usado no `timeoutMs` do Browse.
    pub(crate) fn timeout_ms(&self) -> u64 {
        match self {
            Script::Observe => 8_000,
            Script::Click(_) | Script::SearchCnis => 12_000,
            Script::ClickChoice(_) => 15_000,
        }
    }
}

fn origin_prelude(d: &Destinations) -> String {
    let portal = serde_json::to_string(&d.portal_origin).expect("string serializes to json");
    let sign_ins = serde_json::to_string(&d.sign_in_origins).expect("vec serializes to json");
    format!(
        "const PORTAL = {portal};\nconst SIGN_INS = {sign_ins};\nconst ALLOWED = [PORTAL, ...SIGN_INS];\n{ORIGIN_FN}"
    )
}

const ORIGIN_FN: &str = r#"function classifyOrigin() {
  const raw = String(page.url() || '');
  if (!raw || /^about:/i.test(raw)) return 'blank';
  const m = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*):\/\/([^/?#]*)/);
  if (!m) return 'other';
  const scheme = m[1].toLowerCase();
  if (scheme !== 'http' && scheme !== 'https') return 'other';
  let hostport = m[2];
  if (!hostport || hostport.includes('@') || hostport.includes('\\') || !/^[a-z0-9.-]+(:[0-9]+)?$/i.test(hostport)) {
    return 'other';
  }
  hostport = hostport.toLowerCase();
  if (scheme === 'http' && hostport.endsWith(':80')) hostport = hostport.slice(0, -3);
  if (scheme === 'https' && hostport.endsWith(':443')) hostport = hostport.slice(0, -4);
  if (!hostport) return 'other';
  const origin = scheme + '://' + hostport;
  if (origin === PORTAL) return 'portal';
  if (SIGN_INS.includes(origin)) return 'sign_in';
  return 'other';
}"#;

// Injetado apenas dentro de `page.evaluate` quando `classifyOrigin() === 'portal'`.
const DOM_HELPERS: &str = r#"const LABELS = {
  entrar: "Entrar com gov.br",
  shortcut: "Extrato de Contribuições (CNIS)",
  search: "Do que você precisa?",
  baixar: "Baixar Documento",
  vc: "Vínculos e contribuições",
  vcr: "Vínculos, contribuições e remunerações",
  ano: "Contribuições por Ano Civil (a partir de 11/2019)"
};
const CLICKABLE = 'button,a[href],[role="button"],[role="link"],[role="menuitem"],[role="option"],[role="radio"],[role="tab"],input[type="button"],input[type="submit"]';
const CLICK_CANDIDATE = CLICKABLE + ',[tabindex],label';
const norm = (s) => String(s ?? '').replace(/\s+/g, ' ').trim().toLocaleLowerCase('pt-BR');
const NORM_LABELS = Object.fromEntries(Object.entries(LABELS).map(([k, v]) => [k, norm(v)]));
function isVisible(el) {
  if (!el || !el.isConnected) return false;
  if (el.closest('[aria-hidden="true"],[inert],[hidden]')) return false;
  const style = getComputedStyle(el);
  if (!style || style.visibility === 'hidden' || style.visibility === 'collapse') return false;
  return el.getClientRects().length > 0;
}
function closestClickTarget(el) {
  let target = el.closest(CLICK_CANDIDATE);
  while (target && target.tagName === 'LABEL' && !target.control) {
    target = target.parentElement?.closest(CLICK_CANDIDATE);
  }
  if (!target || (target.tagName !== 'LABEL' && !target.matches(CLICKABLE) && target.tabIndex < 0)) return null;
  return target;
}
function findTextTargets(key) {
  const want = NORM_LABELS[key];
  const seen = new Set();
  const out = [];
  for (const el of document.querySelectorAll('*')) {
    const tag = el.tagName;
    if (tag === 'HTML' || tag === 'HEAD' || tag === 'SCRIPT' || tag === 'STYLE' || tag === 'NOSCRIPT' || tag === 'TEMPLATE' || tag === 'TITLE') continue;
    const raw = (tag === 'INPUT' && (el.type === 'button' || el.type === 'submit')) ? el.value : el.textContent;
    if (norm(raw) !== want) continue;
    let hasSameChild = false;
    for (const child of el.children) {
      if (norm(child.textContent) === want) {
        hasSameChild = true;
        break;
      }
    }
    if (hasSameChild) continue;
    const target = closestClickTarget(el);
    if (!seen.has(target) && isVisible(target)) {
      seen.add(target);
      out.push(target);
    }
  }
  return out;
}
function hasMatchingLabel(el, want) {
  if (norm(el.getAttribute('placeholder')) === want) return true;
  if (norm(el.getAttribute('aria-label')) === want) return true;
  if (el.labels) {
    for (const lbl of el.labels) {
      if (norm(lbl.textContent) === want) return true;
    }
  }
  if (el.id) {
    for (const lbl of document.querySelectorAll('label[for]')) {
      if (lbl.htmlFor === el.id && norm(lbl.textContent) === want) return true;
    }
  }
  const parentLbl = el.closest('label');
  return Boolean(parentLbl && norm(parentLbl.textContent) === want);
}
function findSearchTargets() {
  const want = NORM_LABELS.search;
  const seen = new Set();
  const out = [];
  for (const el of document.querySelectorAll('input, textarea, [role="searchbox"], [role="combobox"]')) {
    if (el.tagName === 'INPUT' && String(el.type || '').toLowerCase() === 'hidden') continue;
    if (!hasMatchingLabel(el, want)) continue;
    if (!seen.has(el) && isVisible(el)) {
      seen.add(el);
      out.push(el);
    }
  }
  return out;
}
// Antes de qualquer clique ou Enter: o alvo (ou o link, botão, controle ou formulário dele) não pode
// levar para fora das origens permitidas. O Browse só bloqueia a navegação depois do primeiro GET.
function hasUntrustedDestination(el, allowed) {
  const inertJs = /^javascript:\s*(?:void\s*\(\s*0\s*\)\s*;?|;)\s*$/i;
  const isAllowed = (raw, allowInertJs) => {
    const s = String(raw ?? '').trim();
    if (allowInertJs && inertJs.test(s)) return true;
    try {
      return allowed.includes(new URL(s, document.baseURI).origin);
    } catch {
      return false;
    }
  };
  const link = el.closest('a[href],area[href]');
  if (link && !isAllowed(link.getAttribute('href'), true)) return true;
  const label = el.closest('label');
  const controls = [el.control, label && label.control, el.closest('button,input'), el];
  let ctrlForm = null;
  for (const ctrl of controls) {
    if (!ctrl) continue;
    if (ctrl.hasAttribute && ctrl.hasAttribute('formaction') && !isAllowed(ctrl.getAttribute('formaction'), false)) {
      return true;
    }
    if (!ctrlForm && ctrl.form) ctrlForm = ctrl.form;
  }
  const form = ctrlForm || el.form || el.closest('form');
  if (form && !isAllowed(form.getAttribute('action') || document.baseURI, false)) return true;
  return false;
}"#;

const OBSERVE_HEAD: &str = r#"const start = Date.now();
const deadline = start + 5000;
const blankDeadline = start + 2000;
let sawPortal = false;
while (true) {
  const origin = classifyOrigin();
  if (origin === 'blank' && !sawPortal && Date.now() < blankDeadline) {
    await new Promise(r => setTimeout(r, 150));
    continue;
  }
  if (origin !== 'portal') {
    return "GOVBR:" + JSON.stringify({ o: origin });
  }
  sawPortal = true;
  let counts = null;
  try {
    counts = await page.evaluate((portal) => {
      if (location.origin !== portal) return null;
"#;

const OBSERVE_TAIL: &str = r#"      const cap = (arr) => Math.min(99, arr.length);
      return {
        entrar: cap(findTextTargets('entrar')),
        shortcut: cap(findTextTargets('shortcut')),
        search: cap(findSearchTargets()),
        baixar: cap(findTextTargets('baixar')),
        vc: cap(findTextTargets('vc')),
        vcr: cap(findTextTargets('vcr')),
        ano: cap(findTextTargets('ano'))
      };
    }, PORTAL);
  } catch (err) {
    const afterOrigin = classifyOrigin();
    if (afterOrigin !== 'portal') {
      return "GOVBR:" + JSON.stringify({ o: afterOrigin });
    }
    if (Date.now() >= deadline) throw err;
    await new Promise(r => setTimeout(r, 250));
    continue;
  }
  const afterCount = classifyOrigin();
  if (afterCount !== 'portal') {
    return "GOVBR:" + JSON.stringify({ o: afterCount });
  }
  if (!counts) {
    if (Date.now() >= deadline) {
      return "GOVBR:" + JSON.stringify({ o: "other" });
    }
    await new Promise(r => setTimeout(r, 250));
    continue;
  }
  const any = counts.entrar > 0 || counts.shortcut > 0 || counts.search > 0 || counts.baixar > 0 || counts.vc > 0 || counts.vcr > 0 || counts.ano > 0;
  if (any || Date.now() >= deadline) {
    return "GOVBR:" + JSON.stringify({ o: "portal", c: counts });
  }
  await new Promise(r => setTimeout(r, 250));
}"#;

/// Remove o atributo de alvo da nossa aba, só se ainda estiver no portal (guarda dentro da página).
const TARGET_CLEANUP_FN: &str = r#"async function removeTargetAttr(tok) {
  if (classifyOrigin() !== 'portal') return;
  try {
    await page.evaluate(({ portal, tok }) => {
      if (location.origin !== portal) return null;
      const el = document.querySelector('[data-govbr-mcp-target="' + tok + '"]');
      if (el) el.removeAttribute('data-govbr-mcp-target');
      return true;
    }, { portal: PORTAL, tok: tok });
  } catch {}
}"#;

/// Restaura hooks, listeners e atributo do clique de escolha (best effort, só no portal).
const RESTORE_CHOICE_FN: &str = r#"async function restoreChoiceHooks(tok) {
  if (classifyOrigin() !== 'portal') return;
  try {
    await page.evaluate(({ portal, tok }) => {
      if (location.origin !== portal) return null;
      const el = document.querySelector('[data-govbr-mcp-target="' + tok + '"]');
      if (el) el.removeAttribute('data-govbr-mcp-target');
      if (typeof window.__govbrMcpRestore === 'function') {
        window.__govbrMcpRestore();
      }
      delete window.__govbrMcpRestore;
      delete window.__govbrMcpDl;
      return true;
    }, { portal: PORTAL, tok: tok });
  } catch {}
}"#;

const CLICK_HEAD: &str = r#"if (classifyOrigin() !== 'portal') {
  return "GOVBR:" + JSON.stringify({ k: "origin" });
}
const scriptStart = Date.now();
const token = Math.random().toString(36).slice(2) + Date.now().toString(36);
const prep = await page.evaluate(({ portal, targetKey, tok, allowed }) => {
  if (location.origin !== portal) return null;
"#;

const CLICK_TAIL: &str = r#"  const targets = findTextTargets(targetKey);
  if (targets.length !== 1) {
    return { ok: false, n: Math.min(99, targets.length) };
  }
  if (hasUntrustedDestination(targets[0], allowed)) {
    return { ok: false, untrusted: true };
  }
  targets[0].setAttribute('data-govbr-mcp-target', tok);
  return { ok: true };
}, { portal: PORTAL, targetKey: TARGET_KEY, tok: token, allowed: ALLOWED });
if (!prep || classifyOrigin() !== 'portal') {
  return "GOVBR:" + JSON.stringify({ k: "origin" });
}
if (!prep.ok) {
  if (prep.untrusted) return "GOVBR:" + JSON.stringify({ k: "untrusted_target" });
  return "GOVBR:" + JSON.stringify({ k: "not_unique", n: prep.n });
}
try {
  await page.locator('[data-govbr-mcp-target="' + token + '"]').click();
} finally {
  await removeTargetAttr(token);
}
const settleMs = Math.max(0, Math.min(1500, scriptStart + 10500 - Date.now()));
if (settleMs > 0) {
  await new Promise(r => setTimeout(r, settleMs));
}
return "GOVBR:" + JSON.stringify({ k: "clicked" });"#;

const SEARCH_HEAD: &str = r#"if (classifyOrigin() !== 'portal') {
  return "GOVBR:" + JSON.stringify({ k: "origin" });
}
const scriptStart = Date.now();
const token = Math.random().toString(36).slice(2) + Date.now().toString(36);
const prep = await page.evaluate(({ portal, tok, allowed }) => {
  if (location.origin !== portal) return null;
"#;

const SEARCH_TAIL: &str = r#"  const targets = findSearchTargets();
  if (targets.length !== 1) {
    return { ok: false, n: Math.min(99, targets.length) };
  }
  if (hasUntrustedDestination(targets[0], allowed)) {
    return { ok: false, untrusted: true };
  }
  targets[0].setAttribute('data-govbr-mcp-target', tok);
  return { ok: true };
}, { portal: PORTAL, tok: token, allowed: ALLOWED });
if (!prep || classifyOrigin() !== 'portal') {
  return "GOVBR:" + JSON.stringify({ k: "origin" });
}
if (!prep.ok) {
  if (prep.untrusted) return "GOVBR:" + JSON.stringify({ k: "untrusted_target" });
  return "GOVBR:" + JSON.stringify({ k: "not_unique", n: prep.n });
}
try {
  const loc = page.locator('[data-govbr-mcp-target="' + token + '"]');
  await loc.fill("CNIS");
  if (classifyOrigin() !== 'portal') {
    return "GOVBR:" + JSON.stringify({ k: "origin" });
  }
  await loc.press("Enter");
} finally {
  await removeTargetAttr(token);
}
const settleMs = Math.max(0, Math.min(1500, scriptStart + 10500 - Date.now()));
if (settleMs > 0) {
  await new Promise(r => setTimeout(r, settleMs));
}
return "GOVBR:" + JSON.stringify({ k: "clicked" });"#;

const CLICK_CHOICE_HEAD: &str = r#"if (classifyOrigin() !== 'portal') {
  return "GOVBR:" + JSON.stringify({ k: "origin" });
}
const scriptStart = Date.now();
const token = Math.random().toString(36).slice(2) + Date.now().toString(36);
const prep = await page.evaluate(({ portal, choiceKey, tok, allowed }) => {
  if (location.origin !== portal) return null;
"#;

const CLICK_CHOICE_TAIL: &str = r#"  const found = {
    vc: findTextTargets('vc'),
    vcr: findTextTargets('vcr'),
    ano: findTextTargets('ano')
  };
  const chosen = found[choiceKey] || [];
  if (found.vc.length !== 1 || found.vcr.length !== 1 || found.ano.length !== 1) {
    return { ok: false, n: Math.min(99, chosen.length) };
  }
  if (hasUntrustedDestination(chosen[0], allowed)) {
    return { ok: false, untrusted: true };
  }
  chosen[0].setAttribute('data-govbr-mcp-target', tok);

  window.__govbrMcpDl = false;
  const pdfUrls = new Set();
  const origCreate = URL.createObjectURL;
  const origClick = HTMLAnchorElement.prototype.click;
  URL.createObjectURL = function(obj) {
    const u = origCreate.apply(this, arguments);
    if (obj && typeof obj.type === 'string' && obj.type.toLowerCase().startsWith('application/pdf')) {
      pdfUrls.add(u);
    }
    return u;
  };
  HTMLAnchorElement.prototype.click = function() {
    if (this.hasAttribute('download')) {
      const href = String(this.href || '');
      if (pdfUrls.has(href) || href.toLowerCase().startsWith('data:application/pdf')) {
        window.__govbrMcpDl = true;
      }
    }
    return origClick.apply(this, arguments);
  };

  const evtName = 'govbr-mcp-dl-' + tok;
  const readyAttr = 'data-govbr-mcp-main-' + tok;
  const onMainSignal = () => { window.__govbrMcpDl = true; };
  document.addEventListener(evtName, onMainSignal);

  // Fallback para eventos DOM quando CSP bloqueia script inline no mundo principal.
  const onDomClick = (e) => {
    const a = e && e.target && e.target.closest ? e.target.closest('a[download]') : null;
    if (!a) return;
    const href = String(a.href || '');
    if (href.toLowerCase().startsWith('data:application/pdf')) {
      window.__govbrMcpDl = true;
    } else if (!document.documentElement.hasAttribute(readyAttr) && href.startsWith('blob:')) {
      try {
        fetch(href).then((r) => r.blob()).then((b) => {
          if (b && typeof b.type === 'string' && b.type.toLowerCase().startsWith('application/pdf')) {
            window.__govbrMcpDl = true;
          }
        }).catch(() => {});
      } catch {}
    }
  };
  document.addEventListener('click', onDomClick, true);

  // Browse `page.evaluate` roda em mundo isolado; injeta o hook no mundo principal se a CSP permitir.
  try {
    const s = document.createElement('script');
    s.textContent = `(() => {
      document.documentElement.setAttribute(${JSON.stringify(readyAttr)}, "1");
      const pdfs = new Set();
      const oCreate = URL.createObjectURL;
      const oClick = HTMLAnchorElement.prototype.click;
      URL.createObjectURL = function(obj) {
        const u = oCreate.apply(this, arguments);
        if (obj && typeof obj.type === 'string' && obj.type.toLowerCase().startsWith('application/pdf')) {
          pdfs.add(u);
        }
        return u;
      };
      HTMLAnchorElement.prototype.click = function() {
        if (this.hasAttribute('download')) {
          const href = String(this.href || '');
          if (pdfs.has(href) || href.toLowerCase().startsWith('data:application/pdf')) {
            document.dispatchEvent(new CustomEvent(${JSON.stringify(evtName)}));
          }
        }
        return oClick.apply(this, arguments);
      };
      window[${JSON.stringify('__govbrMcpMainRestore_' + tok)}] = () => {
        URL.createObjectURL = oCreate;
        HTMLAnchorElement.prototype.click = oClick;
        document.documentElement.removeAttribute(${JSON.stringify(readyAttr)});
      };
    })();`;
    document.documentElement.appendChild(s);
    s.remove();
  } catch {}

  window.__govbrMcpRestore = () => {
    URL.createObjectURL = origCreate;
    HTMLAnchorElement.prototype.click = origClick;
    document.removeEventListener(evtName, onMainSignal);
    document.removeEventListener('click', onDomClick, true);
    document.documentElement.removeAttribute(readyAttr);
    try {
      const s = document.createElement('script');
      s.textContent = `(() => { const fn = window[${JSON.stringify('__govbrMcpMainRestore_' + tok)}]; if (typeof fn === 'function') fn(); delete window[${JSON.stringify('__govbrMcpMainRestore_' + tok)}]; })();`;
      document.documentElement.appendChild(s);
      s.remove();
    } catch {}
  };
  return { ok: true };
}, { portal: PORTAL, choiceKey: CHOICE_KEY, tok: token, allowed: ALLOWED });
if (!prep || classifyOrigin() !== 'portal') {
  return "GOVBR:" + JSON.stringify({ k: "origin" });
}
if (!prep.ok) {
  if (prep.untrusted) return "GOVBR:" + JSON.stringify({ k: "untrusted_target" });
  return "GOVBR:" + JSON.stringify({ k: "not_unique", n: prep.n });
}

function hasDownloadResponse(stopRes) {
  const exchanges = Array.isArray(stopRes)
    ? stopRes
    : (stopRes && Array.isArray(stopRes.exchanges) ? stopRes.exchanges : []);
  for (const ex of exchanges) {
    if (typeof ex?.response?.status === 'number' && (ex.response.status < 200 || ex.response.status >= 300)) {
      continue;
    }
    const headers = ex && ex.response && ex.response.headers;
    if (!headers) continue;
    if (Array.isArray(headers)) {
      for (const h of headers) {
        if (!h) continue;
        const name = String(h.name || '').trim().toLowerCase();
        const val = String(h.value || '').trim().toLowerCase();
        if (name === 'content-disposition' && val.startsWith('attachment')) return true;
      }
    } else if (typeof headers === 'object') {
      for (const [k, v] of Object.entries(headers)) {
        const name = String(k || '').trim().toLowerCase();
        const val = String(v || '').trim().toLowerCase();
        if (name === 'content-disposition' && val.startsWith('attachment')) return true;
      }
    }
  }
  return false;
}

let netStarted = false;
let observed = false;
try {
  try {
    await network.start({ bodies: false });
    netStarted = true;
  } catch {}

  const clickStart = Date.now();
  await page.locator('[data-govbr-mcp-target="' + token + '"]').click();

  const watchDeadline = Math.min(clickStart + 6000, scriptStart + 12500);
  while (true) {
    if (classifyOrigin() === 'portal') {
      try {
        const flagged = await page.evaluate((portal) => {
          if (location.origin !== portal) return null;
          return Boolean(window.__govbrMcpDl);
        }, PORTAL);
        if (flagged === true) {
          observed = true;
          break;
        }
      } catch {}
    }
    if (Date.now() >= watchDeadline) break;
    await new Promise(r => setTimeout(r, 250));
  }

  if (netStarted) {
    try {
      const stopRes = await network.stop();
      netStarted = false;
      if (!observed && hasDownloadResponse(stopRes)) {
        observed = true;
      }
    } catch {}
  }

  if (!observed && classifyOrigin() === 'portal') {
    try {
      const flagged = await page.evaluate((portal) => {
        if (location.origin !== portal) return null;
        return Boolean(window.__govbrMcpDl);
      }, PORTAL);
      if (flagged === true) {
        observed = true;
      }
    } catch {}
  }
} finally {
  if (netStarted) {
    try {
      await network.stop();
    } catch {}
  }
  await restoreChoiceHooks(token);
}
return "GOVBR:" + JSON.stringify({ k: "clicked", d: Boolean(observed) });"#;

/// Origem da aba, calculada pelo sandbox a partir da URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Portal,
    SignIn,
    Blank,
    Other,
}

/// Quantos alvos visíveis e distintos de cada rótulo existem na página.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub entrar: u8,
    pub shortcut: u8,
    pub search: u8,
    pub baixar: u8,
    pub vc: u8,
    pub vcr: u8,
    pub ano: u8,
}

/// Resultado do script `observe`. Os contadores são zero fora do portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Observation {
    pub origin: Origin,
    pub counts: Counts,
}

/// Resultado de um clique. `NotUnique` traz a contagem encontrada.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClickOutcome {
    Clicked {
        download: bool,
    },
    NotUnique(u8),
    /// O alvo (ou o link, botão, controle ou formulário dele) levaria para fora das origens permitidas. Nada foi clicado.
    UntrustedTarget,
    WrongOrigin,
}

fn parse_count(v: &Value) -> Option<u8> {
    let n = v.as_u64()?;
    if n <= MAX_COUNT { Some(n as u8) } else { None }
}

/// Lê só o formato exato do `observe`. Qualquer outra forma devolve None.
pub(crate) fn parse_observation(v: &Value) -> Option<Observation> {
    let obj = v.as_object()?;
    let origin = obj.get("o")?.as_str()?;
    match origin {
        "blank" => (obj.len() == 1).then_some(Observation {
            origin: Origin::Blank,
            counts: Counts::default(),
        }),
        "sign_in" => (obj.len() == 1).then_some(Observation {
            origin: Origin::SignIn,
            counts: Counts::default(),
        }),
        "other" => (obj.len() == 1).then_some(Observation {
            origin: Origin::Other,
            counts: Counts::default(),
        }),
        "portal" => {
            if obj.len() != 2 {
                return None;
            }
            let c = obj.get("c")?.as_object()?;
            if c.len() != 7 {
                return None;
            }
            Some(Observation {
                origin: Origin::Portal,
                counts: Counts {
                    entrar: parse_count(c.get("entrar")?)?,
                    shortcut: parse_count(c.get("shortcut")?)?,
                    search: parse_count(c.get("search")?)?,
                    baixar: parse_count(c.get("baixar")?)?,
                    vc: parse_count(c.get("vc")?)?,
                    vcr: parse_count(c.get("vcr")?)?,
                    ano: parse_count(c.get("ano")?)?,
                },
            })
        }
        _ => None,
    }
}

/// Lê só o formato exato de um clique. Qualquer outra forma devolve None.
pub(crate) fn parse_click(v: &Value) -> Option<ClickOutcome> {
    let obj = v.as_object()?;
    let kind = obj.get("k")?.as_str()?;
    match kind {
        "clicked" => match obj.len() {
            1 => Some(ClickOutcome::Clicked { download: false }),
            2 => Some(ClickOutcome::Clicked {
                download: obj.get("d")?.as_bool()?,
            }),
            _ => None,
        },
        "not_unique" => {
            if obj.len() != 2 {
                return None;
            }
            Some(ClickOutcome::NotUnique(parse_count(obj.get("n")?)?))
        }
        "untrusted_target" => (obj.len() == 1).then_some(ClickOutcome::UntrustedTarget),
        "origin" => (obj.len() == 1).then_some(ClickOutcome::WrongOrigin),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn allowed_origins_lists_portal_then_sign_in() {
        let d = destinations();
        let allowed = d.allowed_origins();
        assert_eq!(allowed[0], d.portal_origin);
        assert_eq!(&allowed[1..], d.sign_in_origins.as_slice());
        assert_eq!(
            allowed,
            vec![
                "https://meu.inss.gov.br".to_string(),
                "https://sso.acesso.gov.br".to_string()
            ]
        );
    }

    #[test]
    fn timeouts_match_design_bounds() {
        assert_eq!(Script::Observe.timeout_ms(), 8_000);
        assert_eq!(Script::Click(Target::Shortcut).timeout_ms(), 12_000);
        assert_eq!(Script::Click(Target::Baixar).timeout_ms(), 12_000);
        assert_eq!(Script::SearchCnis.timeout_ms(), 12_000);
        assert_eq!(
            Script::ClickChoice(Choice::VinculosContribuicoes).timeout_ms(),
            15_000
        );
        assert_eq!(
            Script::ClickChoice(Choice::VinculosContribuicoesRemuneracoes).timeout_ms(),
            15_000
        );
        assert_eq!(
            Script::ClickChoice(Choice::ContribuicoesAnoCivil).timeout_ms(),
            15_000
        );
    }

    #[test]
    fn generated_scripts_embed_destinations_and_govbr_prefix() {
        let d = destinations();
        let scripts = [
            Script::Observe,
            Script::Click(Target::Shortcut),
            Script::Click(Target::Baixar),
            Script::SearchCnis,
            Script::ClickChoice(Choice::VinculosContribuicoes),
            Script::ClickChoice(Choice::VinculosContribuicoesRemuneracoes),
            Script::ClickChoice(Choice::ContribuicoesAnoCivil),
        ];
        for s in scripts {
            let code = s.code(&d);
            assert!(code.contains("\"https://meu.inss.gov.br\""));
            assert!(code.contains("\"https://sso.acesso.gov.br\""));
            assert!(code.contains("return \"GOVBR:\" + JSON.stringify("));
            assert!(code.contains("classifyOrigin()"));
        }
    }

    fn all_scripts() -> Vec<Script> {
        vec![
            Script::Observe,
            Script::Click(Target::Shortcut),
            Script::Click(Target::Baixar),
            Script::SearchCnis,
            Script::ClickChoice(Choice::VinculosContribuicoes),
            Script::ClickChoice(Choice::VinculosContribuicoesRemuneracoes),
            Script::ClickChoice(Choice::ContribuicoesAnoCivil),
        ]
    }

    #[test]
    fn generated_scripts_include_origin_hardening_and_toctou_guards() {
        assert!(!ORIGIN_FN.contains("URL"));
        assert!(ORIGIN_FN.contains("hostport.includes('@')"));
        assert!(ORIGIN_FN.contains("hostport.includes('\\\\')"));
        assert!(ORIGIN_FN.contains("/^[a-z0-9.-]+(:[0-9]+)?$/i"));

        let d = destinations();

        let observe = Script::Observe.code(&d);
        assert!(observe.contains("page.evaluate((portal) => {"));
        assert!(observe.contains("if (location.origin !== portal) return null;"));
        assert!(observe.contains("}, PORTAL);"));
        assert!(observe.contains("if (!counts) {"));
        assert!(observe.contains("JSON.stringify({ o: \"other\" })"));
        assert!(!observe.contains("c: empty"));

        for s in [
            Script::Click(Target::Shortcut),
            Script::Click(Target::Baixar),
            Script::SearchCnis,
            Script::ClickChoice(Choice::VinculosContribuicoes),
        ] {
            let code = s.code(&d);
            assert!(code.contains("if (location.origin !== portal) return null;"));
            assert!(code.contains("portal: PORTAL"));
            assert!(code.contains(
                "if (!prep || classifyOrigin() !== 'portal') {\n  return \"GOVBR:\" + JSON.stringify({ k: \"origin\" });\n}"
            ));
        }

        let search = Script::SearchCnis.code(&d);
        let try_pos = search.find("try {\n  const loc =").unwrap();
        let fill_pos = search.find("await loc.fill(\"CNIS\");").unwrap();
        let enter_pos = search.find("await loc.press(\"Enter\");").unwrap();
        let finally_pos = search.find("} finally {").unwrap();
        let between = &search[fill_pos..enter_pos];
        assert!(try_pos < fill_pos && enter_pos < finally_pos);
        assert!(between.contains(
            "if (classifyOrigin() !== 'portal') {\n    return \"GOVBR:\" + JSON.stringify({ k: \"origin\" });\n  }"
        ));

        let choice = Script::ClickChoice(Choice::VinculosContribuicoes).code(&d);
        let origin_guard_pos = choice
            .find("if (!prep || classifyOrigin() !== 'portal')")
            .unwrap();
        let net_start_pos = choice.find("await network.start(").unwrap();
        let click_pos = choice.find("await page.locator(").unwrap();
        let choice_finally_pos = choice.find("} finally {").unwrap();
        assert!(origin_guard_pos < net_start_pos);
        assert!(net_start_pos < click_pos);
        assert!(click_pos < choice_finally_pos);
        assert!(choice.contains(
            "ex?.response?.status === 'number' && (ex.response.status < 200 || ex.response.status >= 300)"
        ));
    }

    #[test]
    fn every_page_evaluate_callback_starts_with_origin_guard() {
        const GUARD: &str = "if (location.origin !== portal) return null;";
        let d = destinations();
        for s in all_scripts() {
            let code = s.code(&d);
            let calls: Vec<usize> = code
                .match_indices("page.evaluate(")
                .map(|(i, _)| i)
                .collect();
            assert!(!calls.is_empty(), "{s:?} has no page.evaluate");
            for start in calls {
                let rest = &code[start..];
                let arrow = rest
                    .find("=> {")
                    .unwrap_or_else(|| panic!("{s:?}: evaluate callback without a block body"));
                let header = &rest[..arrow];
                assert!(!header.contains('\n'), "{s:?}: callback header spans lines");
                assert!(
                    header.contains("portal"),
                    "{s:?}: callback does not receive the portal origin"
                );
                let body = rest[arrow + "=> {".len()..].trim_start();
                assert!(
                    body.starts_with(GUARD),
                    "{s:?}: first statement of an evaluate callback is not the origin guard"
                );
            }
            assert!(code.contains("PORTAL"));
        }
    }

    #[test]
    fn download_signal_counts_only_attachment_responses() {
        let d = destinations();
        let code = Script::ClickChoice(Choice::VinculosContribuicoes).code(&d);
        assert!(
            !code.contains("content-type"),
            "a content-type rule would count inline PDFs as downloads"
        );
        assert!(code.contains("name === 'content-disposition' && val.startsWith('attachment')"));
        assert!(code.contains(
            "typeof ex?.response?.status === 'number' && (ex.response.status < 200 || ex.response.status >= 300)"
        ));
    }

    #[test]
    fn trusted_clicks_clean_up_in_finally() {
        let d = destinations();
        for s in [
            Script::Click(Target::Shortcut),
            Script::Click(Target::Baixar),
            Script::SearchCnis,
            Script::ClickChoice(Choice::VinculosContribuicoes),
        ] {
            let code = s.code(&d);
            assert!(
                code.contains("} finally {"),
                "{s:?} must clean up in finally"
            );
        }

        let choice = Script::ClickChoice(Choice::VinculosContribuicoes).code(&d);
        let click_at = choice.find(".click();").expect("choice click");
        let finally_at = choice.find("} finally {").expect("finally block");
        assert!(click_at < finally_at);
        let cleanup = &choice[finally_at..];
        assert!(cleanup.contains("network.stop()"));
        assert!(cleanup.contains("restoreChoiceHooks(token)"));
    }

    #[test]
    fn untrusted_destination_uses_base_uri_indirect_controls_and_inert_js_only() {
        assert!(DOM_HELPERS.contains("new URL(s, document.baseURI).origin"));
        assert!(!DOM_HELPERS.contains("location.href"));
        assert!(DOM_HELPERS.contains("el.closest('button,input')"));
        assert!(DOM_HELPERS.contains("el.control"));
        assert!(DOM_HELPERS.contains("label && label.control"));
        assert!(DOM_HELPERS.contains("ctrl.form"));
        assert!(DOM_HELPERS.contains("form.getAttribute('action') || document.baseURI"));
        assert!(DOM_HELPERS.contains(r"/^javascript:\s*(?:void\s*\(\s*0\s*\)\s*;?|;)\s*$/i"));
        assert!(DOM_HELPERS.contains("isAllowed(link.getAttribute('href'), true)"));
        assert!(DOM_HELPERS.contains("isAllowed(ctrl.getAttribute('formaction'), false)"));
        assert!(
            DOM_HELPERS
                .contains("isAllowed(form.getAttribute('action') || document.baseURI, false)")
        );
    }

    #[test]
    fn parse_observation_accepts_valid_shapes() {
        assert_eq!(
            parse_observation(&json!({"o": "blank"})),
            Some(Observation {
                origin: Origin::Blank,
                counts: Counts::default()
            })
        );
        assert_eq!(
            parse_observation(&json!({"o": "sign_in"})),
            Some(Observation {
                origin: Origin::SignIn,
                counts: Counts::default()
            })
        );
        assert_eq!(
            parse_observation(&json!({"o": "other"})),
            Some(Observation {
                origin: Origin::Other,
                counts: Counts::default()
            })
        );
        assert_eq!(
            parse_observation(&json!({
                "o": "portal",
                "c": {"entrar": 0, "shortcut": 1, "search": 2, "baixar": 0, "vc": 0, "vcr": 99, "ano": 0}
            })),
            Some(Observation {
                origin: Origin::Portal,
                counts: Counts {
                    entrar: 0,
                    shortcut: 1,
                    search: 2,
                    baixar: 0,
                    vc: 0,
                    vcr: 99,
                    ano: 0,
                }
            })
        );
    }

    #[test]
    fn parse_observation_rejects_malformed_extra_keys_and_out_of_range() {
        let valid_c = json!({"entrar": 0, "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0, "ano": 0});
        let bad = [
            json!(null),
            json!("portal"),
            json!({}),
            json!({"o": "unknown"}),
            json!({"o": "blank", "c": valid_c}),
            json!({"o": "sign_in", "extra": 1}),
            json!({"o": "other", "extra": true}),
            json!({"o": "portal"}),
            json!({"o": "portal", "c": valid_c, "extra": 1}),
            json!({"o": "portal", "c": {"entrar": 0, "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0}}),
            json!({"o": "portal", "c": {"entrar": 0, "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0, "ano": 0, "x": 0}}),
            json!({"o": "portal", "c": {"entrar": 100, "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0, "ano": 0}}),
            json!({"o": "portal", "c": {"entrar": -1, "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0, "ano": 0}}),
            json!({"o": "portal", "c": {"entrar": 1.0, "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0, "ano": 0}}),
            json!({"o": "portal", "c": {"entrar": "1", "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0, "ano": 0}}),
            json!({"o": "portal", "c": {"entrar": true, "shortcut": 0, "search": 0, "baixar": 0, "vc": 0, "vcr": 0, "ano": 0}}),
        ];
        for v in bad {
            assert_eq!(parse_observation(&v), None, "should reject {v}");
        }
    }

    #[test]
    fn parse_click_accepts_valid_shapes() {
        assert_eq!(
            parse_click(&json!({"k": "clicked"})),
            Some(ClickOutcome::Clicked { download: false })
        );
        assert_eq!(
            parse_click(&json!({"k": "clicked", "d": true})),
            Some(ClickOutcome::Clicked { download: true })
        );
        assert_eq!(
            parse_click(&json!({"k": "clicked", "d": false})),
            Some(ClickOutcome::Clicked { download: false })
        );
        assert_eq!(
            parse_click(&json!({"k": "not_unique", "n": 0})),
            Some(ClickOutcome::NotUnique(0))
        );
        assert_eq!(
            parse_click(&json!({"k": "not_unique", "n": 99})),
            Some(ClickOutcome::NotUnique(99))
        );
        assert_eq!(
            parse_click(&json!({"k": "origin"})),
            Some(ClickOutcome::WrongOrigin)
        );
        assert_eq!(
            parse_click(&json!({"k": "untrusted_target"})),
            Some(ClickOutcome::UntrustedTarget)
        );
    }

    #[test]
    fn untrusted_target_shape_is_strict() {
        for v in [
            json!({"k": "untrusted_target", "n": 1}),
            json!({"k": "untrusted_target", "d": false}),
            json!({"k": "untrusted_target", "untrusted": true}),
        ] {
            assert_eq!(parse_click(&v), None, "should reject {v}");
        }
    }

    #[test]
    fn untrusted_check_runs_after_origin_guard_and_before_marking_each_click_script() {
        let d = destinations();
        for s in [
            Script::Click(Target::Shortcut),
            Script::Click(Target::Baixar),
            Script::SearchCnis,
            Script::ClickChoice(Choice::VinculosContribuicoes),
            Script::ClickChoice(Choice::VinculosContribuicoesRemuneracoes),
            Script::ClickChoice(Choice::ContribuicoesAnoCivil),
        ] {
            let code = s.code(&d);
            let prep = code
                .find("const prep = await page.evaluate(")
                .expect("marking evaluate");
            let guard = prep
                + code[prep..]
                    .find("if (location.origin !== portal) return null;")
                    .expect("origin guard");
            let check = code
                .find("if (hasUntrustedDestination(")
                .expect("untrusted call site");
            let mark = check
                + code[check..]
                    .find("setAttribute('data-govbr-mcp-target', tok)")
                    .expect("mark");
            assert!(
                prep < guard && guard < check && check < mark,
                "{s:?}: wrong order"
            );
            assert!(
                code.contains("k: \"untrusted_target\""),
                "{s:?} must report untrusted_target"
            );
        }
    }

    #[test]
    fn parse_click_rejects_malformed_extra_keys_and_out_of_range() {
        let bad = [
            json!(null),
            json!({}),
            json!({"k": "other"}),
            json!({"k": "clicked", "d": 1}),
            json!({"k": "clicked", "extra": false}),
            json!({"k": "clicked", "d": true, "extra": 1}),
            json!({"k": "not_unique"}),
            json!({"k": "not_unique", "n": 100}),
            json!({"k": "not_unique", "n": -1}),
            json!({"k": "not_unique", "n": 1.0}),
            json!({"k": "not_unique", "n": "2"}),
            json!({"k": "not_unique", "n": 2, "extra": 1}),
            json!({"k": "origin", "d": false}),
        ];
        for v in bad {
            assert_eq!(parse_click(&v), None, "should reject {v}");
        }
    }
}
