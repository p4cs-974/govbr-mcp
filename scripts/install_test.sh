#!/usr/bin/env bash
# Testes de scripts/install.sh: autocontidos, sem rede e sem tocar a configuração real.
# Cada caso roda numa casa temporária própria, com binário falso e CLIs falsas no PATH
# (claude, codex, gh, browse), que registram o argv em um log.
# Saída no formato TAP (ok / not ok). Sai com 1 se algum caso falhar.
set -uo pipefail

HERE="$(cd -- "$(dirname -- "$0")" && pwd)"
INSTALL="$HERE/install.sh"
BASE_PATH="/usr/bin:/bin"
WORK="$(mktemp -d)"
trap 'rm -rf -- "${WORK:?}"' EXIT

if env PATH="$BASE_PATH" sh -c 'for c in claude codex gh browse; do command -v "$c" >/dev/null 2>&1 && exit 0; done; exit 1'; then
  SYSBIN="$WORK/sysbin"
  mkdir -p "$SYSBIN"
  ln -sf -t "$SYSBIN" /bin/* /usr/bin/* 2>/dev/null || true
  rm -f -- "$SYSBIN/claude" "$SYSBIN/codex" "$SYSBIN/gh" "$SYSBIN/browse"
  BASE_PATH="$SYSBIN"
fi

for c in claude codex gh browse; do
  if env PATH="$BASE_PATH" sh -c "command -v $c" >/dev/null 2>&1; then
    printf 'Bail out! %s existe em %s; o teste não consegue isolar a CLI\n' "$c" "$BASE_PATH"
    exit 1
  fi
done

FAILS=0
N=0
CASE_NAME=""
CASE_FAILS=0
RC=0
OUT=""

begin() { CASE_NAME="$1"; CASE_FAILS=0; }
fail() { CASE_FAILS=$((CASE_FAILS + 1)); printf '#   %s\n' "$*"; }
end() {
  N=$((N + 1))
  if [ "$CASE_FAILS" -eq 0 ]; then
    printf 'ok %d - %s\n' "$N" "$CASE_NAME"
  else
    printf 'not ok %d - %s\n' "$N" "$CASE_NAME"
    FAILS=$((FAILS + 1))
  fi
}

expect_rc() { [ "$RC" -eq "$1" ] || fail "código de saída $RC, esperado $1"; }
expect_out() { grep -q -F -- "$1" <<< "$OUT" || fail "saída sem o texto: $1"; }
expect_no_out() { if grep -q -F -- "$1" <<< "$OUT"; then fail "saída não deveria conter: $1"; fi; }
expect_link() {
  if [ -L "$1" ] && [ "$(readlink "$1")" = "$2" ]; then :; else fail "$1 deveria apontar para $2"; fi
}
expect_file() { [ -e "$1" ] || fail "deveria existir: $1"; }
expect_no_file() { if [ -e "$1" ] || [ -L "$1" ]; then fail "não deveria existir: $1"; fi; }
expect_log() { grep -q -F -- "$1" "$LOG" || fail "log sem a chamada: $1"; }
expect_no_log() { if grep -q -F -- "$1" "$LOG"; then fail "log não deveria ter: $1"; fi; }
expect_root_empty() {
  if [ -e "$ROOT" ] && [ -n "$(ls -A "$ROOT")" ]; then
    fail "a raiz deveria estar vazia; tem: $(ls -A "$ROOT" | tr '\n' ' ')"
  fi
}

write_shim() { cat > "$1"; chmod 755 "$1"; }

# CLI falsa do Claude Code: registra o argv e guarda o estado em $CLAUDE_CONFIG_DIR/servers.txt.
make_claude_shim() {
  write_shim "$1" <<'SH'
#!/bin/sh
echo "claude HOME=$HOME CLAUDE_CONFIG_DIR=$CLAUDE_CONFIG_DIR :: $*" >> "$FAKE_LOG"
st="$CLAUDE_CONFIG_DIR/servers.txt"
[ "$1" = mcp ] || exit 64
sub="$2"
shift 2
case "$sub" in
  add)
    if [ "${FAKE_REHEARSE_FAIL:-0}" = 1 ] && [ "$HOME" != "$FAKE_REAL_HOME" ]; then
      echo "falha simulada no ensaio" >&2
      exit 1
    fi
    [ "$1" = --scope ] && shift 2
    name="$1"
    shift
    [ "$1" = -- ] && shift
    printf '%s %s\n' "$name" "$*" >> "$st"
    echo "Added stdio MCP server $name to user config"
    ;;
  get)
    if [ -n "${FAKE_CLAUDE_GET_RC:-}" ]; then
      if [ "${FAKE_CLAUDE_GET_ERR:-}" = corrupt ]; then
        echo "Claude configuration file at $CLAUDE_CONFIG_DIR/.claude.json is corrupted: JSON Parse error: Expected '}'" >&2
      fi
      exit "$FAKE_CLAUDE_GET_RC"
    fi
    line="$(grep "^$1 " "$st" 2>/dev/null)" || { echo "No MCP server named \"$1\"" >&2; exit 1; }
    echo "$1: $line"
    if [ "${FAKE_CLAUDE_UNTRUSTED:-0}" = 1 ]; then
      echo "  Scope: User config (available in all your projects)"
      echo "  Status: - Not checked (folder not trusted; run \`claude\` here)"
    fi
    ;;
  remove)
    [ "$1" = --scope ] && shift 2
    grep -v "^$1 " "$st" > "$st.tmp" 2>/dev/null
    mv "$st.tmp" "$st"
    echo "Removed MCP server $1 from user config"
    ;;
  *) exit 64 ;;
esac
SH
}

# CLI falsa do Codex: grava blocos [mcp_servers.<nome>] em $CODEX_HOME/config.toml.
make_codex_shim() {
  write_shim "$1" <<'SH'
#!/bin/sh
echo "codex HOME=$HOME CODEX_HOME=$CODEX_HOME :: $*" >> "$FAKE_LOG"
cfg="$CODEX_HOME/config.toml"
[ "$1" = mcp ] || exit 64
sub="$2"
shift 2
case "$sub" in
  add)
    if [ "${FAKE_REHEARSE_FAIL:-0}" = 1 ] && [ "$HOME" != "$FAKE_REAL_HOME" ]; then exit 1; fi
    name="$1"
    shift
    [ "$1" = -- ] && shift
    cmd="$1"
    shift
    list=""
    sep=""
    for x in "$@"; do
      list="$list$sep\"$x\""
      sep=", "
    done
    printf '\n[mcp_servers.%s]\ncommand = "%s"\nargs = [%s]\n' "$name" "$cmd" "$list" >> "$cfg"
    echo "Added global MCP server '$name'."
    ;;
  get)
    if [ "${FAKE_CODEX_GET_ERR:-}" = toml ]; then
      printf 'Error: failed to load bootstrap configuration\n\nCaused by:\n    0: %s:1:1: TOML parse error\n' "$cfg" >&2
      exit 1
    fi
    grep -q "^\[mcp_servers.$1\]$" "$cfg" 2>/dev/null || { echo "Error: No MCP server named '$1' found." >&2; exit 1; }
    echo "$1"
    awk -v h="[mcp_servers.$1]" '
      $0 == h { in_blk = 1; next }
      /^\[/ { in_blk = 0 }
      in_blk && /^tool_timeout_sec[[:space:]]*=/ {
        sub(/^tool_timeout_sec[[:space:]]*=[[:space:]]*/, "")
        print "  tool_timeout_sec: " $0
      }
    ' "$cfg"
    ;;
  remove)
    awk -v h="[mcp_servers.$1]" '/^\[/{skip = ($0 == h)} !skip' "$cfg" > "$cfg.tmp" && mv "$cfg.tmp" "$cfg"
    echo "Removed global MCP server '$1'."
    ;;
  *) exit 64 ;;
esac
SH
}

# CLI falsa do GitHub: autenticação configurável; download copia de $FAKE_DIST.
make_gh_shim() {
  write_shim "$1" <<'SH'
#!/bin/sh
echo "gh :: $*" >> "$FAKE_LOG"
case "$1" in
  auth)
    if [ "${FAKE_GH_AUTH:-ok}" = ok ]; then exit 0; fi
    echo "You are not logged into any GitHub hosts." >&2
    exit 1
    ;;
  release)
    [ "$2" = download ] || exit 64
    shift 3
    dir=""
    pats=""
    while [ $# -gt 0 ]; do
      case "$1" in
        -D) dir="$2"; shift 2 ;;
        -p) pats="$pats $2"; shift 2 ;;
        -R) shift 2 ;;
        *) shift ;;
      esac
    done
    for p in $pats; do cp "$FAKE_DIST/$p" "$dir/" || exit 1; done
    ;;
  *) exit 64 ;;
esac
SH
}

# Binário falso do govbr-mcp. Variantes: rc3 (sem --automate-cnis), automate, rc4 (stdout + exit 0), multiline_nested, mudo.
make_fake_binary() { # $1 destino, $2 nome, $3 versão, $4 variante, $5 marcador
  local dest="$1" name="$2" ver="$3" variant="$4" marker="${5:-}" usage help_cmd init_lines
  usage="uso: govbr-mcp [--browse] [--cnis-pdf CAMINHO | --pick-cnis]"
  help_cmd="echo \"$usage\" >&2; exit 2"
  if [ "$variant" = automate ]; then
    usage="uso: govbr-mcp [--browse] [--automate-cnis] [--cnis-pdf CAMINHO | --pick-cnis]"
    help_cmd="echo \"$usage\" >&2; exit 2"
  elif [ "$variant" = rc4 ] || [ "$variant" = multiline_nested ]; then
    usage="uso: govbr-mcp [--browse] [--automate-cnis] [--cnis-pdf CAMINHO | --pick-cnis]"
    help_cmd="echo \"$usage\"; exit 0"
  fi
  if [ "$variant" = mudo ]; then
    write_shim "$dest" <<'SH'
#!/bin/sh
exit 0
SH
    return 0
  fi
  if [ "$variant" = multiline_nested ]; then
    init_lines=$(cat <<EOF_INNER
printf '%s\n' 'log: iniciando servidor (linha nao json)'
printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/progress","params":{"msg":"ok"}}'
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"$name","meta":{"nested":"a}b","version":"0.0"},"version":"$ver"},"instructions":"teste"}}'
EOF_INNER
)
  else
    init_lines="printf '%s\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"$name\",\"version\":\"$ver\"},\"instructions\":\"teste\"}}'"
  fi
  cat > "$dest" <<EOF
#!/bin/sh
# binário falso ($marker)
case "\${1:-}" in
  --help|-h) $help_cmd ;;
esac
read -r _req || exit 0
$init_lines
EOF
  chmod 755 "$dest"
}

new_env() {
  T="$(mktemp -d "$WORK/case.XXXX")"
  H="$T/home"
  ROOT="$T/root"
  DIST="$T/dist"
  LOG="$T/calls.log"
  mkdir -p "$H/.config" "$H/.codex" "$H/.claude" "$H/.local/share" "$DIST" "$T/bin"
  : > "$LOG"
  make_claude_shim "$T/bin/claude"
  make_codex_shim "$T/bin/codex"
  make_gh_shim "$T/bin/gh"
  write_shim "$T/bin/browse" <<'SH'
#!/bin/sh
echo "browse :: $*" >> "$FAKE_LOG"
SH
  export HOME="$H" XDG_CONFIG_HOME="$H/.config" XDG_DATA_HOME="$H/.local/share" \
    CODEX_HOME="$H/.codex" CLAUDE_CONFIG_DIR="$H/.claude" GOVBR_MCP_HOME="$ROOT" \
    FAKE_LOG="$LOG" FAKE_REAL_HOME="$H" FAKE_DIST="$DIST"
  unset FAKE_REHEARSE_FAIL FAKE_GH_AUTH FAKE_CLAUDE_GET_RC FAKE_CLAUDE_GET_ERR FAKE_CLAUDE_UNTRUSTED FAKE_CODEX_GET_ERR
  PATH="$T/bin:$BASE_PATH"
  export PATH
}

arc_name() { printf 'govbr-mcp-%s-x86_64-unknown-linux-gnu.tar.gz' "$1"; }
arc() { printf '%s/%s' "$DIST" "$(arc_name "$1")"; }

# make_archive <versão> <variante> <marcador> [nome] [versão no binário]
make_archive() {
  local ver="$1" variant="$2" marker="$3" name="${4:-govbr-mcp}" binver="${5:-$1}"
  local base="govbr-mcp-$ver-x86_64-unknown-linux-gnu" stage
  stage="$(mktemp -d "$T/stage.XXXX")"
  mkdir -p "$stage/$base/assets"
  make_fake_binary "$stage/$base/govbr-mcp" "$name" "$binver" "$variant" "$marker"
  printf 'LEIA-ME %s\n' "$ver" > "$stage/$base/README.md"
  printf '<svg/>\n' > "$stage/$base/assets/icon.svg"
  tar -czf "$DIST/$base.tar.gz" -C "$stage" "$base"
  (cd "$DIST" && sha256sum "$base.tar.gz" > "$base.tar.gz.sha256")
  rm -rf -- "${stage:?}"
}

# run <args...>: roda o instalador; saída em OUT, código em RC.
run() {
  OUT="$("$INSTALL" "$@" 2>&1)"
  RC=$?
}

install_ver() { # <versão> <variante> <marcador>
  make_archive "$1" "$2" "$3"
  run install "$(arc "$1")"
}

count_lines() { if [ -e "$1" ]; then grep -c '' "$1"; else echo 0; fi; }

case_clean_install() {
  begin "instalação limpa cria versão, current e binário executável"
  new_env
  make_archive 1.0.0-rc.3 rc3 A
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 0
  expect_link "$ROOT/current" 1.0.0-rc.3
  [ -x "$ROOT/current/govbr-mcp" ] || fail "current/govbr-mcp não é executável"
  expect_out "Caminho estável para os clientes"
  expect_no_file "$ROOT/previous"
  if [ "$(ls -A "$ROOT" | sort | tr '\n' ' ')" != "1.0.0-rc.3 current " ]; then
    fail "conteúdo inesperado em $ROOT: $(ls -A "$ROOT" | tr '\n' ' ')"
  fi
  expect_no_log "browse ::"
  end
}

case_reinstall_identical() {
  begin "reinstalar o mesmo arquivo é idempotente"
  new_env
  install_ver 1.0.0-rc.3 rc3 A
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 0
  expect_out "já instalada (binário idêntico)"
  expect_link "$ROOT/current" 1.0.0-rc.3
  expect_no_file "$ROOT/previous"
  end
}

case_same_version_different_content() {
  begin "mesma versão com conteúdo diferente: recusa sem --replace, aceita com --replace"
  new_env
  install_ver 1.0.0-rc.3 rc3 A
  make_archive 1.0.0-rc.3 rc3 B
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "use --replace"
  grep -q -F "(A)" "$ROOT/1.0.0-rc.3/govbr-mcp" || fail "a versão antiga foi alterada sem --replace"
  run install "$(arc 1.0.0-rc.3)" --replace
  expect_rc 0
  grep -q -F "(B)" "$ROOT/1.0.0-rc.3/govbr-mcp" || fail "--replace não trocou o binário"
  expect_link "$ROOT/current" 1.0.0-rc.3
  if ls -A "$ROOT" | grep -q '^\.backup\.'; then fail "sobrou pasta de backup"; fi
  end
}

case_corrupt_archive() {
  begin "arquivo corrompido: checksum não confere e nada é escrito"
  new_env
  make_archive 1.0.0-rc.3 rc3 A
  printf 'lixo' >> "$(arc 1.0.0-rc.3)"
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "checksum não confere"
  expect_root_empty
  end
}

case_missing_sha256() {
  begin "checksum ausente: falha sem escrever nada"
  new_env
  make_archive 1.0.0-rc.3 rc3 A
  rm -f -- "$(arc 1.0.0-rc.3).sha256"
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "arquivo de checksum não encontrado"
  expect_root_empty
  end
}

case_malformed_sha256() {
  begin "checksum malformado (duas linhas, nome errado, não hexadecimal): falha"
  new_env
  make_archive 1.0.0-rc.3 rc3 A
  local sum sumfile hash
  sumfile="$(arc 1.0.0-rc.3).sha256"
  hash="$(cut -c1-64 "$sumfile")"
  printf '%s  %s\n%s  %s\n' "$hash" "$(arc_name 1.0.0-rc.3)" "$hash" "$(arc_name 1.0.0-rc.3)" > "$sumfile"
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "exatamente uma linha"
  printf '%s  %s\n' "$hash" "outro.tar.gz" > "$sumfile"
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "não corresponde ao arquivo"
  sum="$(printf 'z%.0s' $(seq 64))"
  printf '%s  %s\n' "$sum" "$(arc_name 1.0.0-rc.3)" > "$sumfile"
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "checksum malformado"
  expect_root_empty
  end
}

case_rejects_unsafe_members() {
  begin "entradas inseguras (..., link, hardlink, fora do topo) são recusadas sem escrever"
  new_env
  local base="govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu" stage
  stage="$(mktemp -d "$T/unsafe.XXXX")"
  mkdir -p "$stage/$base"
  make_fake_binary "$stage/$base/govbr-mcp" govbr-mcp 1.0.0-rc.3 rc3 unsafe
  echo x > "$stage/$base/ok.txt"
  tar -czf "$DIST/$base.tar.gz" -C "$stage" --transform "s,^$base/ok.txt\$,$base/../evil," "$base" 2>/dev/null
  (cd "$DIST" && sha256sum "$base.tar.gz" > "$base.tar.gz.sha256")
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "caminho inseguro"
  expect_root_empty

  make_archive 1.0.0-rc.3 rc3 unsafe
  stage="$(mktemp -d "$T/unsafe2.XXXX")"
  mkdir -p "$stage/$base"
  make_fake_binary "$stage/$base/govbr-mcp" govbr-mcp 1.0.0-rc.3 rc3 unsafe
  ln -s /etc/passwd "$stage/$base/atalho"
  tar -czf "$DIST/$base.tar.gz" -C "$stage" "$base"
  (cd "$DIST" && sha256sum "$base.tar.gz" > "$base.tar.gz.sha256")
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "tipo de entrada recusado"
  expect_root_empty

  stage="$(mktemp -d "$T/unsafe3.XXXX")"
  mkdir -p "$stage/$base"
  make_fake_binary "$stage/$base/govbr-mcp" govbr-mcp 1.0.0-rc.3 rc3 unsafe
  ln "$stage/$base/govbr-mcp" "$stage/$base/hl"
  tar -czf "$DIST/$base.tar.gz" -C "$stage" "$base"
  (cd "$DIST" && sha256sum "$base.tar.gz" > "$base.tar.gz.sha256")
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "tipo de entrada recusado"
  expect_root_empty

  stage="$(mktemp -d "$T/unsafe4.XXXX")"
  mkdir -p "$stage/$base" "$stage/outro"
  make_fake_binary "$stage/$base/govbr-mcp" govbr-mcp 1.0.0-rc.3 rc3 unsafe
  echo x > "$stage/outro/evil"
  tar -czf "$DIST/$base.tar.gz" -C "$stage" "$base" outro
  (cd "$DIST" && sha256sum "$base.tar.gz" > "$base.tar.gz.sha256")
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "fora da pasta"
  expect_root_empty
  expect_no_file "$T/evil"
  end
}

case_wrong_server_info() {
  begin "serverInfo com versão ou nome errados é recusado"
  new_env
  make_archive 1.0.0-rc.3 rc3 C govbr-mcp 9.9.9
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "não confere com 1.0.0-rc.3"
  expect_root_empty
  make_archive 1.0.0-rc.3 rc3 C outro-nome 1.0.0-rc.3
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "nome de servidor inesperado"
  expect_root_empty
  end
}

case_binary_silent() {
  begin "binário que não responde ao initialize é recusado"
  new_env
  make_archive 1.0.0-rc.3 mudo D
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "não respondeu ao initialize"
  expect_out "glibc é 2.39 ou mais recente"
  expect_out "$INSTALL doctor"
  expect_root_empty
  end
}

case_install_and_rollback() {
  begin "instala duas versões e volta com rollback"
  new_env
  install_ver 1.0.0-rc.2 rc3 X
  install_ver 1.0.0-rc.3 rc3 Y
  expect_rc 0
  expect_link "$ROOT/current" 1.0.0-rc.3
  expect_link "$ROOT/previous" 1.0.0-rc.2
  run rollback
  expect_rc 0
  expect_out "Versão atual: 1.0.0-rc.2 (anterior: 1.0.0-rc.3)"
  expect_link "$ROOT/current" 1.0.0-rc.2
  expect_link "$ROOT/previous" 1.0.0-rc.3
  end
}

case_rollback_without_previous() {
  begin "rollback sem versão anterior falha"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  run rollback
  expect_rc 1
  expect_out "não há versão anterior"
  end
}

case_uninstall_default() {
  begin "uninstall sem argumento remove a atual e volta para a anterior"
  new_env
  install_ver 1.0.0-rc.2 rc3 X
  install_ver 1.0.0-rc.3 rc3 Y
  run uninstall
  expect_rc 0
  expect_link "$ROOT/current" 1.0.0-rc.2
  expect_no_file "$ROOT/previous"
  expect_no_file "$ROOT/1.0.0-rc.3"
  expect_file "$ROOT/1.0.0-rc.2/govbr-mcp"
  expect_out "Configurações de clientes não foram alteradas"
  expect_out "claude mcp remove --scope user govbr"
  expect_out "codex mcp remove govbr"
  end
}

case_uninstall_version() {
  begin "uninstall <versão> remove só a versão indicada"
  new_env
  install_ver 1.0.0-rc.2 rc3 X
  install_ver 1.0.0-rc.3 rc3 Y
  run uninstall 1.0.0-rc.2
  expect_rc 0
  expect_no_file "$ROOT/1.0.0-rc.2"
  expect_no_file "$ROOT/previous"
  expect_link "$ROOT/current" 1.0.0-rc.3
  run uninstall 1.0.0-rc.9
  expect_rc 1
  end
}

case_uninstall_all() {
  begin "uninstall --all remove a instalação inteira"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  run uninstall --all
  expect_rc 0
  expect_no_file "$ROOT"
  expect_out "claude mcp remove --scope user govbr"
  expect_out "codex mcp remove govbr"
  end
}

case_uninstall_all_refuses_unknown() {
  begin "uninstall --all recusa pasta com arquivos que não são do instalador"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  echo "meu arquivo" > "$ROOT/notas.txt"
  run uninstall --all
  expect_rc 1
  expect_out "não é do instalador: notas.txt"
  expect_file "$ROOT/notas.txt"
  expect_file "$ROOT/1.0.0-rc.3/govbr-mcp"
  end
}

case_doctor_rc3() {
  begin "doctor em binário sem automação: orientação guiada, código 0"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  run doctor
  expect_rc 0
  expect_out "não suportada por esta versão (orientação guiada)"
  expect_out "browse status"
  expect_out "Pronto: o núcleo está ok."
  expect_no_log "browse ::"
  end
}

case_doctor_automation() {
  begin "doctor em binário com --automate-cnis: automação disponível"
  new_env
  install_ver 1.0.0-rc.3 automate Y
  run doctor
  expect_rc 0
  expect_out "automação do navegador: disponível (--automate-cnis)"
  end
}

case_doctor_never_runs_browse() {
  begin "doctor sem browse no PATH: informa ausência e omite dica browse status"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  rm -f -- "$T/bin/browse"
  run doctor
  expect_rc 0
  expect_out "ausente browse"
  expect_no_out "browse status"
  expect_no_log "browse ::"
  end
}

case_doctor_nothing_installed() {
  begin "doctor sem nenhuma instalação falha"
  new_env
  run doctor
  expect_rc 1
  expect_out "nenhuma versão instalada"
  end
}

case_client_claude_install() {
  begin "client claude: ensaio em casa temporária antes da escrita real"
  new_env
  install_ver 1.0.0-rc.3 automate Y
  run client claude --pick-cnis
  expect_rc 0
  expect_out "Registrado em claude como 'govbr'"
  local bin="$ROOT/current/govbr-mcp"
  if [ "$(cat "$H/.claude/servers.txt" 2>/dev/null)" != "govbr $bin --pick-cnis" ]; then
    fail "config real incorreta: $(cat "$H/.claude/servers.txt" 2>/dev/null)"
  fi
  expect_log "claude HOME=$H CLAUDE_CONFIG_DIR=$H/.claude :: mcp add --scope user govbr -- $bin --pick-cnis"
  local first second
  first="$(grep -F ':: mcp add' "$LOG" | sed -n 1p)"
  second="$(grep -F ':: mcp add' "$LOG" | sed -n 2p)"
  if [ "$(grep -c -F ':: mcp add' "$LOG")" != 2 ]; then fail "esperava ensaio + escrita real (2 adds)"; fi
  case "$first" in *"CLAUDE_CONFIG_DIR=$H/.claude ::"*) fail "o primeiro add não foi o ensaio" ;; esac
  case "$second" in *"CLAUDE_CONFIG_DIR=$H/.claude ::"*) ;; *) fail "o segundo add não foi o real" ;; esac
  expect_out "MCP_TOOL_TIMEOUT=150000"
  end
}

case_client_claude_existing() {
  begin "client claude: entrada existente é recusada; --replace remove e recria"
  new_env
  install_ver 1.0.0-rc.3 automate Y
  run client claude
  expect_rc 0
  run client claude
  expect_rc 1
  expect_out "use --replace"
  expect_no_log "mcp remove"
  if [ "$(count_lines "$H/.claude/servers.txt")" != 1 ]; then fail "a entrada foi duplicada"; fi
  run client claude --replace --pick-cnis
  expect_rc 0
  expect_log "mcp remove --scope user govbr"
  if [ "$(cat "$H/.claude/servers.txt")" != "govbr $ROOT/current/govbr-mcp --pick-cnis" ]; then
    fail "--replace não gravou a configuração nova: $(cat "$H/.claude/servers.txt")"
  fi
  end
}

case_client_dry_run() {
  begin "client --dry-run só imprime os comandos"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  run client claude --dry-run
  expect_rc 0
  expect_out "Real: claude mcp add --scope user govbr -- $ROOT/current/govbr-mcp"
  expect_no_log "claude "
  expect_no_file "$H/.claude/servers.txt"
  run client claude --dry-run --replace
  expect_rc 0
  expect_out "Real (se já existir): claude mcp remove --scope user govbr"
  expect_out "Real: claude mcp add --scope user govbr -- $ROOT/current/govbr-mcp"
  expect_no_log "claude "
  expect_no_file "$H/.claude/servers.txt"
  end
}

case_client_print() {
  begin "client print imprime JSON e não escreve nada"
  new_env
  install_ver 1.0.0-rc.2 rc3 Z
  run client print --automate-cnis
  expect_rc 1
  expect_out "não suporta automação do navegador"
  install_ver 1.0.0-rc.3 automate Y
  run client print --browse
  expect_rc 0
  expect_out "\"command\":\"$ROOT/current/govbr-mcp\""
  expect_out "\"args\":[\"--browse\"]"
  run client print --automate-cnis
  expect_rc 0
  expect_out "\"args\":[\"--automate-cnis\"]"
  run client print --pick-cnis
  expect_rc 0
  expect_out "\"args\":[\"--pick-cnis\"]"
  rm -f -- "$T/bin/browse"
  run client print --browse
  expect_rc 0
  expect_out "\"args\":[\"--browse\"]"
  if command -v python3 >/dev/null 2>&1; then
    python3 -I -c 'import json, sys; d = json.loads(sys.stdin.read()); assert d["mcpServers"]["govbr"]["args"] == ["--browse"]' <<< "$OUT" || fail "client print --browse não produziu JSON puro válido: $OUT"
  fi
  run client print --automate-cnis
  expect_rc 0
  expect_out "\"args\":[\"--automate-cnis\"]"
  if command -v python3 >/dev/null 2>&1; then
    python3 -I -c 'import json, sys; d = json.loads(sys.stdin.read()); assert d["mcpServers"]["govbr"]["args"] == ["--automate-cnis"]' <<< "$OUT" || fail "client print --automate-cnis não produziu JSON puro válido: $OUT"
  fi
  expect_no_log "claude"
  expect_no_log "codex"
  expect_no_file "$H/.claude/servers.txt"
  expect_no_file "$H/.codex/config.toml"
  end
}

case_client_dry_run_missing_browse() {
  begin "client --dry-run sem browse no PATH avisa e sai com 0 sem chamar cliente"
  new_env
  install_ver 1.0.0-rc.4 rc4 Y
  rm -f -- "$T/bin/browse"
  run client claude --dry-run --automate-cnis
  expect_rc 0
  expect_out "Aviso:"
  expect_out "browse"
  expect_no_log "claude "
  expect_no_file "$H/.claude/servers.txt"
  run client codex --dry-run --browse
  expect_rc 0
  expect_out "Aviso:"
  expect_out "browse"
  expect_no_log "codex "
  expect_no_file "$H/.codex/config.toml"
  end
}

case_client_automate_refused_rc3() {
  begin "--automate-cnis em binário RC3: recusa e não escreve nada"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  run client codex --automate-cnis
  expect_rc 1
  expect_out "não suporta automação do navegador"
  expect_out "Nada foi escrito"
  expect_no_log "codex"
  expect_no_file "$H/.codex/config.toml"
  end
}

case_client_browse_missing() {
  begin "--browse e --automate-cnis sem browse no PATH: recusa antes de escrever"
  new_env
  install_ver 1.0.0-rc.3 automate Y
  rm -f -- "$T/bin/browse"
  run client claude --browse
  expect_rc 1
  expect_out "precisam do navegador 'browse' no PATH"
  run client claude --automate-cnis
  expect_rc 1
  run client codex --browse
  expect_rc 1
  expect_out "precisam do navegador 'browse' no PATH"
  run client codex --automate-cnis
  expect_rc 1
  expect_no_log "mcp add"
  expect_no_file "$H/.claude/servers.txt"
  expect_no_file "$H/.codex/config.toml"
  end
}

case_client_codex() {
  begin "client codex: escreve em config.toml com ensaio e verifica com get"
  new_env
  install_ver 1.0.0-rc.3 automate Y
  run client codex --pick-cnis
  expect_rc 0
  expect_out "tool_timeout_sec = 150"
  grep -q -F "[mcp_servers.govbr]" "$H/.codex/config.toml" || fail "bloco [mcp_servers.govbr] ausente"
  grep -q -F "args = [\"--pick-cnis\"]" "$H/.codex/config.toml" || fail "args incorretos no config.toml"
  expect_log "codex HOME=$H CODEX_HOME=$H/.codex :: mcp add govbr -- $ROOT/current/govbr-mcp --pick-cnis"
  if ! grep -q -F "CODEX_HOME=$H/.codex ::" <(grep -F ':: mcp add' "$LOG" | sed -n 2p); then
    fail "o segundo add do codex não usou o CODEX_HOME real"
  fi
  if [ "$(grep -c -F ':: mcp add' "$LOG")" != 2 ]; then fail "esperava ensaio + escrita real (2 adds)"; fi
  if ! grep -F ':: mcp add' "$LOG" | sed -n 1p | grep -q -v -F "CODEX_HOME=$H/.codex ::"; then
    fail "o primeiro add do codex não foi o ensaio"
  fi
  run client codex --replace
  expect_rc 0
  if [ "$(grep -c -F '[mcp_servers.govbr]' "$H/.codex/config.toml")" != 1 ]; then
    fail "--replace deixou o bloco duplicado"
  fi
  expect_log "codex HOME=$H CODEX_HOME=$H/.codex :: mcp remove govbr"
  end
}

case_rehearsal_failure_protects_real() {
  begin "se o ensaio falha, a configuração real não é tocada"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  export FAKE_REHEARSE_FAIL=1
  run client claude
  expect_rc 1
  expect_out "a configuração real não foi alterada"
  expect_no_file "$H/.claude/servers.txt"
  expect_no_log "CLAUDE_CONFIG_DIR=$H/.claude :: mcp add"
  unset FAKE_REHEARSE_FAIL
  end
}

case_client_without_install() {
  begin "client sem instalação falha sem chamar o cliente"
  new_env
  run client claude
  expect_rc 1
  expect_out "nenhuma versão instalada"
  expect_no_log "claude"
  end
}

case_github_install() {
  begin "github: chama gh com argv correto e instala a release"
  new_env
  make_archive 1.0.0-rc.3 rc3 G
  run github v1.0.0-rc.3
  expect_rc 0
  expect_link "$ROOT/current" 1.0.0-rc.3
  expect_log "gh :: auth status"
  expect_log "gh :: release download v1.0.0-rc.3 -R p4cs-974/govbr-mcp -p $(arc_name 1.0.0-rc.3) -p $(arc_name 1.0.0-rc.3).sha256 -D "
  end
}

case_github_auth_failure() {
  begin "github sem autenticação do gh: falha antes de baixar"
  new_env
  make_archive 1.0.0-rc.3 rc3 G
  export FAKE_GH_AUTH=fail
  run github v1.0.0-rc.3 --repo outro/repo
  expect_rc 1
  expect_out "gh não está autenticado"
  expect_no_log "release download"
  expect_root_empty
  unset FAKE_GH_AUTH
  end
}

case_github_bad_tag() {
  begin "github recusa tag sem v ou com versão inválida"
  new_env
  run github 1.0.0-rc.3
  expect_rc 2
  run github v1.x
  expect_rc 1
  expect_no_log "gh ::"
  end
}

case_refuses_root() {
  begin "recusa rodar como root (EUID 0 simulado por id -u)"
  new_env
  printf '#!/bin/sh\nif [ "$1" = -u ]; then echo 0; else exec /usr/bin/id "$@"; fi\n' > "$T/bin/id"
  chmod 755 "$T/bin/id"
  run install "$(arc 1.0.0-rc.3)"
  expect_rc 1
  expect_out "não execute o instalador como root"
  expect_root_empty
  end
}

case_usage_and_unknown() {
  begin "ajuda sai com 0; uso incorreto sai com 2"
  new_env
  run --help
  expect_rc 0
  expect_out "Uso:"
  run bogus
  expect_rc 2
  run install
  expect_rc 2
  run install /nao/existe.tar.gz
  expect_rc 1
  end
}

case_unexpected_archive_name() {
  begin "nome de arquivo fora do padrão é recusado"
  new_env
  make_archive 1.0.0-rc.3 rc3 A
  mv "$(arc 1.0.0-rc.3)" "$DIST/outro.tar.gz"
  mv "$(arc 1.0.0-rc.3).sha256" "$DIST/outro.tar.gz.sha256"
  run install "$DIST/outro.tar.gz"
  expect_rc 1
  expect_out "nome de arquivo inesperado"
  expect_root_empty
  end
}

case_client_claude_automate() {
  begin "client claude --automate-cnis exige binário compatível com browse no PATH"
  new_env
  install_ver 1.0.0-rc.2 rc3 X
  run client claude --automate-cnis
  expect_rc 1
  expect_out "não suporta automação do navegador"
  expect_no_log "claude"
  expect_no_file "$H/.claude/servers.txt"
  install_ver 1.0.0-rc.3 automate Y
  run client claude --automate-cnis
  expect_rc 0
  expect_out "Registrado em claude como 'govbr'"
  if [ "$(cat "$H/.claude/servers.txt" 2>/dev/null)" != "govbr $ROOT/current/govbr-mcp --automate-cnis" ]; then
    fail "config real incorreta: $(cat "$H/.claude/servers.txt" 2>/dev/null)"
  fi
  end
}

case_install_custom_sha256() {
  begin "install --sha256 usa arquivo de checksum explícito"
  new_env
  make_archive 1.0.0-rc.3 rc3 A
  mv "$(arc 1.0.0-rc.3).sha256" "$T/custom.sha256"
  run install "$(arc 1.0.0-rc.3)" --sha256 "$T/custom.sha256"
  expect_rc 0
  expect_link "$ROOT/current" 1.0.0-rc.3
  end
}

case_client_custom_name() {
  begin "client claude --name e client print --name usam nome personalizado"
  new_env
  install_ver 1.0.0-rc.3 rc3 Y
  run client print --name meu-govbr
  expect_rc 0
  expect_out '"meu-govbr":{"command":"'"$ROOT"'/current/govbr-mcp","args":[]}'
  run client claude --name meu-govbr
  expect_rc 0
  expect_out "Registrado em claude como 'meu-govbr'"
  expect_out "claude mcp remove --scope user meu-govbr"
  if [ "$(cat "$H/.claude/servers.txt" 2>/dev/null)" != "meu-govbr $ROOT/current/govbr-mcp" ]; then
    fail "config real incorreta: $(cat "$H/.claude/servers.txt" 2>/dev/null)"
  fi
  end
}

case_reinstall_switches_current_back() {
  begin "reinstalar versão já presente troca current de volta e atualiza previous"
  new_env
  install_ver 1.0.0-rc.2 rc3 X
  install_ver 1.0.0-rc.3 rc3 Y
  expect_link "$ROOT/current" 1.0.0-rc.3
  expect_link "$ROOT/previous" 1.0.0-rc.2
  run install "$(arc 1.0.0-rc.2)"
  expect_rc 0
  expect_out "já instalada (binário idêntico)"
  expect_link "$ROOT/current" 1.0.0-rc.2
  expect_link "$ROOT/previous" 1.0.0-rc.3
  end
}

case_uninstall_all_refuses_symlink() {
  begin "uninstall --all recusa raiz que é symlink"
  new_env
  mkdir -p "$T/real_root"
  ln -s "$T/real_root" "$T/sym_root"
  GOVBR_MCP_HOME="$T/sym_root" run uninstall --all
  expect_rc 1
  expect_out "não é uma pasta"
  expect_file "$T/real_root"
  end
}

case_relative_root_normalized() {
  begin "GOVBR_MCP_HOME relativo com barra final gera caminho absoluto normalizado"
  new_env
  make_archive 1.0.0-rc.3 rc3 A
  OUT="$(cd "$T" && GOVBR_MCP_HOME="rel-root/" "$INSTALL" install "$(arc 1.0.0-rc.3)" 2>&1)"
  RC=$?
  expect_rc 0
  OUT="$(cd "$T" && GOVBR_MCP_HOME="rel-root/" "$INSTALL" client print 2>&1)"
  RC=$?
  expect_rc 0
  expect_out "\"command\":\"$T/rel-root/current/govbr-mcp\""
  end
}

case_probe_server_multiline_nested() {
  begin "probe_server aceita linha não-JSON inicial e serverInfo com objetos aninhados (com e sem python3)"
  new_env
  make_archive 1.0.0-rc.4 multiline_nested P
  run install "$(arc 1.0.0-rc.4)"
  expect_rc 0
  expect_link "$ROOT/current" 1.0.0-rc.4

  local nopy="$T/nopy"
  mkdir -p "$nopy"
  ln -sf -t "$nopy" /bin/* /usr/bin/* 2>/dev/null || true
  rm -f -- "$nopy/python3" "$nopy/claude" "$nopy/codex" "$nopy/gh" "$nopy/browse"
  OUT="$(env PATH="$T/bin:$nopy" "$INSTALL" install "$(arc 1.0.0-rc.4)" --replace 2>&1)"
  RC=$?
  expect_rc 0
  expect_link "$ROOT/current" 1.0.0-rc.4
  end
}

case_0644_runnable_hints() {
  begin "cópia 0644 executada com bash imprime dicas executáveis com bash"
  new_env
  make_archive 1.0.0-rc.4 rc4 H
  cp -- "$INSTALL" "$T/install-0644.sh"
  chmod 0644 "$T/install-0644.sh"
  OUT="$(bash "$T/install-0644.sh" install "$(arc 1.0.0-rc.4)" 2>&1)"
  RC=$?
  expect_rc 0
  expect_out "bash $T/install-0644.sh doctor"
  expect_out "bash $T/install-0644.sh client claude"
  end
}

case_client_automate_timeout_hints() {
  begin "client --automate-cnis (sozinho e com --pick-cnis) imprime dicas de timeout de 180 s"
  new_env
  install_ver 1.0.0-rc.4 rc4 T
  run client claude --automate-cnis
  expect_rc 0
  expect_out "MCP_TOOL_TIMEOUT=180000"
  expect_out "180"
  expect_out "automação"
  run client codex --automate-cnis
  expect_rc 0
  expect_out "tool_timeout_sec = 180"
  expect_out "[mcp_servers.govbr]"
  expect_out "$H/.codex/config.toml"
  expect_out "automação"
  run client claude --replace --automate-cnis --pick-cnis
  expect_rc 0
  expect_out "MCP_TOOL_TIMEOUT=180000"
  expect_out "automação"
  expect_out "seletor"
  run client codex --replace --automate-cnis --pick-cnis
  expect_rc 0
  expect_out "tool_timeout_sec = 180"
  expect_out "automação"
  expect_out "seletor"
  end
}

case_safe_root_and_unset_home() {
  begin "recusa GOVBR_MCP_HOME=\$HOME/. e uninstall --all funciona sem HOME definido"
  new_env
  make_archive 1.0.0-rc.4 rc4 S
  GOVBR_MCP_HOME="$HOME/." run install "$(arc 1.0.0-rc.4)"
  expect_rc 1
  expect_out "caminho de instalação inseguro"
  expect_file "$H/.config"
  GOVBR_MCP_HOME="$HOME/." run uninstall --all
  expect_rc 1
  expect_out "caminho de instalação inseguro"
  expect_file "$H/.config"

  run install "$(arc 1.0.0-rc.4)"
  expect_rc 0
  OUT="$(env -u HOME GOVBR_MCP_HOME="$ROOT" PATH="$PATH" "$INSTALL" uninstall --all 2>&1)"
  RC=$?
  expect_rc 0
  expect_no_file "$ROOT"
  end
}

case_replace_same_binary_updates_docs() {
  begin "install --replace substitui mesmo quando o SHA do binário é idêntico"
  new_env
  local base="govbr-mcp-1.0.0-rc.4-x86_64-unknown-linux-gnu" stage
  stage="$(mktemp -d "$T/rep1.XXXX")"
  mkdir -p "$stage/$base/assets" "$stage/$base/docs"
  make_fake_binary "$stage/$base/govbr-mcp" govbr-mcp 1.0.0-rc.4 rc4 SAME
  printf 'doc antigo\n' > "$stage/$base/README.md"
  printf 'auto antigo\n' > "$stage/$base/docs/automation.md"
  printf '<svg/>\n' > "$stage/$base/assets/icon.svg"
  tar -czf "$DIST/$base.tar.gz" -C "$stage" "$base"
  (cd "$DIST" && sha256sum "$base.tar.gz" > "$base.tar.gz.sha256")
  rm -rf -- "${stage:?}"

  run install "$(arc 1.0.0-rc.4)"
  expect_rc 0

  stage="$(mktemp -d "$T/rep2.XXXX")"
  mkdir -p "$stage/$base/assets" "$stage/$base/docs"
  make_fake_binary "$stage/$base/govbr-mcp" govbr-mcp 1.0.0-rc.4 rc4 SAME
  printf 'doc novo\n' > "$stage/$base/README.md"
  printf 'auto novo\n' > "$stage/$base/docs/automation.md"
  printf '<svg/>\n' > "$stage/$base/assets/icon.svg"
  tar -czf "$DIST/$base.tar.gz" -C "$stage" "$base"
  (cd "$DIST" && sha256sum "$base.tar.gz" > "$base.tar.gz.sha256")
  rm -rf -- "${stage:?}"

  run install "$(arc 1.0.0-rc.4)" --replace
  expect_rc 0
  expect_no_out "já instalada (binário idêntico)"
  grep -q -F "doc novo" "$ROOT/1.0.0-rc.4/README.md" || fail "--replace não atualizou README.md"
  grep -q -F "auto novo" "$ROOT/1.0.0-rc.4/docs/automation.md" || fail "--replace não atualizou docs/automation.md"
  end
}

case_subcommand_help() {
  begin "doctor --help e rollback --help saem com 0"
  new_env
  run doctor --help
  expect_rc 0
  expect_out "Uso:"
  run rollback --help
  expect_rc 0
  expect_out "Uso:"
  end
}

case_rc3_vs_rc4_usage_detection() {
  begin "detecção de --help funciona em RC3 (stderr, saída 2) e RC4 (stdout, saída 0)"
  new_env
  install_ver 1.0.0-rc.3 rc3 R3
  run doctor
  expect_rc 0
  expect_out "não suportada por esta versão (orientação guiada)"
  run client print --automate-cnis
  expect_rc 1
  expect_out "não suporta automação do navegador"

  install_ver 1.0.0-rc.4 rc4 R4
  run doctor
  expect_rc 0
  expect_out "automação do navegador: disponível (--automate-cnis)"
  run client print --automate-cnis
  expect_rc 0
  expect_out '"args":["--automate-cnis"]'
  end
}

# Instala shims sensíveis a job control de TTY para testar regressão sob PTY controlador real.
make_tty_sensitive_shims() {
  cat > "$T/bin/claude" <<'PY'
#!/usr/bin/env python3
import os, sys, termios

def check_tty():
    if os.isatty(0):
        # Força operação real de TTY se stdin fosse um TTY (unfixed pararia com SIGTTIN/SIGTTOU).
        attrs = termios.tcgetattr(0)
        termios.tcsetattr(0, termios.TCSANOW, attrs)
        sys.stderr.write("erro: stdin não deveria ser um TTY\n")
        sys.exit(90)
    for fd in (1, 2):
        if os.isatty(fd):
            # Verifica grupo de foreground real e executa tcsetattr no TTY controlador.
            if os.tcgetpgrp(fd) != os.getpgrp():
                sys.stderr.write("erro: processo em background no TTY\n")
                sys.exit(91)
            attrs = termios.tcgetattr(fd)
            termios.tcsetattr(fd, termios.TCSANOW, attrs)

check_tty()
with open(os.environ["FAKE_LOG"], "a") as lf:
    lf.write(f"claude-tty CLAUDE_CONFIG_DIR={os.environ['CLAUDE_CONFIG_DIR']} :: {' '.join(sys.argv[1:])}\n")

st = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "servers.txt")
args = sys.argv[1:]
if len(args) < 2 or args[0] != "mcp":
    sys.exit(64)
sub, rest = args[1], args[2:]
if sub == "add":
    if len(rest) >= 2 and rest[0] == "--scope":
        rest = rest[2:]
    name = rest[0]
    rest = rest[1:]
    if rest and rest[0] == "--":
        rest = rest[1:]
    with open(st, "a") as f:
        f.write(f"{name} {' '.join(rest)}\n")
    print(f"Added stdio MCP server {name} to user config")
elif sub == "get":
    name = rest[0]
    lines = open(st).read().splitlines() if os.path.exists(st) else []
    found = [ln for ln in lines if ln.startswith(name + " ")]
    if not found:
        sys.stderr.write(f'No MCP server named "{name}"\n')
        sys.exit(1)
    print(f"{name}: {found[0]}")
elif sub == "remove":
    if len(rest) >= 2 and rest[0] == "--scope":
        rest = rest[2:]
    name = rest[0]
    lines = open(st).read().splitlines() if os.path.exists(st) else []
    with open(st, "w") as f:
        for ln in lines:
            if not ln.startswith(name + " "):
                f.write(ln + "\n")
    print(f"Removed MCP server {name} from user config")
else:
    sys.exit(64)
PY
  chmod 755 "$T/bin/claude"

  cat > "$T/bin/codex" <<'PY'
#!/usr/bin/env python3
import os, sys, termios

if os.isatty(0):
    attrs = termios.tcgetattr(0)
    termios.tcsetattr(0, termios.TCSANOW, attrs)
    sys.stderr.write("erro: stdin não deveria ser um TTY\n")
    sys.exit(90)
for fd in (1, 2):
    if os.isatty(fd):
        if os.tcgetpgrp(fd) != os.getpgrp():
            sys.stderr.write("erro: processo em background no TTY\n")
            sys.exit(91)
        attrs = termios.tcgetattr(fd)
        termios.tcsetattr(fd, termios.TCSANOW, attrs)

with open(os.environ["FAKE_LOG"], "a") as lf:
    lf.write(f"codex-tty CODEX_HOME={os.environ['CODEX_HOME']} :: {' '.join(sys.argv[1:])}\n")

cfg = os.path.join(os.environ["CODEX_HOME"], "config.toml")
args = sys.argv[1:]
if len(args) < 2 or args[0] != "mcp":
    sys.exit(64)
sub, rest = args[1], args[2:]
if sub == "add":
    name = rest[0]
    rest = rest[1:]
    if rest and rest[0] == "--":
        rest = rest[1:]
    cmd, cmd_args = rest[0], rest[1:]
    args_str = ", ".join(f'"{a}"' for a in cmd_args)
    with open(cfg, "a") as f:
        f.write(f'\n[mcp_servers.{name}]\ncommand = "{cmd}"\nargs = [{args_str}]\n')
    print(f"Added global MCP server '{name}'.")
elif sub == "get":
    name = rest[0]
    txt = open(cfg).read() if os.path.exists(cfg) else ""
    if f"[mcp_servers.{name}]\n" not in txt:
        sys.stderr.write(f"Error: No MCP server named '{name}' found.\n")
        sys.exit(1)
    print(name)
elif sub == "remove":
    name = rest[0]
    lines = open(cfg).read().splitlines() if os.path.exists(cfg) else []
    out_lines, skip = [], False
    for ln in lines:
        if ln.startswith("["):
            skip = (ln == f"[mcp_servers.{name}]")
        if not skip:
            out_lines.append(ln)
    with open(cfg, "w") as f:
        f.write("\n".join(out_lines) + ("\n" if out_lines else ""))
    print(f"Removed global MCP server '{name}'.")
else:
    sys.exit(64)
PY
  chmod 755 "$T/bin/codex"
}

case_client_controlling_pty() {
  begin "client claude, claude --replace e codex sob PTY controlador real não sofrem SIGTTIN/SIGTTOU"
  new_env
  install_ver 1.0.0-rc.4 rc4 PTY
  make_tty_sensitive_shims
  local py_out
  py_out="$(python3 -I - "$INSTALL" <<'PY' 2>&1
import fcntl, os, pty, select, signal, subprocess, sys, termios, time

install_sh = sys.argv[1]

def run_pty(args):
    master, slave = pty.openpty()
    def setup():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    p = subprocess.Popen(
        [install_sh] + args,
        stdin=slave, stdout=slave, stderr=slave,
        preexec_fn=setup, close_fds=True,
    )
    os.close(slave)
    chunks = []
    t0 = time.time()
    while True:
        rl, _, _ = select.select([master], [], [], 0.2)
        if rl:
            try:
                d = os.read(master, 4096)
                if not d:
                    break
                chunks.append(d.decode("utf-8", errors="replace"))
            except OSError:
                break
        elif p.poll() is not None:
            break
        if time.time() - t0 > 15:
            os.killpg(p.pid, signal.SIGKILL)
            p.wait()
            sys.stderr.write(f"TIMEOUT em {args}\n")
            sys.exit(124)
    rc = p.wait(timeout=5)
    os.close(master)
    return rc, "".join(chunks)

for args in (
    ["client", "claude"],
    ["client", "claude", "--replace", "--pick-cnis"],
    ["client", "codex"],
):
    rc, out = run_pty(args)
    if rc != 0:
        sys.stderr.write(f"FALHA em {args}: rc={rc}\n{out}\n")
        sys.exit(1)
    print(f"OK {args}: rc={rc}")
PY
)"
  RC=$?
  OUT="$py_out"
  expect_rc 0
  if [ "$(cat "$H/.claude/servers.txt" 2>/dev/null)" != "govbr $ROOT/current/govbr-mcp --pick-cnis" ]; then
    fail "config claude incorreta após PTY: $(cat "$H/.claude/servers.txt" 2>/dev/null)"
  fi
  grep -q -F "[mcp_servers.govbr]" "$H/.codex/config.toml" || fail "config codex ausente após PTY"
  end
}

case_client_open_pipe_and_closed_stdin() {
  begin "client claude e codex isolam stdin em pipe aberto e em stdin fechado (<&-)"
  new_env
  install_ver 1.0.0-rc.4 rc4 STDIN
  cat > "$T/bin/claude" <<'PY'
#!/usr/bin/env python3
import os, sys
try:
    os.fstat(0)
except OSError:
    sys.stderr.write("erro: fd 0 inválido\n")
    sys.exit(92)
if os.isatty(0):
    sys.stderr.write("erro: fd 0 é TTY\n")
    sys.exit(90)
if sys.stdin.read() != "":
    sys.stderr.write("erro: stdin não estava em EOF\n")
    sys.exit(93)
st = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "servers.txt")
args = sys.argv[1:]
sub, rest = args[1], args[2:]
if sub == "add":
    if len(rest) >= 2 and rest[0] == "--scope": rest = rest[2:]
    name = rest[0]; rest = rest[1:]
    if rest and rest[0] == "--": rest = rest[1:]
    with open(st, "a") as f: f.write(f"{name} {' '.join(rest)}\n")
elif sub == "get":
    name = rest[0]
    lines = open(st).read().splitlines() if os.path.exists(st) else []
    if not any(ln.startswith(name + " ") for ln in lines):
        sys.stderr.write(f'No MCP server named "{name}"\n')
        sys.exit(1)
    print(name)
elif sub == "remove":
    if len(rest) >= 2 and rest[0] == "--scope": rest = rest[2:]
    name = rest[0]
    lines = open(st).read().splitlines() if os.path.exists(st) else []
    with open(st, "w") as f:
        for ln in lines:
            if not ln.startswith(name + " "): f.write(ln + "\n")
PY
  chmod 755 "$T/bin/claude"
  cat > "$T/bin/codex" <<'PY'
#!/usr/bin/env python3
import os, sys
try:
    os.fstat(0)
except OSError:
    sys.stderr.write("erro: fd 0 inválido\n")
    sys.exit(92)
if os.isatty(0) or sys.stdin.read() != "":
    sys.stderr.write("erro: stdin não isolado\n")
    sys.exit(93)
cfg = os.path.join(os.environ["CODEX_HOME"], "config.toml")
args = sys.argv[1:]
sub, rest = args[1], args[2:]
if sub == "add":
    name = rest[0]; rest = rest[1:]
    if rest and rest[0] == "--": rest = rest[1:]
    with open(cfg, "a") as f: f.write(f'\n[mcp_servers.{name}]\ncommand = "{rest[0]}"\n')
elif sub == "get":
    name = rest[0]
    txt = open(cfg).read() if os.path.exists(cfg) else ""
    if f"[mcp_servers.{name}]\n" not in txt:
        sys.stderr.write(f"Error: No MCP server named '{name}' found.\n")
        sys.exit(1)
    print(name)
elif sub == "remove":
    pass
PY
  chmod 755 "$T/bin/codex"

  # 1) Pipe aberto (escritor não fecha fd nem envia EOF)
  OUT="$(python3 -I - "$INSTALL" <<'PY' 2>&1
import os, subprocess, sys
install_sh = sys.argv[1]
for client in ("claude", "codex"):
    r_fd, w_fd = os.pipe()
    p = subprocess.Popen([install_sh, "client", client], stdin=r_fd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    os.close(r_fd)
    try:
        out, _ = p.communicate(timeout=10)
    except subprocess.TimeoutExpired:
        p.kill(); p.communicate(); os.close(w_fd)
        sys.exit(124)
    os.close(w_fd)
    if p.returncode != 0:
        sys.stderr.write(f"pipe aberto falhou em {client}: rc={p.returncode}\n{out}\n")
        sys.exit(1)
print("OK pipe aberto")
PY
)"
  RC=$?
  expect_rc 0
  expect_file "$H/.claude/servers.txt"
  expect_file "$H/.codex/config.toml"

  # 2) stdin fechado (<&-)
  rm -f -- "$H/.claude/servers.txt" "$H/.codex/config.toml"
  OUT="$("$INSTALL" client claude <&- 2>&1)"
  RC=$?
  expect_rc 0
  expect_out "Registrado em claude como 'govbr'"
  OUT="$("$INSTALL" client codex <&- 2>&1)"
  RC=$?
  expect_rc 0
  expect_out "Registrado em codex como 'govbr'"
  end
}

case_client_get_failure_safety() {
  begin "falha ou timeout em get nunca trata servidor como ausente nem altera config"
  new_env
  install_ver 1.0.0-rc.4 rc4 SAFE
  printf 'govbr /antigo/bin\n' > "$H/.claude/servers.txt"
  printf '\n[mcp_servers.govbr]\ncommand = "/antigo/bin"\n' > "$H/.codex/config.toml"

  # 1) claude mcp get retornando 124 (timeout)
  export FAKE_CLAUDE_GET_RC=124
  run client claude
  expect_rc 1
  expect_out "tempo esgotado"
  expect_out "nenhuma configuração foi alterada"
  run client claude --replace
  expect_rc 1
  expect_out "tempo esgotado"
  expect_no_log "mcp add"
  expect_no_log "mcp remove"
  if [ "$(cat "$H/.claude/servers.txt")" != "govbr /antigo/bin" ]; then
    fail "config claude alterada após timeout em get"
  fi

  # 2) claude mcp get retornando 1 com config corrompida
  export FAKE_CLAUDE_GET_RC=1 FAKE_CLAUDE_GET_ERR=corrupt
  run client claude
  expect_rc 1
  expect_out "não consegui verificar"
  expect_out "nenhuma configuração foi alterada"
  run client claude --replace
  expect_rc 1
  expect_no_log "mcp add"
  expect_no_log "mcp remove"
  if [ "$(cat "$H/.claude/servers.txt")" != "govbr /antigo/bin" ]; then
    fail "config claude alterada após erro de config corrompida"
  fi
  unset FAKE_CLAUDE_GET_RC FAKE_CLAUDE_GET_ERR

  # 3) codex mcp get retornando 1 com erro TOML/bootstrap
  export FAKE_CODEX_GET_ERR=toml
  run client codex
  expect_rc 1
  expect_out "não consegui verificar"
  expect_out "nenhuma configuração foi alterada"
  run client codex --replace
  expect_rc 1
  expect_no_log "mcp add"
  expect_no_log "mcp remove"
  grep -q -F 'command = "/antigo/bin"' "$H/.codex/config.toml" || fail "config codex alterada após erro TOML"
  unset FAKE_CODEX_GET_ERR
  end
}

case_client_codex_replace_timeout_warning() {
  begin "codex --replace avisa sobre descarte de tool_timeout_sec (dry-run e real)"
  new_env
  install_ver 1.0.0-rc.4 rc4 CTO
  run client codex --dry-run --replace
  expect_rc 0
  expect_out "codex mcp remove"
  expect_out "tool_timeout_sec"
  expect_out "[mcp_servers.govbr]"

  run client codex --automate-cnis
  expect_rc 0
  printf 'tool_timeout_sec = 180\n' >> "$H/.codex/config.toml"

  run client codex --replace --automate-cnis
  expect_rc 0
  expect_out "Aviso: --replace recria [mcp_servers.govbr]"
  expect_out "tool_timeout_sec = 180"
  expect_out "restaurar o timeout anterior"
  if grep -q -F "tool_timeout_sec" "$H/.codex/config.toml"; then
    fail "o instalador não deve editar config.toml diretamente"
  fi
  end
}

case_client_claude_trust_explanation() {
  begin "client claude explica registro vs confiança de pasta e nunca grava hasTrustDialogAccepted"
  new_env
  install_ver 1.0.0-rc.4 rc4 TRUST
  export FAKE_CLAUDE_UNTRUSTED=1
  run client claude
  expect_rc 0
  expect_out "Registrado em claude como 'govbr'"
  expect_out "--scope user"
  expect_out "não conecta nem confia pastas automaticamente"
  expect_out "pasta atual ainda não é confiável"
  if grep -rq -F "hasTrustDialogAccepted" "$H"; then
    fail "o instalador nunca deve escrever hasTrustDialogAccepted"
  fi
  unset FAKE_CLAUDE_UNTRUSTED
  end
}

TESTS=(
  case_clean_install
  case_reinstall_identical
  case_same_version_different_content
  case_corrupt_archive
  case_missing_sha256
  case_malformed_sha256
  case_rejects_unsafe_members
  case_wrong_server_info
  case_binary_silent
  case_install_and_rollback
  case_rollback_without_previous
  case_uninstall_default
  case_uninstall_version
  case_uninstall_all
  case_uninstall_all_refuses_unknown
  case_doctor_rc3
  case_doctor_automation
  case_doctor_never_runs_browse
  case_doctor_nothing_installed
  case_client_claude_install
  case_client_claude_existing
  case_client_dry_run
  case_client_dry_run_missing_browse
  case_client_print
  case_client_automate_refused_rc3
  case_client_browse_missing
  case_client_codex
  case_client_controlling_pty
  case_client_open_pipe_and_closed_stdin
  case_client_get_failure_safety
  case_client_codex_replace_timeout_warning
  case_client_claude_trust_explanation
  case_rehearsal_failure_protects_real
  case_client_without_install
  case_github_install
  case_github_auth_failure
  case_github_bad_tag
  case_refuses_root
  case_usage_and_unknown
  case_unexpected_archive_name
  case_client_claude_automate
  case_install_custom_sha256
  case_client_custom_name
  case_reinstall_switches_current_back
  case_uninstall_all_refuses_symlink
  case_relative_root_normalized
  case_probe_server_multiline_nested
  case_0644_runnable_hints
  case_client_automate_timeout_hints
  case_safe_root_and_unset_home
  case_replace_same_binary_updates_docs
  case_subcommand_help
  case_rc3_vs_rc4_usage_detection
)

for t in "${TESTS[@]}"; do
  "$t"
done

printf '1..%d\n' "$N"
if [ "$FAILS" -eq 0 ]; then
  printf '# todos os %d casos passaram\n' "$N"
  exit 0
fi
printf '# %d de %d casos falharam\n' "$FAILS" "$N"
exit 1
