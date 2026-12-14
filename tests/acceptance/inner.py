#!/usr/bin/python3 -I
"""Scenario runner of the govbr-mcp onboarding acceptance. Runs inside the bwrap sandbox as /mnt/acc/inner.py.

Writes <out>/results.jsonl (one record per check, appended as each check ends), <out>/summary.json and <out>/logs/.
Check ids and the expectations behind them are in tests/acceptance/README.md ("Checks"). Everything runs with
HOME=/mnt/w/home; the user's real configuration is never reachable from here.
"""

import sys

sys.dont_write_bytecode = True  # the acceptance dir is read-only in the sandbox: no __pycache__ attempts

import argparse  # noqa: E402
import contextlib  # noqa: E402
import hashlib  # noqa: E402
import json  # noqa: E402
import os  # noqa: E402
import posixpath  # noqa: E402
import re  # noqa: E402
import shutil  # noqa: E402
import subprocess  # noqa: E402
import tarfile  # noqa: E402
import time  # noqa: E402
import tomllib  # noqa: E402
import traceback  # noqa: E402

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib"))
import broadway  # noqa: E402
import synthpdf  # noqa: E402
from mcp import McpError, McpServer, scan  # noqa: E402
from ptyrun import run_pty  # noqa: E402

ACC = os.path.dirname(os.path.abspath(__file__))  # /mnt/acc inside the sandbox
WORK = "/mnt/w"
HOME = f"{WORK}/home"
CODEX_HOME = f"{HOME}/.codex"
ROOT = f"{HOME}/.local/opt/govbr-mcp"
CURRENT = f"{ROOT}/current"
CLAUDE_JSON = f"{HOME}/.claude.json"
CODEX_TOML = f"{CODEX_HOME}/config.toml"
BIN = f"{WORK}/bin"
STATE = f"{WORK}/state"
FAKE_BROWSE_DIR = f"{WORK}/fakebin-browse"
FAKE_ZENITY_DIR = f"{WORK}/fakebin-zenity"

NAME_RE = re.compile(r"^govbr-mcp-([0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?)-x86_64-unknown-linux-gnu\.tar\.gz$")
TARGET = "x86_64-unknown-linux-gnu"
SERVER = "govbr-mcp"
CLIENT_NAME = "govbr"
AUTO_NAME = "govbr-auto"
TOOLS_BASE = {"search_services", "open_service", "guide_cnis"}
TOOL_AUTO = "cnis_automation"
TOOL_PICKER = "cnis_summary"
QUERY = "Quero meu extrato de contribuição do INSS"
LOGIN_URL = "https://meu.inss.gov.br/#/login"
CHOICE_LABELS = ("Vínculos e contribuições", "Vínculos, contribuições e remunerações",
                 "Contribuições por Ano Civil (a partir de 11/2019)")
CHOICE_VC = "vinculos_contribuicoes"
CHOICE_VCR = "vinculos_contribuicoes_remuneracoes"
GUIDE_STEPS = ["login", "search", "select", "download", "done"]
GUIDE_NEXT = {"login": "search", "search": "select", "select": "download", "download": "done"}
# Fake Browse canaries: must never reach the client (G1). Keys are labels, values are the markers.
FAKE_CANARIES = {"fake_title": "CANARY_TITLE_7731", "fake_query": "CANARY_QUERY_7732",
                 "fake_stderr": "CANARY_STDERR_7733"}
# Variables a child may inherit from the sandbox. DISPLAY, WAYLAND_DISPLAY, DBUS_* etc. are never in here.
PASS_VARS = ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR",
             "TMPDIR", "LANG", "USER", "LOGNAME", "DISABLE_TELEMETRY", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
             "DISABLE_AUTOUPDATER", "DISABLE_ERROR_REPORTING", "GOVBR_ACCEPT_CANARY")
HOST_PATH = f"{BIN}:/usr/local/bin:/usr/bin:/bin"   # no browse anywhere on this PATH
BROWSE_PATH = f"{FAKE_BROWSE_DIR}:{HOST_PATH}"
ZENITY_PATH = f"{FAKE_ZENITY_DIR}:{HOST_PATH}"
BROWSE_ZENITY_PATH = f"{FAKE_BROWSE_DIR}:{FAKE_ZENITY_DIR}:{HOST_PATH}"
# The server only takes the dialog path when it sees a desktop variable. In simulated mode no Broadway exists, so
# the server gets this value for the fake zenity (which never draws); the unavailable and no_desktop journeys omit it.
SIM_DISPLAY = {"BROADWAY_DISPLAY": ":7"}
PROCESS_NAMES = {"govbr-mcp", "zenity", "gtk4-broadwayd", "broadwayd", "dbus-daemon", "browse"}
# Checks in these groups start processes (installer, clients, servers, Broadway); they need MIN_LONG_BUDGET_S left.
LONG_GROUPS = "BCDEF"
MIN_LONG_BUDGET_S = 30
FAKE_INCOMPAT = "fake Browse não reconhece scripts desta versão do servidor: atualizar fakes/browse"


class Fail(Exception):
    """A failed expectation. The message holds only our own words, ids, counts and statuses, never server text."""


class BudgetExhausted(Exception):
    """The time budget ran out before a check could start. The run stops; run.sh reports it as infrastructure."""


class Skip(Exception):
    """A check that does not apply in this run; the message says why."""


def expect(cond, msg):
    if not cond:
        raise Fail(msg)


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_text(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            return fh.read()
    except OSError:
        return ""


def readlink_or_none(path):
    return os.readlink(path) if os.path.islink(path) else None


def tree_digest(root):
    """path -> digest for every entry under root (dirs, files, links). Used to prove a command wrote nothing."""
    out = {}
    for dirpath, dirnames, filenames in os.walk(root):
        for name in dirnames + filenames:
            full = os.path.join(dirpath, name)
            if os.path.islink(full):
                out[full] = "link:" + os.readlink(full)
            elif os.path.isdir(full):
                out[full] = "dir"
            else:
                out[full] = sha256_file(full)
    return out


def fresh_state(name):
    path = os.path.join(STATE, name)
    shutil.rmtree(path, ignore_errors=True)
    os.makedirs(path)
    return path


def portal_set(state, **fields):
    """Update $PILOT_STATE/portal.json (the fake Browse portal model). Created on first use."""
    path = os.path.join(state, "portal.json")
    try:
        with open(path, encoding="utf-8") as fh:
            portal = json.load(fh)
    except (OSError, ValueError):
        portal = {"auth": False, "dl": "observed", "page": None, "clicks": {}}
    portal.update(fields)
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(portal, fh)


def read_jsonl(path):
    records = []
    for line in read_text(path).splitlines():
        if line.strip():
            try:
                records.append(json.loads(line))
            except ValueError:
                records.append({"kind": "unparsed"})
    return records


def fake_events(state):
    return read_jsonl(os.path.join(state, "fake-browse.jsonl"))


def count_events(events, kind, **match):
    return sum(1 for e in events if e.get("kind") == kind and all(e.get(k) == v for k, v in match.items()))


def unknown_scripts_seen():
    """True when any fake Browse state dir logged a script it does not recognise (the fake is out of date)."""
    if not os.path.isdir(STATE):
        return False
    return any(count_events(fake_events(os.path.join(STATE, d)), "unknown_script")
               for d in os.listdir(STATE) if os.path.isdir(os.path.join(STATE, d)))


def write_json(path, obj):
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(obj, fh, indent=1, ensure_ascii=False)
        fh.write("\n")


def zenity_write(zdir, question, file_answer):
    os.makedirs(zdir, exist_ok=True)
    with open(os.path.join(zdir, "directive.json"), "w", encoding="utf-8") as fh:
        json.dump({"question": question, "file": file_answer}, fh)


def zenity_calls(zdir):
    return read_jsonl(os.path.join(zdir, "zenity.jsonl"))


def data_of(result):
    """Structured data of a tools/call result: structuredContent, else the JSON in the first text item."""
    if not isinstance(result, dict):
        return None
    if "structuredContent" in result:
        return result["structuredContent"]
    for item in result.get("content") or []:
        if isinstance(item, dict) and item.get("type") == "text":
            try:
                return json.loads(item.get("text", ""))
            except ValueError:
                return None
    return None


def tool(srv, name, args, timeout=60):
    """Call a tool that must answer with an object (not an error)."""
    try:
        res = srv.call_tool(name, args, timeout=timeout)
    except McpError as exc:
        raise Fail(f"{name}: sem resposta do servidor ({exc})") from None
    expect(not res["is_error"], f"{name}: o servidor devolveu erro")
    expect(isinstance(res["data"], dict), f"{name}: resposta sem dados estruturados")
    return res["data"]


def auto(srv, args, timeout=60):
    return tool(srv, TOOL_AUTO, args, timeout)


def expect_status(data, status, acted, what):
    expect(data.get("status") == status, f"{what}: status esperado {status}, obtido {data.get('status')}")
    if acted is not None:
        expect(data.get("acted") is acted, f"{what}: acted esperado {acted}")


def response_data(resp, what):
    """Data of a raw response from wait_response (None = timeout)."""
    expect(resp is not None, f"{what}: sem resposta dentro do prazo")
    expect("error" not in resp, f"{what}: erro JSON-RPC do servidor")
    data = data_of(resp.get("result"))
    expect(isinstance(data, dict), f"{what}: resposta sem dados estruturados")
    return data


class Runner:
    def __init__(self, args):
        self.args = args
        self.out = args.out
        self.logs = os.path.join(args.out, "logs")
        self.results_path = os.path.join(args.out, "results.jsonl")
        self.deadline = time.monotonic() + args.budget
        self.clients = set() if args.clients == "none" else {
            c for c in args.clients.split(",") if c in ("claude", "codex")}
        self.records = []
        self.mode = "n/a"
        self.ctx = {}
        self.servers = []
        self.pty_logs = []
        self.captured = []  # stdout+stderr of every non-PTY child (G1 scans them)
        self.versions = {}
        self.dialog_mode, self.dialog_reason = "simulated", ""
        self.pdftotext = False
        m = NAME_RE.match(os.path.basename(args.archive))
        self.version = m.group(1) if m else None
        self.prev_version = None
        if args.previous:
            pm = NAME_RE.match(os.path.basename(args.previous))
            self.prev_version = pm.group(1) if pm else None
        self.pkg_top = f"{WORK}/pkg/govbr-mcp-{self.version}-{TARGET}"
        self.script = f"{self.pkg_top}/scripts/install.sh"
        self.prev_top = f"{WORK}/pkg-prev/govbr-mcp-{self.prev_version}-{TARGET}"
        self.prev_script = f"{self.prev_top}/scripts/install.sh"
        self.arch_path = f"{WORK}/in/{os.path.basename(args.archive)}"
        self.prev_path = (f"{WORK}/in/previous/{os.path.basename(args.previous)}" if args.previous else None)

    # -- environment and processes ------------------------------------------------------------------------------

    def env(self, path, extra=None):
        env = {k: os.environ[k] for k in PASS_VARS if k in os.environ}
        env["PATH"] = path
        env.update(extra or {})
        return env

    def install_env(self, path=HOST_PATH, extra=None):
        os.makedirs(CODEX_HOME, exist_ok=True)
        merged = {"CODEX_HOME": CODEX_HOME}
        merged.update(extra or {})
        return self.env(path, merged)

    def run(self, argv, env, timeout=60, cwd=WORK):
        """Non-PTY child with no stdin. Returns (rc, stdout, stderr); the output is also kept for the G1 leak scan."""
        try:
            proc = subprocess.run(argv, env=env, cwd=cwd, stdin=subprocess.DEVNULL, capture_output=True,
                                  text=True, encoding="utf-8", errors="replace", timeout=timeout)
        except subprocess.TimeoutExpired:
            raise Fail(f"tempo esgotado ({timeout} s): {os.path.basename(argv[0])}") from None
        self.captured.append(proc.stdout + "\n" + proc.stderr)
        return proc.returncode, proc.stdout, proc.stderr

    def installer(self, *args, script=None, path=HOST_PATH, timeout=120, extra=None):
        return self.run(["/usr/bin/bash", script or self.script, *args], self.install_env(path, extra), timeout)

    def pty(self, check, argv, env, timeout=120):
        log = os.path.join(self.logs, f"{check}.pty.txt")
        self.pty_logs.append(log)
        return run_pty(argv, env, cwd=WORK, timeout=timeout, log_path=log)

    @contextlib.contextmanager
    def serve(self, name, argv, env):
        """One MCP server process for one check. Always closed, even when the check fails."""
        srv = McpServer(argv, env, self.logs, name, cwd=WORK)
        self.servers.append(srv)
        srv.start()
        try:
            yield srv
        finally:
            srv.close(timeout=10)

    @contextlib.contextmanager
    def broadway_session(self, name):
        """One private Broadway per check (real dialog mode only). stop() must leave no process behind."""
        if self.dialog_mode == "unavailable":
            raise Fail(f"diálogo real indisponível: {self.dialog_reason}")
        if self.dialog_mode != "real":
            yield None
            return
        bw = broadway.Broadway(os.path.join(WORK, "xdg", "runtime", f"bw-{name}"), self.logs, display_num=7)
        try:
            bw.start(timeout=20)
            yield bw
        finally:
            leftover = bw.stop()
        expect(not leftover, f"Broadway deixou {len(leftover)} processo(s) vivo(s)")

    def print_cfg(self, flags=(), name=CLIENT_NAME):
        """(command, args) of the entry `install.sh client print` generates."""
        rc, out, _ = self.installer("client", "print", "--name", name, *flags)
        expect(rc == 0, f"client print {' '.join(flags)} falhou (rc {rc})")
        try:
            entry = json.loads(out)["mcpServers"][name]
        except (ValueError, KeyError, TypeError):
            raise Fail("client print não gerou JSON com mcpServers") from None
        return entry["command"], list(entry.get("args", []))

    def has(self, name):
        return name in self.clients and os.path.exists(os.path.join(BIN, name))

    # -- check bookkeeping ------------------------------------------------------------------------------------------

    def check(self, cid, fn):
        self.mode = "n/a"
        started = time.monotonic()
        remaining = self.deadline - started
        if remaining <= 0 or (cid[0] in LONG_GROUPS and remaining < MIN_LONG_BUDGET_S):
            raise BudgetExhausted(cid)  # this and later ids stay without a record: run.sh lists them as not run
        else:
            try:
                detail = fn() or ""
                status = "pass"
            except Skip as exc:
                status, detail = "skip", str(exc)
            except Fail as exc:
                status, detail = "fail", str(exc)
            except Exception as exc:  # a crash fails this check only; the runner goes on
                status, detail = "fail", f"exceção {type(exc).__name__}"
                try:
                    with open(os.path.join(self.logs, f"{cid}.exc.txt"), "w", encoding="utf-8") as fh:
                        fh.write(traceback.format_exc())
                except OSError:
                    pass  # the record below still says what failed
        mode = "n/a" if status == "skip" else self.mode
        rec = {"id": cid, "status": status, "mode": mode,
               "detail": " ".join(str(detail).split())[:300],
               "ms": int((time.monotonic() - started) * 1000)}
        self.records.append(rec)
        self.append_result(rec)

    def append_result(self, rec):
        """One retry; a second failure propagates (OSError), so main() marks the run incomplete."""
        line = json.dumps(rec, ensure_ascii=False) + "\n"
        try:
            with open(self.results_path, "a", encoding="utf-8") as fh:
                fh.write(line)
        except OSError:
            with open(self.results_path, "a", encoding="utf-8") as fh:
                fh.write(line)

    def counts(self):
        counts = {"pass": 0, "fail": 0, "skip": 0}
        for rec in self.records:
            counts[rec["status"]] += 1
        return counts

    def write_summary(self, completed, error):
        counts = self.counts()
        summary = {
            "version": self.version,
            "completed": completed,
            "error": error,
            "pass": counts["pass"], "fail": counts["fail"], "skip": counts["skip"],
            "simulated": sorted(r["id"] for r in self.records if r["mode"] == "simulated"),
            "versions": self.versions,
            "display": {"requested": self.args.display, "resolved": self.dialog_mode,
                        "reason": self.dialog_reason, "pdftotext": self.pdftotext},
            "previous": self.prev_version,
        }
        write_json(os.path.join(self.out, "summary.json"), summary)

    def collect_state_logs(self):
        """Copy each fake state dir's *.jsonl event logs to logs/state/<check>/ (portal files are not copied)."""
        if not os.path.isdir(STATE):
            return
        for name in sorted(os.listdir(STATE)):
            src = os.path.join(STATE, name)
            if not os.path.isdir(src):
                continue
            for dirpath, _, files in os.walk(src):
                for fname in files:
                    if fname.endswith(".jsonl"):
                        dest = os.path.join(self.logs, "state", name)
                        os.makedirs(dest, exist_ok=True)
                        shutil.copyfile(os.path.join(dirpath, fname), os.path.join(dest, fname))

    def finish(self, completed, error):
        """Always runs: logs first (they are evidence even after a crash), then summary.json."""
        try:
            self.collect_state_logs()
        except OSError:
            pass
        self.write_summary(completed, error)

    # -- setup -----------------------------------------------------------------------------------------------------

    def setup(self):
        os.makedirs(CODEX_HOME, exist_ok=True)  # before any HOME snapshot, so dry-runs compare like with like
        for dirpath, src in ((FAKE_BROWSE_DIR, f"{ACC}/fakes/browse"), (FAKE_ZENITY_DIR, f"{ACC}/fakes/zenity")):
            os.makedirs(dirpath, exist_ok=True)
            link = os.path.join(dirpath, os.path.basename(src))
            if not os.path.islink(link):
                os.symlink(src, link)
        self.resolve_display()
        for name in ("claude", "codex"):
            if not self.has(name):
                continue
            rc, out, _ = self.run([os.path.join(BIN, name), "--version"], self.env(HOST_PATH), timeout=60)
            if rc == 0 and out.strip():
                self.versions[name] = out.strip().splitlines()[0].strip()[:80]

    def resolve_display(self):
        """Dialog mode depends on Broadway and zenity only. pdftotext is a separate capability (F1 alone needs it)."""
        self.pdftotext = shutil.which("pdftotext") is not None
        req = self.args.display
        if req == "simulated":
            self.dialog_mode, self.dialog_reason = "simulated", "pedido --display simulated"
            return
        info = broadway.available()
        if info["ok"]:
            self.dialog_mode, self.dialog_reason = "real", "Broadway privado e zenity reais"
        else:
            self.dialog_mode = "unavailable" if req == "broadway" else "simulated"
            self.dialog_reason = info["reason"]

    def real_dialog(self):
        return self.dialog_mode == "real"

    # -- A: archive -------------------------------------------------------------------------------------------------

    def a1_checksum_inside(self):
        pairs = [(self.arch_path, self.args.sha256)]
        if self.prev_path:
            pairs.append((self.prev_path, self.args.previous_sha256))
        for archive, shafile in pairs:
            rc, out, _ = self.run(["sha256sum", "-c", os.path.basename(shafile)], self.env(HOST_PATH),
                                  cwd=os.path.dirname(shafile))
            expect(rc == 0 and out.rstrip().endswith(": OK"),
                   f"sha256sum -c falhou para {os.path.basename(archive)} (rc {rc})")
        return f"sha256 confere para o pacote{' e para o anterior' if self.prev_path else ''}"

    @staticmethod
    def inside(path, top):
        """True when a normalised archive path is the top dir or below it."""
        return path == top or path.startswith(top + "/")

    def list_members(self, archive, top):
        """Read-only listing with tarfile (no extraction). Rejects absolute or '..' names, names outside top, and
        link members whose target is absolute, has '..', or leaves top. Returns the member names."""
        try:
            with tarfile.open(archive, "r:gz") as tf:
                members = tf.getmembers()
        except (tarfile.TarError, OSError) as exc:
            raise Fail(f"pacote ilegível para listagem ({type(exc).__name__})") from None
        links = 0
        for m in members:
            name = m.name
            expect(not name.startswith("/") and ".." not in name.split("/"),
                   "entrada com caminho absoluto ou '..' no pacote")
            expect(self.inside(name.rstrip("/"), top), "entrada fora da pasta de topo do pacote")
            if m.issym() or m.islnk():
                links += 1
                target = m.linkname
                expect(not target.startswith("/") and ".." not in target.split("/"),
                       "link com alvo absoluto ou '..' no pacote")
                if m.issym():  # relative to the link's own directory
                    resolved = posixpath.normpath(posixpath.join(posixpath.dirname(name), target))
                else:  # hard links name another archive member
                    resolved = posixpath.normpath(target)
                expect(self.inside(resolved, top), "link aponta para fora da pasta de topo do pacote")
        return [m.name for m in members], links

    def a2_members(self):
        top = f"govbr-mcp-{self.version}-{TARGET}"
        names, links = self.list_members(self.arch_path, top)
        expect(f"{top}/govbr-mcp" in names, "pacote sem o binário govbr-mcp")
        expect(f"{top}/scripts/install.sh" in names, "pacote sem scripts/install.sh")
        dest = f"{WORK}/pkg"
        os.makedirs(dest, exist_ok=True)
        rc, _, _ = self.run(["tar", "-xzf", self.arch_path, "-C", dest, "--no-same-owner"], self.env(HOST_PATH))
        expect(rc == 0 and os.path.isfile(self.script), "extração do pacote falhou")
        detail = (f"{len(names)} entradas sob {top}; binário e install.sh presentes; sem caminho absoluto ou '..'; "
                  f"{links} links confinados ao topo")
        if self.prev_path:
            prev_names, _ = self.list_members(self.prev_path, f"govbr-mcp-{self.prev_version}-{TARGET}")
            os.makedirs(f"{WORK}/pkg-prev", exist_ok=True)
            rc, _, _ = self.run(["tar", "-xzf", self.prev_path, "-C", f"{WORK}/pkg-prev", "--no-same-owner"],
                                self.env(HOST_PATH))
            expect(rc == 0, "extração do pacote anterior falhou")
            has_inst = os.path.isfile(self.prev_script)
            detail += (f"; anterior: {len(prev_names)} entradas, "
                       f"{'com' if has_inst else 'SEM'} scripts/install.sh")
        return detail

    # -- B: install ------------------------------------------------------------------------------------------------

    def b0_install_previous(self):
        if not self.prev_path:
            raise Skip("sem --previous")
        # Older packages (rc.3 and earlier) do not ship scripts/install.sh; then the candidate's installer, which a
        # user upgrading would also have, installs the older archive.
        own = os.path.isfile(self.prev_script)
        script = self.prev_script if own else self.script
        res = self.pty("B0.install_previous", ["/usr/bin/bash", script, "install", self.prev_path],
                       self.install_env(), timeout=120)
        expect(res["rc"] == 0, f"instalação do anterior falhou (rc {res['rc']})")
        expect("Instalado" in res["output"], "instalação do anterior sem a linha 'Instalado'")
        expect(readlink_or_none(CURRENT) == self.prev_version, "current não aponta para o anterior")
        self.ctx["prev_installed"] = True
        how = "pelo próprio instalador" if own else "pelo instalador do candidato (o anterior não empacota install.sh)"
        return f"anterior {self.prev_version} instalado {how}"

    def b1_install_pty(self):
        expect(os.path.isfile(self.script), "instalador não extraído (A2)")
        res = self.pty("B1.install_pty", ["/usr/bin/bash", self.script, "install", self.arch_path],
                       self.install_env(), timeout=120)
        out = res["output"]
        expect(res["rc"] == 0, f"install falhou (rc {res['rc']})")
        expect(res["isatty"], "o instalador não viu um terminal (PTY)")
        expect("Instalado" in out, "saída sem 'Instalado'")
        expect("Nenhuma configuração de cliente foi alterada" in out, "saída sem a frase de clientes intocados")
        expect(readlink_or_none(CURRENT) == self.version, "current não aponta para a versão candidata")
        expect(sha256_file(f"{CURRENT}/{SERVER}") == sha256_file(f"{self.pkg_top}/{SERVER}"),
               "binário instalado difere do membro do pacote")
        self.ctx["installed_sha"] = sha256_file(f"{CURRENT}/{SERVER}")
        return f"instalado em current -> {self.version}; sha256 do binário confere com o pacote"

    def b2_doctor_pty(self):
        expect(shutil.which("browse", path=HOST_PATH) is None, "browse encontrado no PATH do teste")
        res = self.pty("B2.doctor_pty", ["/usr/bin/bash", self.script, "doctor"], self.install_env(), timeout=60)
        out = res["output"]
        must = ["ok      arquitetura", "ok      glibc", f"responde ao initialize (versão {self.version})",
                "ausente browse"]
        for line in must:
            expect(line in out, f"doctor sem a linha esperada: {line}")
        expect(res["rc"] == 0, f"doctor saiu com rc {res['rc']}; esperado 0 (só opcionais ausentes)")
        expect(res["isatty"], "doctor sem PTY")
        return "doctor rc 0; arquitetura, glibc, initialize e browse ausente como esperado"

    def b3_repeat_install(self):
        before = sha256_file(f"{CURRENT}/{SERVER}")
        res = self.pty("B3.repeat_install", ["/usr/bin/bash", self.script, "install", self.arch_path],
                       self.install_env(), timeout=120)
        expect(res["rc"] == 0, f"reinstalação falhou (rc {res['rc']})")
        expect("já instalada (binário idêntico)" in res["output"], "reinstalação sem 'já instalada'")
        expect(sha256_file(f"{CURRENT}/{SERVER}") == before, "binário mudou na reinstalação")
        return "rc 0; 'já instalada (binário idêntico)'; binário inalterado"

    # -- C: client configuration ----------------------------------------------------------------------------------

    def c1_client_print(self):
        cmd, args = self.print_cfg()
        expect(cmd == f"{CURRENT}/{SERVER}", "client print: command diferente do caminho estável")
        expect(args == [], "client print: args não vazios")
        self.ctx["print_cfg"] = (cmd, args)
        cmd2, args2 = self.print_cfg(["--automate-cnis", "--pick-cnis"])
        expect(cmd2 == cmd and set(args2) == {"--pick-cnis", "--automate-cnis"} and len(args2) == 2,
               "client print com flags: args diferentes do esperado")
        return f"command estável; args [] ; flags com ordem {args2}"

    def c2_claude_register(self):
        if not self.has("claude"):
            raise Skip("claude ausente em /mnt/w/bin ou fora de --clients")
        self.mode = "real"
        before = tree_digest(HOME)
        rc, out, _ = self.installer("client", "claude", "--dry-run")
        expect(rc == 0, f"--dry-run falhou (rc {rc})")
        expect(tree_digest(HOME) == before, "--dry-run alterou arquivos sob HOME")
        rc, out, err = self.installer("client", "claude")
        expect(rc == 0 and "Registrado em claude" in out, f"client claude falhou (rc {rc})")
        entry = json.loads(read_text(CLAUDE_JSON))["mcpServers"][CLIENT_NAME]
        expect(entry.get("command") == f"{CURRENT}/{SERVER}", "claude: command de govbr diferente do caminho estável")
        expect(entry.get("args") == [], "claude: args de govbr não vazios")
        rc, _, _ = self.run([os.path.join(BIN, "claude"), "mcp", "get", CLIENT_NAME], self.install_env())
        expect(rc == 0, f"claude mcp get falhou (rc {rc})")
        self.ctx["claude_cfg"] = (entry["command"], entry["args"])
        self.ctx["claude_entry"] = entry
        self.ctx["c2_ok"] = True
        return "dry-run sem escrita; registrado em claude; mcp get rc 0"

    def c3_claude_no_replace(self):
        if not self.has("claude"):
            raise Skip("claude ausente em /mnt/w/bin ou fora de --clients")
        self.mode = "real"
        expect("claude_entry" in self.ctx, "C2 não registrou govbr no claude")
        rc, out, err = self.installer("client", "claude")
        expect(rc != 0, "segundo client claude sem --replace não falhou")
        expect("já existe" in out + err, "mensagem 'já existe' ausente")
        entry = json.loads(read_text(CLAUDE_JSON))["mcpServers"][CLIENT_NAME]
        expect(entry == self.ctx["claude_entry"], "entrada do claude mudou sem --replace")
        return f"rc {rc}; 'já existe'; entrada inalterada"

    def c4_codex_register(self):
        if not self.has("codex"):
            raise Skip("codex ausente em /mnt/w/bin ou fora de --clients")
        self.mode = "real"
        before = tree_digest(HOME)
        rc, out, _ = self.installer("client", "codex", "--dry-run")
        expect(rc == 0 and tree_digest(HOME) == before, "--dry-run do codex alterou HOME ou falhou")
        rc, out, err = self.installer("client", "codex")
        expect(rc == 0 and "Registrado em codex" in out, f"client codex falhou (rc {rc})")
        cfg = tomllib.loads(read_text(CODEX_TOML))
        entry = cfg["mcp_servers"][CLIENT_NAME]
        expect(entry.get("command") == f"{CURRENT}/{SERVER}", "codex: command de govbr diferente do caminho estável")
        expect(entry.get("args", []) == [], "codex: args de govbr não vazios")
        rc, _, _ = self.run([os.path.join(BIN, "codex"), "mcp", "get", CLIENT_NAME], self.install_env())
        expect(rc == 0, f"codex mcp get falhou (rc {rc})")
        self.ctx["codex_cfg"] = (entry["command"], list(entry.get("args", [])))
        self.ctx["c4_ok"] = True
        return "dry-run sem escrita; registrado em codex; mcp get rc 0"

    def c5_codex_no_replace(self):
        if not self.has("codex"):
            raise Skip("codex ausente em /mnt/w/bin ou fora de --clients")
        self.mode = "real"
        expect("c4_ok" in self.ctx, "C4 não registrou govbr no codex")
        text = read_text(CODEX_TOML)
        match = re.search(r"^\[mcp_servers\.govbr\][ \t]*$", text, re.M)
        expect(match is not None, "tabela [mcp_servers.govbr] ausente no config do codex")
        edited = text[:match.end()] + "\ntool_timeout_sec = 180" + text[match.end():]
        tomllib.loads(edited)
        with open(CODEX_TOML, "w", encoding="utf-8") as fh:
            fh.write(edited)
        before = read_text(CODEX_TOML)
        rc, out, err = self.installer("client", "codex")
        expect(rc != 0, "segundo client codex sem --replace não falhou")
        expect("já existe" in out + err, "mensagem 'já existe' ausente")
        expect(read_text(CODEX_TOML) == before, "config do codex mudou sem --replace")
        return f"rc {rc}; 'já existe'; arquivo byte a byte igual (com tool_timeout_sec manual)"

    # -- D: launching the generated configuration ----------------------------------------------------------------

    def default_launch(self):
        if "claude_cfg" in self.ctx:
            return "claude", self.ctx["claude_cfg"]
        if "codex_cfg" in self.ctx:
            return "codex", self.ctx["codex_cfg"]
        return "client print", self.print_cfg()

    def d1_guided_cnis(self):
        source, (cmd, args) = self.default_launch()
        self.mode = "real"  # the real server, no simulated dependency (whatever config it was launched from)
        with self.serve("D1-guided", [cmd, *args], self.env(HOST_PATH)) as srv:
            info = srv.initialize(timeout=20)
            server_info = info.get("serverInfo", {})
            expect(server_info.get("name") == SERVER, "serverInfo.name diferente de govbr-mcp")
            expect(server_info.get("version") == self.version, "serverInfo.version diferente da versão do pacote")
            expect(set(srv.list_tools(timeout=15)) == TOOLS_BASE, "tools/list diferente de search, open e guide")
            found = tool(srv, "search_services", {"query": QUERY}, timeout=30)
            services = found.get("services") or []
            expect(len(services) == 1 and services[0].get("id") == "cnis", "busca não retornou exatamente 'cnis'")
            guide = {}
            for step in GUIDE_STEPS:
                data = tool(srv, "guide_cnis", {"step": step}, timeout=30)
                expect(data.get("step") == step, f"guide_cnis: etapa {step} devolveu outra etapa")
                expect(isinstance(data.get("instruction"), str) and data["instruction"].strip(),
                       f"guide_cnis {step}: instrução vazia")
                guide[step] = data
            for step, nxt in GUIDE_NEXT.items():
                expect(guide[step].get("next_step") == nxt, f"next_step de {step} diferente de {nxt}")
            expect("next_step" not in guide["done"], "done ainda aponta para próxima etapa")
            for step in GUIDE_STEPS:
                expect(guide[step].get("manual_completion") is (step == "done"),
                       f"manual_completion inesperado na etapa {step}")
            expect(LOGIN_URL in json.dumps(guide["login"], ensure_ascii=False), "login sem a URL do Meu INSS")
            selection = json.dumps(guide["select"], ensure_ascii=False)
            for label in CHOICE_LABELS:
                expect(label in selection, "select sem um dos três rótulos de opção")
            opened = tool(srv, "open_service", {"id": "cnis"})
            expect(opened.get("opened") is False, "open_service abriu sem --browse")
            expect(opened.get("url") == services[0].get("url"), "link de open_service diferente da busca")
            expect(str(opened.get("url", "")).startswith("https://www.gov.br/"), "link oficial não é gov.br")
            started = time.monotonic()
            rc = srv.close(timeout=10)
            elapsed = time.monotonic() - started
        expect(rc == 0, f"servidor saiu com rc {rc} após fechar stdin")
        expect(elapsed <= 10, "servidor demorou mais de 10 s para sair")
        expect(srv.stderr_bytes() == 0, "stderr do servidor não está vazio")
        self.ctx["d1_ok"] = True
        return f"config do {source}; 3 tools; busca -> cnis; 5 etapas; link oficial sem abrir; rc 0"

    def d2_codex_config_launch(self):
        if not ("c2_ok" in self.ctx and "c4_ok" in self.ctx):
            raise Skip("requer C2 e C4 aprovados")
        cmd, args = self.ctx["codex_cfg"]
        self.mode = "real"
        with self.serve("D2-codex", [cmd, *args], self.env(HOST_PATH)) as srv:
            info = srv.initialize(timeout=20)
            expect(info.get("serverInfo", {}).get("version") == self.version, "versão diferente na config do codex")
            expect(set(srv.list_tools(timeout=15)) == TOOLS_BASE, "tools/list da config do codex diferente")
            rc = srv.close(timeout=10)  # closing stdin is the normal end of a session
        expect(rc == 0, f"servidor da config do codex saiu com rc {rc} após fechar stdin")
        expect(srv.stderr_bytes() == 0, "stderr do servidor da config do codex não está vazio")
        return "config do codex: initialize e tools/list corretos; rc 0 após fechar stdin; stderr vazio"

    # -- E: browser automation --------------------------------------------------------------------------------------

    def e1_browse_missing(self):
        self.mode = "real"  # real server; browse is absent, so nothing is simulated
        expect(shutil.which("browse", path=HOST_PATH) is None, "browse encontrado no PATH do teste")
        cmd, args = self.print_cfg(["--browse", "--automate-cnis"])
        with self.serve("E1-nobrowse", [cmd, *args], self.env(HOST_PATH)) as srv:
            srv.initialize(timeout=20)
            opened = tool(srv, "open_service", {"id": "cnis"})
            expect(opened.get("opened") is False, "open_service abriu sem browse")
            expect(isinstance(opened.get("url"), str) and opened["url"], "open_service sem link oficial")
            started = tool(srv, TOOL_AUTO, {"action": "start"})
            expect_status(started, "browser_unavailable", False, "start sem browse")
            guide = tool(srv, "guide_cnis", {"step": "login"})
            expect(isinstance(guide.get("instruction"), str) and guide["instruction"], "guia manual sem instrução")
        return "open_service sem abrir + link; start -> browser_unavailable (acted false); guia manual funciona"

    def e2_fake_browse(self):
        self.mode = "simulated"
        state = fresh_state("E2")
        path = BROWSE_PATH
        if self.has("codex"):
            rc, out, err = self.installer("client", "codex", "--automate-cnis", "--name", AUTO_NAME, path=path)
            expect(rc == 0 and "Registrado em codex" in out, f"registro do govbr-auto no codex falhou (rc {rc})")
            cfg = tomllib.loads(read_text(CODEX_TOML))["mcp_servers"][AUTO_NAME]
            cmd, args, source = cfg["command"], list(cfg.get("args", [])), "codex"
            self.ctx["auto_registered"] = True
        else:
            cmd, args = self.print_cfg(["--automate-cnis"], name=AUTO_NAME)
            source = "client print"
        env = self.env(path, {"PILOT_STATE": state})
        portal_set(state, auth=False)
        with self.serve("E2-journey", [cmd, *args], env) as srv:
            srv.initialize(timeout=20)
            expect_status(auto(srv, {"action": "start"}), "sign_in_required", True, "start")
            expect_status(auto(srv, {"action": "status"}), "sign_in_required", False, "status")
            portal_set(state, auth=True)  # the person signs in
            expect_status(auto(srv, {"action": "resume"}), "choice_required", None, "resume")
            expect_status(auto(srv, {"action": "download", "choice": CHOICE_VC}), "download_observed", True,
                          "download vc")
            expect_status(auto(srv, {"action": "download", "choice": CHOICE_VC}), "download_already_requested",
                          False, "download vc repetido")
            expect_status(auto(srv, {"action": "stop"}), "stopped", True, "stop")
            expect_status(auto(srv, {"action": "stop"}), "stopped", False, "stop repetido")
        events = fake_events(state)
        expect(count_events(events, "unknown_script") == 0, FAKE_INCOMPAT)
        expect(count_events(events, "choice_click", key="vc") == 1, "clique na opção vc diferente de 1")
        expect(count_events(events, "tabs_new") >= 1, "fake não registrou abertura de aba")
        # --browse handoff: the official link is opened through the fake, and the fake logs the URL.
        cmd2, args2 = self.print_cfg(["--browse", "--automate-cnis"])
        state2 = fresh_state("E2-browse")
        with self.serve("E2-browse", [cmd2, *args2], self.env(path, {"PILOT_STATE": state2})) as srv:
            srv.initialize(timeout=20)
            opened = tool(srv, "open_service", {"id": "cnis"})
            expect(opened.get("opened") is True, "open_service com --browse não abriu")
            url = opened.get("url")
        tabs = [e for e in fake_events(state2) if e.get("kind") == "tabs_new"]
        expect(any(e.get("url") == url for e in tabs), "fake não registrou abertura do link oficial")
        return (f"config do {source}; start sign_in, resume choice, vc observado, repetição bloqueada, "
                "stop duas vezes; 0 scripts desconhecidos; --browse abre o link oficial (browse falso)")

    def cnis_to_choices(self, srv, state):
        expect_status(auto(srv, {"action": "start"}), "sign_in_required", True, "start")
        portal_set(state, auth=True)
        expect_status(auto(srv, {"action": "resume"}), "choice_required", None, "resume")

    def salary_journey(self, name, bw, plan):
        """plan: skip (no salary_confirmed), refuse, accept, or unavailable (no display). Fresh server each time."""
        state = fresh_state(name)
        zdir = os.path.join(state, "zenity")
        sim = self.dialog_mode == "simulated"
        extra = {"PILOT_STATE": state}
        if sim:
            zenity_write(zdir, "yes" if plan == "accept" else "no", "cancel")
            extra["FAKE_ZENITY_STATE"] = zdir
            if plan != "unavailable":
                extra.update(SIM_DISPLAY)
            path = BROWSE_ZENITY_PATH
        else:
            path = BROWSE_PATH
        if bw is not None and plan != "unavailable":
            extra.update(bw.env())
        cmd, args = self.print_cfg(["--automate-cnis"])
        portal_set(state, auth=False)
        dialogs_real = 0
        answered_at = None
        with self.serve(name, [cmd, *args], self.env(path, extra)) as srv:
            srv.initialize(timeout=20)
            self.cnis_to_choices(srv, state)
            download = {"action": "download", "choice": CHOICE_VCR}
            if plan == "skip":
                expect_status(auto(srv, download), "salary_confirmation_required", None, "download sem confirmação")
            else:
                download["salary_confirmed"] = True
                rid = srv.call_tool_async(TOOL_AUTO, download)
                if bw is not None and plan in ("refuse", "accept"):
                    seen = bw.escape(timeout=30) if plan == "refuse" else bw.accept_question(timeout=30)
                    expect(seen, "diálogo de confirmação não apareceu ou não fechou")
                    dialogs_real += 1
                    answered_at = bw.last_press_ts  # the key that closed the dialog was sent at this instant
                elif bw is not None:
                    expect(not bw.wait_window(timeout=3), "diálogo apareceu sem ambiente gráfico")
                data = response_data(srv.wait_response(rid, 60), f"download {plan}")
                if plan == "unavailable":
                    expect_status(data, "salary_consent_unavailable", None, "sem display")
                elif plan == "refuse":
                    expect_status(data, "salary_consent_declined", False, "recusa do dialogo")
                else:
                    expect_status(data, "download_observed", True, "aceite do diálogo")
            if bw is not None and plan in ("refuse", "accept"):
                expect(not bw.wait_window(timeout=2), "diálogo ainda aberto após a resposta")
        events = fake_events(state)
        # A click on vcr counts whether it landed on the choices page or was refused as misplaced (unexpected_click).
        vcr = count_events(events, "choice_click", key="vcr") + count_events(events, "unexpected_click",
                                                                            target="choice:vcr")
        expect(count_events(events, "unknown_script") == 0, FAKE_INCOMPAT)
        zcalls = zenity_calls(zdir) if sim else []
        dialogs = len(zcalls) if sim else dialogs_real
        if plan == "skip":
            expect(vcr == 0 and dialogs == 0, "sem confirmação houve clique ou diálogo")
        elif plan == "refuse":
            expect(vcr == 0, "recusa ainda clicou na opção com remunerações")
            expect(dialogs == 1, f"recusa: {dialogs} diálogos, esperado 1")
        elif plan == "accept":
            expect(vcr == 1, f"aceite: {vcr} cliques na opção com remunerações, esperado 1")
            expect(dialogs == 1, f"aceite: {dialogs} diálogos, esperado 1")
            clicks = [e for e in events if e.get("kind") == "choice_click" and e.get("key") == "vcr"]
            expect(clicks, "aceite: o clique não foi aceito pelo portal (só clique fora da página)")
            if sim:
                expect(zcalls[-1]["ts"] <= clicks[0]["ts"], "clique ocorreu antes do fechamento do diálogo")
            else:
                # Real dialog: the click must come after the key that closed it (epoch clocks, same host).
                expect(clicks[0]["ts"] >= answered_at, "clique na opção com remunerações antes da resposta ao diálogo")
        else:
            expect(vcr == 0 and dialogs == 0, "sem display houve clique ou diálogo")
        return f"{plan}: vcr {vcr}, diálogos {dialogs}"

    def e3_salary_consent(self):
        bw_mode = self.real_dialog()
        self.mode = "real" if bw_mode else "simulated"
        details = []
        with self.broadway_session("E3") as bw:
            for suffix, plan in (("a", "skip"), ("b", "refuse"), ("c", "accept")):
                details.append(self.salary_journey(f"E3-{suffix}", bw, plan))
        return "; ".join(details) + " (browse falso)"

    def e4_salary_unavailable(self):
        self.mode = "real" if self.real_dialog() else "simulated"
        with self.broadway_session("E4") as bw:
            detail = self.salary_journey("E4", bw, "unavailable")
        return detail + " (browse falso)"

    def f1_picker_cancel_retry(self):
        if shutil.which("pdftotext", path=HOST_PATH) is None:
            raise Skip("pdftotext ausente: leitura do PDF não é possível")
        state = fresh_state("F1")
        pdf = os.path.join(state, "cnis.pdf")
        expected = synthpdf.write_cnis_pdf(pdf)
        self.ctx["pdf_path"] = pdf
        self.ctx["pdf_canaries"] = expected["canaries"]
        self.mode = "real" if self.real_dialog() else "simulated"
        zdir = os.path.join(state, "zenity")
        cmd, args = self.print_cfg(["--pick-cnis"])
        with self.broadway_session("F1") as bw:
            extra = {}
            if bw is not None:
                extra.update(bw.env())
                path = HOST_PATH
            else:
                zenity_write(zdir, "no", "cancel")
                extra["FAKE_ZENITY_STATE"] = zdir
                extra.update(SIM_DISPLAY)
                path = ZENITY_PATH
            with self.serve("F1-picker", [cmd, *args], self.env(path, extra)) as srv:
                srv.initialize(timeout=20)
                rid = srv.call_tool_async(TOOL_PICKER, {})
                if bw is not None:
                    expect(bw.escape(timeout=30), "seletor não apareceu para cancelar")
                cancelled = response_data(srv.wait_response(rid, 60), "seletor cancelado")
                expect_status(cancelled, "cancelled", None, "cancelamento")
                if bw is None:
                    zenity_write(zdir, "no", pdf)
                rid = srv.call_tool_async(TOOL_PICKER, {})
                if bw is not None:
                    expect(bw.type_path(pdf, timeout=30), "seletor não apareceu para escolher o PDF")
                raw = srv.wait_response(rid, 60)
                summary = response_data(raw, "seletor com PDF")
                expect_status(summary, "recognized", None, "PDF sintético")
                expect(summary.get("pages") == expected["pages"], "número de páginas diferente do gerador")
                expect(summary.get("distinct_month_tokens") == expected["distinct_month_tokens"],
                       "meses MM/AAAA diferentes do gerador")
                blob = json.dumps(raw, ensure_ascii=False)
                expect(pdf not in blob, "resposta do picker contém o caminho do PDF")
                expect("Previdenciário" not in blob, "resposta do picker contém texto do PDF")
                for canary in expected["canaries"]:
                    expect(canary not in blob, "resposta do picker contém canário do PDF")
                zcalls = len(zenity_calls(zdir)) if bw is None else None
        if bw is None:
            expect(zcalls == 2, f"zenity simulado chamado {zcalls} vezes, esperado 2")
        return (f"cancelado -> cancelled; segunda chamada -> recognized, {expected['pages']} páginas, "
                f"{expected['distinct_month_tokens']} meses; resposta sem caminho, texto ou canário")

    def f2_no_desktop(self):
        self.mode = "real" if self.real_dialog() else "simulated"
        cmd, args = self.print_cfg(["--pick-cnis"])
        with self.broadway_session("F2") as bw:
            zdir = os.path.join(fresh_state("F2"), "zenity")
            zenity_write(zdir, "no", "cancel")
            extra = {"FAKE_ZENITY_STATE": zdir}
            path = HOST_PATH if bw is not None else ZENITY_PATH
            with self.serve("F2-nodesktop", [cmd, *args], self.env(path, extra)) as srv:
                srv.initialize(timeout=20)
                data = tool(srv, TOOL_PICKER, {}, timeout=40)
                expect_status(data, "no_desktop", None, "sem ambiente gráfico")
                if bw is not None:
                    expect(not bw.wait_window(timeout=3), "diálogo apareceu sem ambiente gráfico")
                else:
                    expect(len(zenity_calls(zdir)) == 0, "zenity foi chamado sem ambiente gráfico")
        return "no_desktop sem nenhum diálogo"

    # -- G, H: leaks, rollback, uninstall, leftovers --------------------------------------------------------------

    def g1_no_leaks(self):
        canary = os.environ.get("GOVBR_ACCEPT_CANARY", "")
        expect(canary, "GOVBR_ACCEPT_CANARY ausente no ambiente")
        probe = synthpdf.write_cnis_pdf(os.path.join(fresh_state("G1"), "probe.pdf"))
        canaries = {f"pdf{i}": c for i, c in enumerate(probe["canaries"], 1)}
        markers = {"env": canary, **canaries, **FAKE_CANARIES}
        server_texts, stderr_texts = [], []
        for srv in self.servers:
            server_texts.append(srv.server_frames_text())
            stderr_texts.append(read_text(srv.stderr_path))
        config_texts = [read_text(CLAUDE_JSON), read_text(CODEX_TOML)]
        pty_texts = [read_text(p) for p in self.pty_logs]
        exc_texts = [read_text(os.path.join(self.logs, f)) for f in sorted(os.listdir(self.logs))
                     if f.endswith(".exc.txt")]
        all_texts = server_texts + stderr_texts + config_texts + pty_texts + self.captured + exc_texts
        counts = scan(all_texts, list(markers.values()))
        hits = {label: counts.get(marker, 0) for label, marker in markers.items()}
        pdf_path = self.ctx.get("pdf_path")
        if pdf_path:  # the synthetic PDF path is only forbidden in server output
            hits["pdf_path"] = scan(server_texts + stderr_texts, [pdf_path]).get(pdf_path, 0)
        total = sum(hits.values())
        summary = ", ".join(f"{k}={v}" for k, v in sorted(hits.items()))
        expect(total == 0, f"vazamento de marcadores (contagens): {summary}")
        return (f"{len(self.servers)} servidores, {len(self.pty_logs)} transcrições PTY, {len(self.captured)} saídas "
                f"de comandos, {len(exc_texts)} tracebacks; marcadores: {summary}")

    def h1_rollback(self):
        before = readlink_or_none(CURRENT)
        if not self.prev_path:
            rc, _, _ = self.installer("rollback")
            expect(rc != 0, "rollback sem versão anterior não foi recusado")
            expect(readlink_or_none(CURRENT) == before, "rollback recusado alterou current")
            return f"sem anterior: rollback recusado (rc {rc}); current inalterado"
        if not self.ctx.get("prev_installed"):
            rc, _, _ = self.installer("rollback")
            expect(rc != 0 and readlink_or_none(CURRENT) == before,
                   "rollback sem anterior instalado alterou current")
            raise Fail("rollback não testado: o anterior não foi instalado (B0 falhou; ver B0)")
        rc, out, _ = self.installer("rollback")
        expect(rc == 0, f"rollback falhou (rc {rc})")
        expect(readlink_or_none(CURRENT) == self.prev_version, "após rollback, current não é o anterior")
        rc, out, _ = self.installer("doctor")
        expect(f"responde ao initialize (versão {self.prev_version})" in out,
               "doctor após rollback não mostra a versão anterior")
        rc, out, _ = self.installer("rollback")
        expect(rc == 0, f"segundo rollback falhou (rc {rc})")
        expect(readlink_or_none(CURRENT) == self.version, "segundo rollback não voltou à versão candidata")
        return f"rollback {self.version} -> {self.prev_version} -> {self.version}; doctor mostra o anterior"

    def h2_uninstall(self):
        configs_before = (self.digest_file(CLAUDE_JSON), self.digest_file(CODEX_TOML))
        rc, out, _ = self.installer("uninstall")
        expect(rc == 0 and "removida" in out, f"uninstall falhou (rc {rc})")
        rc, out, _ = self.installer("uninstall", "--all")
        expect(rc == 0 and "Instalação removida" in out, f"uninstall --all falhou (rc {rc})")
        expect("claude mcp remove" in out and "codex mcp remove" in out,
               "uninstall --all sem os comandos de remoção dos clientes")
        expect(not os.path.lexists(ROOT), "instalação ainda existe após uninstall --all")
        expect((self.digest_file(CLAUDE_JSON), self.digest_file(CODEX_TOML)) == configs_before,
               "configuração de cliente mudou durante o uninstall")
        return "uninstall e uninstall --all rc 0; instalação removida; configs de clientes byte a byte iguais"

    @staticmethod
    def digest_file(path):
        return sha256_file(path) if os.path.isfile(path) else None

    def h3_client_remove(self):
        if not ({"claude", "codex"} & self.clients):
            raise Skip("nenhum cliente em --clients")
        details = []
        env = self.install_env()
        if self.has("claude"):
            rc, _, _ = self.run([os.path.join(BIN, "claude"), "mcp", "remove", "--scope", "user", CLIENT_NAME],
                                env)
            expect(rc == 0, f"claude mcp remove falhou (rc {rc})")
            rc, _, _ = self.run([os.path.join(BIN, "claude"), "mcp", "get", CLIENT_NAME], env)
            expect(rc != 0, "claude ainda lista govbr após remove")
            details.append("claude govbr removido")
        if self.has("codex"):
            names = [CLIENT_NAME] + ([AUTO_NAME] if self.ctx.get("auto_registered") else [])
            for name in names:
                rc, _, _ = self.run([os.path.join(BIN, "codex"), "mcp", "remove", name], env)
                expect(rc == 0, f"codex mcp remove {name} falhou (rc {rc})")
                rc, _, _ = self.run([os.path.join(BIN, "codex"), "mcp", "get", name], env)
                expect(rc != 0, f"codex ainda lista {name} após remove")
            details.append(f"codex removido: {', '.join(names)}")
        return "; ".join(details)

    def h4_no_leftovers(self):
        found = {}
        for entry in os.listdir("/proc"):
            if not entry.isdigit():
                continue
            comm = read_text(f"/proc/{entry}/comm").strip()
            if comm in PROCESS_NAMES:
                found[comm] = found.get(comm, 0) + 1
        expect(not found, f"processos restantes: {found}")
        leftovers = {d: len(os.listdir(d)) for d in ("/tmp", "/var/tmp") if os.path.isdir(d)}
        expect(all(v == 0 for v in leftovers.values()), f"arquivos em /tmp ou /var/tmp: {leftovers}")
        return "nenhum processo de teste vivo; /tmp e /var/tmp vazios"

    # -- driver ---------------------------------------------------------------------------------------------------

    def guard_fake(self, fn):
        """E2-E4 use the fake Browse. When it saw a script it does not know, say so instead of a generic failure."""
        def guarded():
            try:
                return fn()
            except Exception:
                if unknown_scripts_seen():
                    raise Fail(FAKE_INCOMPAT) from None
                raise
        return guarded

    def steps(self):
        """(check id, function) in run order. Built without side effects, so main() can write plan.json from it."""
        if self.version is None:
            return [("A1.checksum_inside", lambda: expect(False, "nome do pacote fora do padrão"))]
        return [
            ("A1.checksum_inside", self.a1_checksum_inside),
            ("A2.members", self.a2_members),
            ("B0.install_previous", self.b0_install_previous),
            ("B1.install_pty", self.b1_install_pty),
            ("B2.doctor_pty", self.b2_doctor_pty),
            ("B3.repeat_install", self.b3_repeat_install),
            ("C1.client_print", self.c1_client_print),
            ("C2.claude_register", self.c2_claude_register),
            ("C3.claude_no_accidental_replace", self.c3_claude_no_replace),
            ("C4.codex_register", self.c4_codex_register),
            ("C5.codex_no_accidental_replace", self.c5_codex_no_replace),
            ("D1.guided_cnis", self.d1_guided_cnis),
            ("D2.codex_config_launch", self.d2_codex_config_launch),
            ("E1.browse_missing", self.e1_browse_missing),
            ("E2.browse_handoff", self.guard_fake(self.e2_fake_browse)),
            ("E3.salary_consent_refusal", self.guard_fake(self.e3_salary_consent)),
            ("E4.salary_consent_unavailable", self.guard_fake(self.e4_salary_unavailable)),
            ("F1.picker_cancel_retry", self.f1_picker_cancel_retry),
            ("F2.picker_no_desktop", self.f2_no_desktop),
            ("G1.no_leaks", self.g1_no_leaks),
            ("H1.rollback", self.h1_rollback),
            ("H2.uninstall", self.h2_uninstall),
            ("H3.client_remove", self.h3_client_remove),
            ("H4.no_leftovers", self.h4_no_leftovers),
        ]

    def run_all(self):
        self.setup()
        for cid, fn in self.steps():
            self.check(cid, fn)


def main(argv=None):
    parser = argparse.ArgumentParser(description="govbr-mcp acceptance scenarios (inside the sandbox)")
    parser.add_argument("--archive", required=True)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--previous")
    parser.add_argument("--previous-sha256")
    parser.add_argument("--out", default=f"{WORK}/out")
    parser.add_argument("--clients", default="none")
    parser.add_argument("--display", default="auto", choices=["auto", "broadway", "simulated"])
    parser.add_argument("--budget", type=int, default=600)
    args = parser.parse_args(argv)
    os.makedirs(os.path.join(args.out, "logs"), exist_ok=True)
    runner = Runner(args)
    completed, error = False, None
    try:
        # Every planned id is written before the first check; run.sh turns a planned id without a record into a fail.
        write_json(os.path.join(args.out, "plan.json"),
                   {"schema": 1, "planned": [cid for cid, _ in runner.steps()]})
        runner.run_all()
        completed = True
    except BudgetExhausted:
        error = "budget_exhausted"
    except BaseException as exc:  # recorded in summary.json; the run is incomplete and exits 1
        error = type(exc).__name__
    finally:
        runner.finish(completed, error)
    return 0 if completed and runner.counts()["fail"] == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
