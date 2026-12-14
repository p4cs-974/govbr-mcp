#!/usr/bin/env bash
# Aceite automatizado de onboarding do govbr-mcp.
# O host valida o release (nome e sha256) antes de extrair ou executar qualquer byte do pacote, prepara uma
# área de trabalho descartável e roda inner.py dentro de um sandbox bwrap sem rede. Ver README.md.
set -euo pipefail

ACC_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
NAME_RE='^govbr-mcp-([0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?)-x86_64-unknown-linux-gnu\.tar\.gz$'
SHA_RE='^([0-9a-f]{64}) [ *](.+)$'
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
START=$(date +%s)

declare -A TOOL=() CLIENT_OK=() CLIENT_REAL=()
declare -a CODEX_SIBS=()
ARCHIVE="" SHA="" PREV="" PREV_SHA="" OUT=""
CLIENTS=auto DISPLAY_MODE=auto TIMEOUT=900 KEEP=0
ARCH_BASE="" PREV_BASE=""
WORK="" HOSTTMP="" HC="" META=""
FINISHED=0 OUT_READY=0 INTERRUPTED=0 SB_STARTED=0 SB_RC=-1 RUN_PID=""
PAIR_VERSION="" PAIR_SHA="" PAIR_REASON="" CODEX_REAL="" CODEX_BIN=""

usage() {
  cat <<'EOF'
uso: run.sh <govbr-mcp-X.Y.Z-...-x86_64-unknown-linux-gnu.tar.gz> [opções]

  --sha256 <arq>                     .sha256 do pacote (padrão: <archive>.sha256)
  --previous <arq.tar.gz>            release anterior, para o teste de rollback
  --previous-sha256 <arq>            .sha256 do anterior (padrão: <previous>.sha256)
  --out <dir>                        saída (padrão: ./govbr-accept-<UTC>/; deve não existir ou estar vazia)
  --clients auto|none|claude,codex   clientes reais a montar no sandbox (padrão: auto)
  --display auto|broadway|simulated  modo do diálogo de seleção de PDF (padrão: auto)
  --timeout <s>                      limite global do sandbox em segundos (padrão: 900)
  --keep-work                        não apaga a área de trabalho ao final
  -h, --help                         esta ajuda
EOF
}

usage_error() {
  echo "run.sh: $1" >&2
  usage >&2
  exit 2
}

# ---------------------------------------------------------------- helpers de relatório

mset() { printf '%s\t%s\n' "$1" "$2" >>"$META"; }
# mbool <chave> <1|0|true|false>
mbool() { case $2 in 1 | true) mset "$1" true ;; *) mset "$1" false ;; esac; }

# hc <id> <pass|fail|skip> <real|simulated|n/a> <detalhe>
hc() {
  local d=${4//$'\t'/ }
  d=${d//$'\n'/ }
  printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$d" >>"$HC"
}

# Gera report.json e report.md em $OUT. Argumentos: código forçado ("" = calcular), duração.
# Saída do processo = código de saída do run.sh (0/1/3/4/5). Limite de 60 s: falha -> run.sh escreve relatório mínimo.
python_report() {
  timeout 60 /usr/bin/python3 -I - "$OUT" "${1:-}" "$META" "$HC" "$(( $(date +%s) - START ))" <<'PY'
import json
import os
import sys

LABEL = {"pass": "aprovado", "fail": "falhou", "skip": "ignorado"}
MODE = {"real": "real", "simulated": "simulado", "n/a": "n/a"}
OUTCOME = {0: "pass", 1: "fail", 3: "blocked", 4: "blocked", 5: "infra"}
VERDICT = {
    0: "APROVADO",
    1: "REPROVADO",
    3: "BLOQUEADO: checksum ou nome do arquivo inválido",
    4: "BLOQUEADO: requisito do host ausente",
    5: "FALHA DE INFRAESTRUTURA: sandbox não iniciou, tempo esgotado ou execução interrompida",
}
BOOL_KEYS = {"sandbox.started", "sandbox.timed_out", "sandbox.interrupted", "host.broadway",
             "host.zenity", "host.pdftotext", "host.dbus_daemon"}
INT_KEYS = {"sandbox.rc"}
NOT_RUN = "não executado"
LIMITATIONS = [
    "Portal sintético: o fluxo do CNIS é validado contra um portal controlado, não contra o gov.br ao vivo.",
    "Sem conversa com LLM: nenhuma requisição de modelo é feita. Claude Code e Codex só executam subcomandos locais "
    "(registro, remoção, `--version`).",
    "Browse falso (`fakes/browse`) nos checks de automação; o Browse real e o navegador do usuário não são usados.",
    "Sem rede no sandbox (`--unshare-net`); os diálogos usam um Broadway privado quando disponível, ou o zenity simulado.",
    "Os usuários reais do host não são tocados: a invariância de configuração é medida por hash antes e depois.",
]


def clip(value, limit=300):
    return " ".join(str(value).split())[:limit]


def plural(count, one, many):
    return f"{count} {one if count == 1 else many}"


def client_text(value):
    if value is None:
        return "não verificado"
    if value == "absent":
        return "ausente"
    if value == "not_requested":
        return "não solicitado"
    return "presente" if value == "present" else value


def regular(path):
    return os.path.isfile(path) and not os.path.islink(path)


def read_json(path):
    if not regular(path):
        return None
    try:
        with open(path, encoding="utf-8") as fh:
            return json.load(fh)
    except (OSError, ValueError):
        return None


def write_atomic(path, text):
    # Nome temporário no mesmo diretório e os.replace: o relatório nunca fica pela metade.
    tmp = os.path.join(os.path.dirname(path), f".{os.path.basename(path)}.{os.getpid()}.tmp")
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write(text)
    os.replace(tmp, path)


def read_meta(path):
    meta = {}
    with open(path, encoding="utf-8") as fh:
        for raw in fh:
            raw = raw.rstrip("\n")
            if "\t" not in raw:
                continue
            key, value = raw.split("\t", 1)
            if key in BOOL_KEYS:
                value = value == "true"
            elif key in INT_KEYS:
                value = int(value)
            *parents, leaf = key.split(".")
            node = meta
            for parent in parents:
                node = node.setdefault(parent, {})
            node[leaf] = value
    return meta


def read_results(path):
    """Registros de results.jsonl. Id repetido e registro inválido viram fail."""
    records, seen = [], set()
    if not regular(path):
        return records, False
    with open(path, encoding="utf-8", errors="replace") as fh:
        for number, line in enumerate(fh, 1):
            if not line.strip():
                continue
            try:
                rec = json.loads(line)
            except ValueError:
                rec = None
            if not isinstance(rec, dict):
                records.append({"id": f"inner.line{number}", "status": "fail", "mode": "n/a",
                                "detail": "registro inválido em results.jsonl", "ms": 0})
                continue
            cid = clip(rec.get("id", "?"), 120)
            status = rec.get("status") if rec.get("status") in ("pass", "fail", "skip") else "fail"
            mode = rec.get("mode") if rec.get("mode") in ("real", "simulated", "n/a") else "n/a"
            detail = clip(rec.get("detail", ""))
            if cid in seen:
                status, detail = "fail", "id duplicado em results.jsonl; " + detail
            seen.add(cid)
            ms = rec.get("ms") if isinstance(rec.get("ms"), int) else 0
            records.append({"id": cid, "status": status, "mode": mode, "detail": clip(detail), "ms": ms})
    return records, True


def main():
    out, forced_arg, meta_path, hc_path, duration = sys.argv[1:6]
    forced = int(forced_arg) if forced_arg else None
    meta = read_meta(meta_path)

    # Contrato de conclusão (Emenda A): plan.json lista os ids planejados; summary.json tem "completed".
    records, results_present = read_results(os.path.join(out, "results.jsonl"))
    plan = read_json(os.path.join(out, "plan.json"))
    planned = []
    if isinstance(plan, dict) and isinstance(plan.get("planned"), list):
        planned = [clip(x, 120) for x in plan["planned"]]
    plan_ok = bool(planned)
    summary = read_json(os.path.join(out, "summary.json"))
    summary = summary if isinstance(summary, dict) else None
    completed = summary is not None and summary.get("completed") is True
    have = {rec["id"] for rec in records}
    missing = [pid for pid in planned if pid not in have]
    inner_ok = plan_ok and results_present and completed and not missing

    checks = list(records)
    checks += [{"id": pid, "status": "fail", "mode": "n/a", "detail": NOT_RUN, "ms": 0} for pid in missing]

    # Checks do host (ordem de gravação).
    if os.path.isfile(hc_path):
        with open(hc_path, encoding="utf-8") as fh:
            for line in fh:
                parts = line.rstrip("\n").split("\t", 3)
                if len(parts) == 4:
                    checks.append({"id": parts[0], "status": parts[1], "mode": parts[2],
                                   "detail": clip(parts[3]), "ms": 0})

    counts = {"pass": 0, "fail": 0, "skip": 0}
    for check in checks:
        counts[check["status"]] += 1
    simulated = {c["id"] for c in checks if c["mode"] == "simulated"}
    if summary is not None and isinstance(summary.get("simulated"), list):
        simulated.update(clip(x, 120) for x in summary["simulated"])
    simulated = sorted(simulated)

    sandbox = meta.get("sandbox", {})
    if forced is not None:
        code = forced
    elif (sandbox.get("interrupted") or not sandbox.get("started") or sandbox.get("timed_out")
          or (summary is not None and summary.get("error") == "budget_exhausted")):
        code = 5
    elif not inner_ok or counts["fail"]:
        code = 1
    else:
        code = 0

    host = dict(meta.get("host", {}))
    clients = dict(host.get("clients", {}))
    versions = summary.get("versions") if summary and isinstance(summary.get("versions"), dict) else {}
    for name in ("claude", "codex"):
        if clients.get(name) == "present" and isinstance(versions.get(name), str):
            clients[name] = clip(versions[name], 80)
    host["clients"] = clients

    archive = meta.get("archive", {})
    previous = meta.get("previous")
    name = archive.get("name") or "?"
    version = archive.get("version") or "?"
    sha = archive.get("sha256") or "?"
    report = {
        "schema": 1,
        "verdict": "PASS" if code == 0 else "FAIL",
        "exit_code": code,
        "outcome": OUTCOME.get(code, "infra"),
        "archive": {"name": archive.get("name"), "version": archive.get("version"),
                    "sha256": archive.get("sha256")},
        "previous": previous if previous else None,
        "host": host,
        "sandbox": sandbox,
        "inner": {"results_present": results_present, "plan_present": plan_ok,
                  "summary_present": summary is not None, "completed": completed, "not_run": missing,
                  "version": clip(summary.get("version", ""), 40) if summary else None,
                  "error": clip(summary.get("error", ""), 80) if summary and summary.get("error") else None},
        "checks": checks,
        "counts": counts,
        "duration_s": int(duration),
        "simulated": simulated,
    }
    write_atomic(os.path.join(out, "report.json"), json.dumps(report, indent=2, ensure_ascii=False) + "\n")

    def cell(text):
        return str(text).replace("|", "\\|").replace("\n", " ")

    md = []
    md.append(f"# Aceite de onboarding: govbr-mcp {version}")
    md.append("")
    md.append(f"**Veredito: {VERDICT.get(code, VERDICT[5])}** (código de saída {code})")
    md.append("")
    md.append(f"- Pacote: `{name}`")
    md.append(f"- sha256: `{sha}`")
    if previous:
        md.append(f"- Release anterior (rollback): `{previous.get('name', '?')}` ({previous.get('version', '?')})")
    md.append(f"- Duração: {report['duration_s']} s")
    md.append(f"- Host: {cell(host.get('bwrap') or '?')}; Python {host.get('python') or '?'}; "
              f"Broadway: {'sim' if host.get('broadway') else 'não'}; "
              f"claude: {client_text(clients.get('claude'))}; codex: {client_text(clients.get('codex'))}")
    md.append("- Checks: " + ", ".join([plural(counts["pass"], "aprovado", "aprovados"),
                                       plural(counts["fail"], "falha", "falhas"),
                                       plural(counts["skip"], "ignorado", "ignorados")]))
    if not inner_ok and forced is None:
        why = []
        if not plan_ok:
            why.append("plan.json ausente ou inválido")
        if not results_present:
            why.append("results.jsonl ausente")
        if summary is None:
            why.append("summary.json ausente")
        elif not completed:
            why.append("tempo do aceite esgotado (--timeout)" if summary.get("error") == "budget_exhausted"
                       else "inner.py não concluiu (completed não é true)")
        if missing:
            why.append(plural(len(missing), "check não executado", "checks não executados"))
        md.append("- Resultados do inner.py incompletos: " + "; ".join(why) + ".")
    md.append("")
    md.append("| id | resultado | modo | detalhe |")
    md.append("| --- | --- | --- | --- |")
    for c in checks:
        md.append(f"| {cell(c['id'])} | {LABEL[c['status']]} | {MODE[c['mode']]} | {cell(c['detail'])} |")
    md.append("")
    md.append("## Simulados")
    md.append("")
    md.extend([f"- {s}" for s in simulated] or ["Nenhum."])
    md.append("")
    md.append("## Ignorados")
    md.append("")
    skipped = [c for c in checks if c["status"] == "skip"]
    md.extend([f"- {cell(c['id'])}: {cell(c['detail'])}" for c in skipped] or ["Nenhum."])
    md.append("")
    md.append("## Limitações")
    md.append("")
    md.extend(f"- {item}" for item in LIMITATIONS)
    md.append("")
    write_atomic(os.path.join(out, "report.md"), "\n".join(md))
    return code


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:  # o relatório nunca pode mascarar uma falha como sucesso
        print(f"run.sh: falha ao gerar o relatório ({type(exc).__name__})", file=sys.stderr)
        sys.exit(5)
PY
}

# Relatório mínimo, escrito pelo bash, quando o gerador em Python não produziu report.md (tempo esgotado ou erro).
write_minimal_report() {
  local ver="?"
  if [[ ${ARCH_BASE:-} =~ $NAME_RE ]]; then ver=${BASH_REMATCH[1]}; fi
  {
    echo "# Aceite de onboarding: govbr-mcp $ver"
    echo
    echo "**Veredito: FALHA DE INFRAESTRUTURA: relatório não gerado** (código de saída 5)"
    echo
    echo "- Pacote: \`${ARCH_BASE:-?}\`"
    echo "- Motivo: o gerador do relatório falhou ou excedeu 60 s. Veja host-sandbox.log e results.jsonl."
  } >"$OUT/report.md"
}

# ---------------------------------------------------------------- ciclo de vida

cleanup_work() {
  # Remove a área de trabalho. Só apaga diretórios com o padrão govbr-accept.*, nunca algo fora dele.
  if [[ -n $WORK && -d $WORK && $(basename -- "$WORK") == govbr-accept.* ]]; then
    chmod -R u+rwX -- "$WORK" 2>/dev/null || true
    rm -rf -- "$WORK" 2>/dev/null || true
  fi
}

remove_work() {
  if (( KEEP )); then
    hc host.cleanup pass n/a "área de trabalho mantida por --keep-work: $WORK"
    return 0
  fi
  cleanup_work
  if [[ -e $WORK ]]; then
    hc host.cleanup fail n/a "área de trabalho não removida"
  else
    hc host.cleanup pass n/a "área de trabalho removida"
  fi
}

# Escreve o relatório e sai com o código calculado. $1 = código forçado (3, 4 ou 5) ou vazio para calcular.
finish() {
  local forced=${1:-} rc=0
  FINISHED=1
  mbool sandbox.started $SB_STARTED
  mset sandbox.rc "$SB_RC"
  mbool sandbox.timed_out $(( SB_RC == 124 || SB_RC == 137 ))
  mbool sandbox.interrupted $INTERRUPTED
  if (( ! KEEP )); then cleanup_work; fi
  # Relatórios de nome igual que vieram do sandbox não podem sobreviver ao gerador.
  rm -rf -- "$OUT/report.json" "$OUT/report.md"
  set +e
  python_report "$forced"
  rc=$?
  set -e
  case $rc in 0 | 1 | 3 | 4 | 5) ;; *) rc=5 ;; esac
  if [[ ! -f $OUT/report.md ]]; then
    write_minimal_report
    rc=5
  fi
  cat -- "$OUT/report.md"
  [[ -n $HOSTTMP ]] && rm -rf -- "$HOSTTMP"
  exit "$rc"
}

# Rede de segurança: erro inesperado sob set -e gera relatório com código 5. Não confiar em um segundo
# trap EXIT: bash não o executa de novo quando finish chama exit dentro do trap.
on_exit() {
  local rc=$?
  if (( ! FINISHED )) && (( OUT_READY )); then
    finish 5
  fi
  if (( ! KEEP )); then cleanup_work; fi
  [[ -n $HOSTTMP ]] && rm -rf -- "$HOSTTMP"
  exit "$rc"
}

on_signal() {
  INTERRUPTED=1
  if [[ -n $RUN_PID ]]; then
    kill -TERM "$RUN_PID" 2>/dev/null || true
  else
    exit 5
  fi
}

# ---------------------------------------------------------------- checks do host

# verify_pair <arquivo> <.sha256> <rótulo>: nome no padrão, .sha256 com uma linha "<sha>  <nome>" (ou "<sha> *<nome>",
# com ou sem CRLF), sha confere. Define PAIR_VERSION, PAIR_SHA e PAIR_REASON.
verify_pair() {
  local archive=$1 shaf=$2 label=$3 base line hash name
  local -a lines=()
  base=${archive##*/}
  if [[ ! $base =~ $NAME_RE ]]; then
    PAIR_REASON="bad_name ($label): nome de arquivo fora do padrão"
    return 1
  fi
  PAIR_VERSION=${BASH_REMATCH[1]}
  if [[ ! -f $archive ]]; then
    PAIR_REASON="checksum_mismatch ($label): arquivo ausente"
    return 1
  fi
  if [[ ! -f $shaf ]]; then
    PAIR_REASON="checksum_mismatch ($label): .sha256 ausente"
    return 1
  fi
  mapfile -t lines <"$shaf"
  if (( ${#lines[@]} != 1 )); then
    PAIR_REASON="checksum_mismatch ($label): o .sha256 deve ter exatamente uma linha"
    return 1
  fi
  line=${lines[0]}
  line=${line%$'\r'}
  if [[ ! $line =~ $SHA_RE ]]; then
    PAIR_REASON="checksum_mismatch ($label): .sha256 fora do formato '<sha256>  <arquivo>'"
    return 1
  fi
  hash=${BASH_REMATCH[1]}
  name=${BASH_REMATCH[2]}
  if [[ $name != "$base" ]]; then
    PAIR_REASON="bad_name ($label): o nome no .sha256 difere do arquivo"
    return 1
  fi
  PAIR_SHA=$(sha256sum -- "$archive")
  PAIR_SHA=${PAIR_SHA%% *}
  if [[ $PAIR_SHA != "$hash" ]]; then
    PAIR_REASON="checksum_mismatch ($label): sha256 não confere"
    return 1
  fi
  return 0
}

check_source_checksums() {
  # Nome e versão entram no relatório já na recusa, quando o nome é conhecido.
  ARCH_BASE=${ARCHIVE##*/}
  mset archive.name "$ARCH_BASE"
  if [[ $ARCH_BASE =~ $NAME_RE ]]; then mset archive.version "${BASH_REMATCH[1]}"; fi
  if ! command -v sha256sum >/dev/null 2>&1; then
    hc host.tools fail n/a "sha256sum ausente"
    finish 4
  fi
  if ! verify_pair "$ARCHIVE" "$SHA" archive; then
    hc host.checksum fail real "$PAIR_REASON"
    # sha256 of what was actually received, so a tampered file can be identified (never executed).
    if [[ -f $ARCHIVE ]]; then mset archive.sha256 "$(sha256sum -- "$ARCHIVE" | cut -d' ' -f1)"; fi
    finish 3
  fi
  mset archive.version "$PAIR_VERSION"
  mset archive.sha256 "$PAIR_SHA"
  if [[ -n $PREV ]]; then
    if ! verify_pair "$PREV" "$PREV_SHA" previous; then
      hc host.checksum fail real "$PAIR_REASON"
      finish 3
    fi
    PREV_BASE=${PREV##*/}
    mset previous.name "$PREV_BASE"
    mset previous.version "$PAIR_VERSION"
    mset previous.sha256 "$PAIR_SHA"
  fi
}

has() { command -v "$1" >/dev/null 2>&1; }

# Dados do host para o relatório. Não falha e roda antes das checagens: aparece mesmo se um check posterior falhar.
collect_host_info() {
  local v=""
  if has bwrap; then v=$(bwrap --version 2>/dev/null | head -n 1 || true); fi
  mset host.bwrap "$v"
  mset host.python "$(/usr/bin/python3 -I -c 'import platform; print(platform.python_version())' 2>/dev/null || echo ?)"
  mset host.arch "$(uname -m)"
  local bw=0
  if has gtk4-broadwayd || has broadwayd; then bw=1; fi
  mbool host.broadway $bw
  mbool host.zenity "$(has zenity && echo 1 || echo 0)"
  mbool host.pdftotext "$(has pdftotext && echo 1 || echo 0)"
  mbool host.dbus_daemon "$(has dbus-daemon && echo 1 || echo 0)"
}

# Ferramentas obrigatórias: se faltar uma, sai com 4 (ver README, "Requisitos").
check_tools() {
  local t p arch missing=()
  for t in bwrap tar gzip sha256sum timeout bash cmp find grep sed realpath readlink mktemp od; do
    p=$(command -v "$t" || true)
    if [[ -z $p ]]; then missing+=("$t"); else TOOL[$t]=$p; fi
  done
  [[ -x /usr/bin/python3 ]] || missing+=("/usr/bin/python3")
  arch=$(uname -m)
  [[ $arch == x86_64 ]] || missing+=("arquitetura $arch")
  if (( ${#missing[@]} )); then
    hc host.tools fail n/a "ausente: ${missing[*]}"
    finish 4
  fi
  hc host.tools pass n/a "bwrap, tar, gzip, sha256sum, timeout, bash, cmp, find, grep, sed, realpath, readlink, mktemp, od, /usr/bin/python3; x86_64"
}

discover_clients() {
  local req c p real f
  case $CLIENTS in
    auto) req=" claude codex " ;;
    none) req=" " ;;
    *) req=" ${CLIENTS//,/ } " ;;
  esac
  for c in claude codex; do
    CLIENT_OK[$c]=0
    if [[ $req == *" $c "* ]]; then
      p=$(command -v "$c" || true)
      if [[ -n $p ]]; then
        real=$(readlink -f -- "$p")
        if [[ -f $real && -x $real ]]; then
          CLIENT_OK[$c]=1
          CLIENT_REAL[$c]=$real
        fi
      fi
    fi
    if (( CLIENT_OK[$c] )); then mset "host.clients.$c" present
    elif [[ $req != *" $c "* ]]; then mset "host.clients.$c" not_requested
    else mset "host.clients.$c" absent; fi
  done
  if (( CLIENT_OK[codex] )); then
    CODEX_REAL=${CLIENT_REAL[codex]}
    CODEX_BIN=${CODEX_REAL##*/}
    # Só o binário e os irmãos codex-* (utilitários do próprio Codex) são montados, nunca o diretório inteiro.
    while IFS= read -r -d '' f; do
      [[ ${f##*/} == "$CODEX_BIN" ]] || CODEX_SIBS+=("$f")
    done < <(find "$(dirname -- "$CODEX_REAL")" -maxdepth 1 -type f -name 'codex-*' -print0)
  fi
}

# Hash das entradas mcpServers de ~/.claude.json. Um arquivo lido no meio de uma escrita pode não ser JSON válido:
# até 3 novas tentativas, com pausa de 0,5 s, antes de registrar "unreadable".
claude_mcp_hash() {
  local h="" try
  for try in 1 2 3 4; do
    h=$(/usr/bin/python3 -I -c '
import hashlib, json, sys
try:
    d = json.load(open(sys.argv[1], encoding="utf-8"))
    p = {"mcpServers": d.get("mcpServers"),
         "projects": {k: v.get("mcpServers") for k, v in (d.get("projects") or {}).items()
                      if isinstance(v, dict) and v.get("mcpServers")}}
    print(hashlib.sha256(json.dumps(p, sort_keys=True).encode()).hexdigest())
except Exception:
    print("unreadable")
' "$1" 2>/dev/null) || h=unreadable
    [[ $h != unreadable ]] && break
    if (( try < 4 )); then sleep 0.5; fi
  done
  printf '%s' "$h"
}

# Estado de configuração do usuário: só hashes e tipos, nunca conteúdo.
snapshot() {
  local f root="$HOME/.local/opt/govbr-mcp"
  {
    # ~/.claude.json é reescrito por qualquer sessão aberta do Claude Code (histórico, contadores), então só as
    # entradas MCP (globais e por projeto) são comparadas. São o que o instalador poderia alterar.
    f="$HOME/.claude.json"
    if [[ -f $f ]]; then
      printf 'mcp\t%s\t%s\n' "$f" "$(claude_mcp_hash "$f")"
    else
      printf 'absent\t%s\t-\n' "$f"
    fi
    for f in "$HOME/.claude/settings.json" "$HOME/.claude/settings.local.json" \
             "$HOME/.codex/config.toml"; do
      if [[ -f $f ]]; then
        printf 'file\t%s\t%s\n' "$f" "$(sha256sum -- "$f" | cut -d' ' -f1)"
      elif [[ -e $f || -L $f ]]; then
        printf 'other\t%s\t-\n' "$f"
      else
        printf 'absent\t%s\t-\n' "$f"
      fi
    done
    if [[ -e $root || -L $root ]]; then
      find "$root" -printf 'entry\t%y\t%p\t%l\n'
      find "$root" -type f -exec sha256sum -- {} + | sed 's/^/hash\t/'
    else
      printf 'absent\t%s\t-\n' "$root"
    fi
  } | LC_ALL=C sort >"$1"
}

check_invariance() {
  snapshot "$HOSTTMP/cfg.after"
  local n
  n=$(wc -l <"$HOSTTMP/cfg.before")
  if cmp -s -- "$HOSTTMP/cfg.before" "$HOSTTMP/cfg.after"; then
    hc host.config_invariance pass real "$n entradas de configuração do usuário inalteradas (somente hashes)"
  else
    hc host.config_invariance fail real "configuração do usuário alterada durante o aceite (somente hashes)"
  fi
}

# ---------------------------------------------------------------- área de trabalho e sandbox

prepare_work() {
  WORK=$(mktemp -d "${TMPDIR:-/tmp}/govbr-accept.XXXXXX")
  chmod 700 "$WORK"
  mkdir -p "$WORK"/in/previous "$WORK"/home "$WORK"/xdg/config "$WORK"/xdg/data "$WORK"/xdg/cache \
           "$WORK"/xdg/state "$WORK"/xdg/runtime "$WORK"/tmp "$WORK"/out "$WORK"/state "$WORK"/bin
  chmod 700 "$WORK"/xdg/runtime
  # Cópias (não links) dentro da área de trabalho; a verificação repete sobre a cópia, fechando a janela TOCTOU.
  cp -- "$ARCHIVE" "$WORK/in/$ARCH_BASE"
  cp -- "$SHA" "$WORK/in/$ARCH_BASE.sha256"
  if ! verify_pair "$WORK/in/$ARCH_BASE" "$WORK/in/$ARCH_BASE.sha256" archive; then
    hc host.checksum fail real "cópia de trabalho: $PAIR_REASON"
    finish 3
  fi
  if [[ -n $PREV ]]; then
    cp -- "$PREV" "$WORK/in/previous/$PREV_BASE"
    cp -- "$PREV_SHA" "$WORK/in/previous/$PREV_BASE.sha256"
    if ! verify_pair "$WORK/in/previous/$PREV_BASE" "$WORK/in/previous/$PREV_BASE.sha256" previous; then
      hc host.checksum fail real "cópia de trabalho: $PAIR_REASON"
      finish 3
    fi
  fi
  hc host.checksum pass real "sha256 confere para o pacote${PREV:+ e para o anterior}; nomes válidos; cópia verificada"
  if (( CLIENT_OK[claude] )); then ln -s /mnt/clients/claude "$WORK/bin/claude"; fi
  if (( CLIENT_OK[codex] )); then ln -s "/mnt/clients/codex/$CODEX_BIN" "$WORK/bin/codex"; fi
}

run_sandbox() {
  local canary kv budget sib
  canary="CANARY_ENV_$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
  budget=$(( TIMEOUT * 4 / 5 ))
  (( budget >= 1 )) || budget=1

  SB=(--unshare-net --unshare-pid --unshare-ipc --unshare-uts --hostname aceite
      --die-with-parent --new-session --clearenv --json-status-fd 3
      --ro-bind / / --tmpfs /mnt --bind "$WORK" /mnt/w --ro-bind "$ACC_DIR" /mnt/acc)
  if (( CLIENT_OK[claude] )); then SB+=(--ro-bind "${CLIENT_REAL[claude]}" /mnt/clients/claude); fi
  if (( CLIENT_OK[codex] )); then
    SB+=(--ro-bind "$CODEX_REAL" "/mnt/clients/codex/$CODEX_BIN")
    for sib in "${CODEX_SIBS[@]}"; do SB+=(--ro-bind "$sib" "/mnt/clients/codex/${sib##*/}"); done
  fi
  # Depois dos binds: /mnt (tmpfs) fica somente leitura, sem afetar /mnt/w, que é um bind próprio e segue gravável.
  SB+=(--remount-ro /mnt)
  SB+=(--tmpfs /home --tmpfs /root --tmpfs /tmp --tmpfs /var/tmp --tmpfs /run --tmpfs /media)
  if [[ $HOME != /home/* && $HOME != /root && $HOME != /root/* ]]; then SB+=(--tmpfs "$HOME"); fi
  SB+=(--dev /dev --proc /proc --chdir /mnt/w)
  for kv in HOME=/mnt/w/home XDG_CONFIG_HOME=/mnt/w/xdg/config XDG_DATA_HOME=/mnt/w/xdg/data \
            XDG_CACHE_HOME=/mnt/w/xdg/cache XDG_STATE_HOME=/mnt/w/xdg/state XDG_RUNTIME_DIR=/mnt/w/xdg/runtime \
            TMPDIR=/mnt/w/tmp PATH=/mnt/w/bin:/usr/local/bin:/usr/bin:/bin LANG=C.UTF-8 USER=aceite LOGNAME=aceite \
            DISABLE_TELEMETRY=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 \
            DISABLE_ERROR_REPORTING=1 "GOVBR_ACCEPT_CANARY=$canary"; do
    SB+=(--setenv "${kv%%=*}" "${kv#*=}")
  done

  local clients_arg=$CLIENTS
  [[ $CLIENTS == auto ]] && clients_arg=claude,codex
  INNER=(/usr/bin/python3 -I /mnt/acc/inner.py --archive "/mnt/w/in/$ARCH_BASE" --sha256 "/mnt/w/in/$ARCH_BASE.sha256")
  if [[ -n $PREV ]]; then
    INNER+=(--previous "/mnt/w/in/previous/$PREV_BASE" --previous-sha256 "/mnt/w/in/previous/$PREV_BASE.sha256")
  fi
  INNER+=(--out /mnt/w/out --clients "$clients_arg" --display "$DISPLAY_MODE" --budget "$budget")

  # As opções do bwrap (binds com caminhos do host, valores de ambiente, canário) vão por arquivo (--args 4, NUL-
  # separado): /proc/1/cmdline dentro do sandbox não as mostra. O bwrap 0.12 não aceita o comando só no arquivo,
  # então ele fica na linha de comando; são só caminhos /mnt/... dentro do sandbox.
  printf '%s\0' "${SB[@]}" >"$HOSTTMP/bwrap.args"

  local rc=0
  # env -i limpa o ambiente do host; o bwrap usa --clearenv e recebe só as variáveis do sandbox acima.
  env -i PATH=/usr/bin:/bin "${TOOL[timeout]}" --kill-after=10 "$TIMEOUT" "${TOOL[bwrap]}" --args 4 -- "${INNER[@]}" \
    4<"$HOSTTMP/bwrap.args" </dev/null >"$HOSTTMP/sandbox.log" 2>&1 3>"$HOSTTMP/status.json" &
  RUN_PID=$!
  wait "$RUN_PID" || rc=$?
  # Um sinal recebido durante wait devolve antes do fim: espera o processo de fato terminar.
  while kill -0 "$RUN_PID" 2>/dev/null; do
    wait "$RUN_PID" 2>/dev/null || true
  done
  RUN_PID=""
  SB_RC=$rc
  if grep -q '"child-pid"' "$HOSTTMP/status.json" 2>/dev/null; then SB_STARTED=1; fi
}

# Copia out/ para o diretório de saída. Antes da cópia sai tudo que não é arquivo nem diretório regular (links,
# FIFOs, sockets, dispositivos): nunca seguimos nem abrimos nada que o sandbox tenha criado fora dessas formas.
collect_out() {
  if [[ -d $WORK/out && ! -L $WORK/out ]]; then
    find "$WORK/out" ! -type f ! -type d -exec rm -f -- {} +
    cp -a -- "$WORK/out/." "$OUT/"
  fi
  if [[ -f $HOSTTMP/sandbox.log ]]; then cp -- "$HOSTTMP/sandbox.log" "$OUT/host-sandbox.log"; fi
}

# ---------------------------------------------------------------- principal

main() {
  [[ $# -gt 0 ]] || { usage >&2; exit 2; }
  case $1 in
    -h | --help) usage; exit 0 ;;
  esac
  ARCHIVE=$1
  shift
  while (( $# )); do
    case $1 in
      --sha256) [[ $# -ge 2 ]] || usage_error "--sha256 exige valor"; SHA=$2; shift 2 ;;
      --previous) [[ $# -ge 2 ]] || usage_error "--previous exige valor"; PREV=$2; shift 2 ;;
      --previous-sha256) [[ $# -ge 2 ]] || usage_error "--previous-sha256 exige valor"; PREV_SHA=$2; shift 2 ;;
      --out) [[ $# -ge 2 ]] || usage_error "--out exige valor"; OUT=$2; shift 2 ;;
      --clients) [[ $# -ge 2 ]] || usage_error "--clients exige valor"; CLIENTS=$2; shift 2 ;;
      --display) [[ $# -ge 2 ]] || usage_error "--display exige valor"; DISPLAY_MODE=$2; shift 2 ;;
      --timeout) [[ $# -ge 2 ]] || usage_error "--timeout exige valor"; TIMEOUT=$2; shift 2 ;;
      --keep-work) KEEP=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) usage_error "opção desconhecida: $1" ;;
    esac
  done

  case $CLIENTS in auto | none | claude | codex | claude,codex) ;; *) usage_error "--clients inválido: $CLIENTS" ;; esac
  case $DISPLAY_MODE in auto | broadway | simulated) ;; *) usage_error "--display inválido: $DISPLAY_MODE" ;; esac
  [[ $TIMEOUT =~ ^[1-9][0-9]*$ ]] || usage_error "--timeout deve ser inteiro positivo"
  if [[ -z $PREV && -n $PREV_SHA ]]; then usage_error "--previous-sha256 exige --previous"; fi

  ARCHIVE=$(realpath -m -- "$ARCHIVE")
  [[ -n $SHA ]] || SHA="$ARCHIVE.sha256"
  SHA=$(realpath -m -- "$SHA")
  if [[ -n $PREV ]]; then
    PREV=$(realpath -m -- "$PREV")
    [[ -n $PREV_SHA ]] || PREV_SHA="$PREV.sha256"
    PREV_SHA=$(realpath -m -- "$PREV_SHA")
  fi

  [[ -n $OUT ]] || OUT="./govbr-accept-$STAMP"
  OUT=$(realpath -m -- "$OUT")
  if [[ -d $OUT && -n $(ls -A -- "$OUT") ]]; then
    usage_error "--out já existe e não está vazio"
  fi
  mkdir -p -- "$OUT"
  OUT_READY=1

  HOSTTMP=$(mktemp -d "${TMPDIR:-/tmp}/govbr-accept-host.XXXXXX")
  HC="$HOSTTMP/host-checks.tsv"
  META="$HOSTTMP/meta.tsv"
  : >"$HC"
  : >"$META"

  collect_host_info
  check_source_checksums
  check_tools
  discover_clients
  prepare_work
  snapshot "$HOSTTMP/cfg.before"

  if (( INTERRUPTED )); then finish 5; fi
  run_sandbox
  collect_out
  check_invariance
  remove_work
  finish ""
}

trap on_exit EXIT
trap on_signal INT TERM
main "$@"
