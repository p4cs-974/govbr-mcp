#!/usr/bin/env bash
# Instalador do govbr-mcp (Linux x86-64): instala uma release local ou privada,
# verifica o binário, registra o servidor em clientes sob pedido e desinstala.
set -euo pipefail

readonly TARGET="x86_64-unknown-linux-gnu"
readonly SERVER_NAME="govbr-mcp"
readonly DEFAULT_CLIENT_NAME="govbr"
readonly DEFAULT_REPO="p4cs-974/govbr-mcp"
readonly INIT_REQUEST='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"govbr-mcp-install","version":"0"}}}'
readonly VERSION_RE='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$'
readonly SERVER_INFO_RE='"serverInfo"[[:space:]]*:[[:space:]]*(\{.*)'
readonly NAME_RE='"name"[[:space:]]*:[[:space:]]*"([^"]*)"'
readonly VERSION_JSON_RE='"version"[[:space:]]*:[[:space:]]*"([^"]*)"'

ROOT=""
ROOT_RAW=""
WORK=""
STAGING=""
REHEARSE_DIR=""

die() { printf 'erro: %s\n' "$*" >&2; exit 1; }
self_cmd() {
  if [ -x "$0" ]; then
    printf '%s\n' "$0"
  else
    printf 'bash %s\n' "$0"
  fi
}

usage_error() {
  printf 'uso incorreto: %s\nRode "%s --help" para ver as opções.\n' "$*" "$(self_cmd)" >&2
  exit 2
}

init_root() {
  if [ -n "${GOVBR_MCP_HOME:-}" ]; then
    ROOT="$GOVBR_MCP_HOME"
  elif [ -n "${HOME:-}" ]; then
    ROOT="$HOME/.local/opt/govbr-mcp"
  else
    ROOT=""
    return 0
  fi
  while [ "$ROOT" != "/" ] && [ "${ROOT%/}" != "$ROOT" ]; do
    ROOT="${ROOT%/}"
  done
  [ -n "$ROOT" ] || die "caminho de instalação inválido"
  if [ -L "$ROOT" ]; then
    ROOT_RAW="$ROOT"
  fi
  if command -v readlink >/dev/null 2>&1; then
    ROOT="$(readlink -m -- "$ROOT")"
  else
    case "$ROOT" in
      /*) ;;
      *) ROOT="$PWD/$ROOT" ;;
    esac
  fi
}

check_safe_root() {
  local safe_home=""
  [ -n "$ROOT" ] || die "defina HOME ou GOVBR_MCP_HOME"
  if [ -n "$ROOT_RAW" ] || [ -L "$ROOT" ]; then
    die "$ROOT não é uma pasta (symlink recusado)"
  fi
  if [ -n "${HOME:-}" ]; then
    safe_home="$(readlink -m -- "${HOME}")"
  fi
  case "$ROOT" in
    /) die "caminho de instalação inseguro: $ROOT" ;;
  esac
  if [ -n "$safe_home" ] && [ "$ROOT" = "$safe_home" ]; then
    die "caminho de instalação inseguro: $ROOT"
  fi
}

cleanup() {
  if [ -n "$STAGING" ]; then
    chmod -R u+rwX -- "$STAGING" 2>/dev/null || true
    rm -rf -- "${STAGING:?}"
  fi
  if [ -n "$REHEARSE_DIR" ]; then rm -rf -- "${REHEARSE_DIR:?}"; fi
  if [ -n "$WORK" ]; then rm -rf -- "${WORK:?}"; fi
  return 0
}

usage() {
  local cmd
  cmd="$(self_cmd)"
  cat <<EOF2
Uso: $cmd <comando> [opções]

Comandos:
  install <arquivo.tar.gz> [--sha256 <arquivo.sha256>] [--replace]
        Instala uma release local e a torna a versão atual.
  github <tag> [--repo <dono/repo>] [--replace]
        Baixa uma release privada (tag vX.Y.Z) com a CLI gh e instala.
        Exige 'gh auth login'. O instalador não guarda tokens.
  doctor
        Verifica se esta máquina está pronta. Não altera nada.
  client <claude|codex|print> [--browse] [--pick-cnis] [--automate-cnis]
         [--name govbr] [--replace] [--dry-run]
        Registra o servidor no cliente, depois de um ensaio em casa temporária.
        'print' apenas imprime a configuração JSON.
  rollback
        Troca a versão atual pela anterior.
  uninstall [<versão>|--all]
        Remove a versão atual (ou a indicada). --all remove toda a instalação.

Instalação em: ${ROOT:-(defina HOME ou GOVBR_MCP_HOME)}
O comando install nunca altera configurações de clientes; só 'client claude' ou 'client codex' faz isso.
EOF2
}

require_cmds() {
  local c
  for c in tar gzip sha256sum timeout mktemp ln mv readlink sed grep cut; do
    command -v "$c" >/dev/null 2>&1 || die "comando obrigatório ausente: $c"
  done
}

# Imprime a versão se o nome do arquivo for govbr-mcp-<versão>-<alvo>.tar.gz.
archive_version() {
  local base="$1" prefix="govbr-mcp-" suffix="-$TARGET.tar.gz" v
  case "$base" in
    "$prefix"*"$suffix") ;;
    *) return 1 ;;
  esac
  v="${base#"$prefix"}"
  v="${v%"$suffix"}"
  [[ "$v" =~ $VERSION_RE ]] || return 1
  printf '%s\n' "$v"
}

verify_checksum() { # $1 arquivo, $2 arquivo de checksum, $3 nome esperado (opcional)
  local archive="$1" sumfile="$2" base="${3:-$(basename -- "$1")}" lines line hash actual
  [ -f "$sumfile" ] || die "arquivo de checksum não encontrado: $sumfile"
  lines="$(grep -c '' "$sumfile" || true)"
  [ "$lines" = 1 ] || die "o checksum deve ter exatamente uma linha: $sumfile"
  IFS= read -r line < "$sumfile" || true
  hash="${line%%  *}"
  [[ "$hash" =~ ^[0-9a-f]{64}$ ]] || die "checksum malformado em $sumfile"
  [ "$line" = "$hash  $base" ] || die "o checksum não corresponde ao arquivo $base"
  actual="$(sha256sum < "$archive")"
  actual="${actual%% *}"
  [ "$actual" = "$hash" ] || die "checksum não confere: o arquivo pode estar corrompido"
}

# Recusa links, dispositivos e caminhos fora da pasta de topo esperada.
check_members() { # $1 arquivo, $2 pasta de topo
  local archive="$1" top="$2" i name kind found=0
  local -a names kinds
  tar -tzf "$archive" > "$WORK/names" 2>/dev/null || die "não consigo ler o arquivo (corrompido?)"
  tar -tzvf "$archive" > "$WORK/verbose" 2>/dev/null || die "não consigo ler o arquivo (corrompido?)"
  cut -c1 "$WORK/verbose" > "$WORK/kinds"
  mapfile -t names < "$WORK/names"
  mapfile -t kinds < "$WORK/kinds"
  [ "${#names[@]}" -gt 0 ] || die "o arquivo está vazio"
  [ "${#names[@]}" -eq "${#kinds[@]}" ] || die "a listagem do arquivo é inconsistente"
  for i in "${!names[@]}"; do
    name="${names[$i]}"
    kind="${kinds[$i]}"
    case "$name" in
      /*|../*|*/../*|*/..|..) die "caminho inseguro no arquivo: $name" ;;
    esac
    case "$name" in
      "$top"|"$top"/*) ;;
      *) die "entrada fora da pasta $top: $name" ;;
    esac
    case "$kind" in
      -|d) ;;
      *) die "tipo de entrada recusado (links e dispositivos não são aceitos): $name" ;;
    esac
    if [ "$name" = "$top/$SERVER_NAME" ] && [ "$kind" = - ]; then found=1; fi
  done
  [ "$found" = 1 ] || die "o arquivo não contém o binário $SERVER_NAME"
}

# Extrai os campos de nível 1 de um objeto JSON "{...}" respeitando chaves e strings balanceadas.
extract_json_top() { # $1 string iniciando com '{'
  local s="$1" len="${#1}" i=0 depth=0 in_str=0 esc=0 ch out=""
  while [ "$i" -lt "$len" ]; do
    ch="${s:$i:1}"
    if [ "$in_str" = 1 ]; then
      if [ "$depth" -eq 1 ]; then out+="$ch"; fi
      if [ "$esc" = 1 ]; then
        esc=0
      elif [ "$ch" = '\' ]; then
        esc=1
      elif [ "$ch" = '"' ]; then
        in_str=0
      fi
    else
      case "$ch" in
        '"')
          in_str=1
          if [ "$depth" -eq 1 ]; then out+="$ch"; fi
          ;;
        '{')
          depth=$((depth + 1))
          if [ "$depth" -eq 1 ]; then out+="$ch"; fi
          ;;
        '}')
          if [ "$depth" -eq 1 ]; then
            out+="$ch"
            printf '%s\n' "$out"
            return 0
          fi
          depth=$((depth - 1))
          ;;
        *)
          if [ "$depth" -eq 1 ]; then out+="$ch"; fi
          ;;
      esac
    fi
    i=$((i + 1))
  done
  return 1
}

# Imprime "nome versão" se o binário responder ao initialize via stdio.
probe_server() { # $1 binário
  local out line obj name="" version=""
  out="$(printf '%s\n' "$INIT_REQUEST" | timeout --foreground 10 "$1" 2>/dev/null || true)"
  [ -n "$out" ] || return 1
  if command -v python3 >/dev/null 2>&1; then
    printf '%s\n' "$out" | python3 -I -c '
import json, sys
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except Exception:
        continue
    if (
        isinstance(msg, dict)
        and msg.get("id") == 1
        and not isinstance(msg.get("id"), bool)
        and isinstance(msg.get("result"), dict)
    ):
        info = msg["result"].get("serverInfo")
        if isinstance(info, dict):
            name = info.get("name")
            version = info.get("version")
            if isinstance(name, str) and name and isinstance(version, str) and version:
                print(f"{name} {version}")
                sys.exit(0)
sys.exit(1)
'
    return $?
  fi
  while IFS= read -r line || [ -n "$line" ]; do
    [[ "$line" =~ \"id\"[[:space:]]*:[[:space:]]*1([^0-9]|$) ]] || continue
    [[ "$line" =~ $SERVER_INFO_RE ]] || continue
    obj="$(extract_json_top "${BASH_REMATCH[1]}")" || continue
    name=""
    version=""
    if [[ "$obj" =~ $NAME_RE ]]; then name="${BASH_REMATCH[1]}"; fi
    if [[ "$obj" =~ $VERSION_JSON_RE ]]; then version="${BASH_REMATCH[1]}"; fi
    if [ -n "$name" ] && [ -n "$version" ]; then
      printf '%s %s\n' "$name" "$version"
      return 0
    fi
  done <<< "$out"
  return 1
}

check_binary() { # $1 binário, $2 versão esperada
  local info name version
  info="$(probe_server "$1")" || die "o binário não respondeu ao initialize: $1; confira se o glibc é 2.39 ou mais recente ($(self_cmd) doctor)"
  name="${info%% *}"
  version="${info#* }"
  [ "$name" = "$SERVER_NAME" ] || die "nome de servidor inesperado: $name"
  [ "$version" = "$2" ] || die "versão do binário ($version) não confere com $2"
}

usage_text() { timeout --foreground 5 "$1" --help </dev/null 2>&1 || true; }

# Executa comando de cliente sem stdin e no mesmo grupo de processos do terminal.
run_client_cmd() { # $@ comando e argumentos
  timeout --foreground 60 "$@" </dev/null
}

file_sha() {
  local s
  s="$(sha256sum -- "$1")"
  printf '%s\n' "${s%% *}"
}

set_link() { # $1 nome do link, $2 versão (alvo relativo)
  local tmp="$ROOT/.link.$1.$$"
  rm -f -- "$tmp"
  ln -s -- "$2" "$tmp" || { rm -f -- "$tmp"; return 1; }
  mv -T -- "$tmp" "$ROOT/$1" || { rm -f -- "$tmp"; return 1; }
}

switch_current() { # $1 versão
  local old=""
  if [ -L "$ROOT/current" ]; then old="$(readlink "$ROOT/current")"; fi
  if [ -n "$old" ] && [ "$old" != "$1" ]; then
    set_link previous "$old" || return 1
  fi
  set_link current "$1" || return 1
}

restore_backup() { # $1 pasta de backup (pode ser vazia), $2 destino
  if [ -n "$1" ] && { [ -e "$1/old" ] || [ -L "$1/old" ]; }; then
    mv -- "$1/old" "$2"
    rm -rf -- "${1:?}"
  fi
}

print_next() { # $1 versão
  local cmd
  cmd="$(self_cmd)"
  printf '\nInstalado: %s/%s\n' "$ROOT" "$1"
  printf 'Caminho estável para os clientes: %s/current/%s\n' "$ROOT" "$SERVER_NAME"
  printf 'Próximos passos:\n'
  printf '  %s doctor                 verificar a máquina\n' "$cmd"
  printf '  %s client claude          registrar no Claude Code (ou: codex, print)\n' "$cmd"
  printf 'Nenhuma configuração de cliente foi alterada.\n'
}

install_archive() { # $1 arquivo, $2 checksum, $3 substituir (0|1)
  local archive="$1" sumfile="$2" replace="$3" base version top work_archive bin target backup="" current_hash new_hash had_prev=0 old_prev=""

  check_safe_root
  base="$(basename -- "$archive")"
  version="$(archive_version "$base")" \
    || die "nome de arquivo inesperado: $base (esperado govbr-mcp-<versão>-$TARGET.tar.gz)"
  top="govbr-mcp-$version-$TARGET"
  work_archive="$WORK/archive.tar.gz"
  cp -- "$archive" "$work_archive" || die "não consegui copiar o arquivo $archive"
  verify_checksum "$work_archive" "$sumfile" "$base"
  check_members "$work_archive" "$top"

  mkdir -p -- "$ROOT"
  STAGING="$(mktemp -d "$ROOT/.staging.XXXXXX")"
  tar -xzf "$work_archive" -C "$STAGING" --no-same-owner
  mv -- "$STAGING/$top" "$STAGING/$version"
  bin="$STAGING/$version/$SERVER_NAME"
  [ -x "$bin" ] || die "o binário extraído não é executável"

  printf 'Testando o binário %s...\n' "$version"
  check_binary "$bin" "$version"

  target="$ROOT/$version"
  if [ -e "$target" ] || [ -L "$target" ]; then
    if [ "$replace" != 1 ] && [ ! -L "$target" ] && [ -d "$target" ]; then
      new_hash="$(file_sha "$bin")"
      current_hash=""
      if [ -f "$target/$SERVER_NAME" ]; then current_hash="$(file_sha "$target/$SERVER_NAME")"; fi
      if [ "$new_hash" = "$current_hash" ]; then
        printf 'Versão %s já instalada (binário idêntico).\n' "$version"
        if [ -L "$ROOT/previous" ]; then
          had_prev=1
          old_prev="$(readlink "$ROOT/previous")"
        fi
        if ! switch_current "$version"; then
          if [ "$had_prev" = 1 ]; then
            set_link previous "$old_prev" || true
          else
            rm -f -- "$ROOT/previous"
          fi
          die "não consegui trocar a versão atual"
        fi
        print_next "$version"
        return 0
      fi
    fi
    [ "$replace" = 1 ] || die "a versão $version já existe com conteúdo diferente; use --replace para substituí-la"
    backup="$(mktemp -d "$ROOT/.backup.$version.XXXXXX")"
    mv -- "$target" "$backup/old"
  fi

  if ! mv -- "$STAGING/$version" "$target"; then
    restore_backup "$backup" "$target"
    die "não consegui colocar a versão em $target"
  fi
  if [ -L "$ROOT/previous" ]; then
    had_prev=1
    old_prev="$(readlink "$ROOT/previous")"
  fi
  if ! switch_current "$version"; then
    if [ "$had_prev" = 1 ]; then
      set_link previous "$old_prev" || true
    else
      rm -f -- "$ROOT/previous"
    fi
    rm -rf -- "${target:?}"
    restore_backup "$backup" "$target"
    die "não consegui trocar a versão atual"
  fi
  if [ -n "$backup" ]; then rm -rf -- "${backup:?}"; fi
  print_next "$version"
}

cmd_install() {
  local archive="" sumfile="" replace=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --sha256) [ $# -ge 2 ] || usage_error "--sha256 precisa de um arquivo"; sumfile="$2"; shift ;;
      --replace) replace=1 ;;
      -h|--help) usage; exit 0 ;;
      -*) usage_error "opção desconhecida: $1" ;;
      *) [ -z "$archive" ] || usage_error "informe um único arquivo"; archive="$1" ;;
    esac
    shift
  done
  [ -n "$archive" ] || usage_error "informe o arquivo tar.gz"
  [ -f "$archive" ] || die "arquivo não encontrado: $archive"
  if [ -z "$sumfile" ]; then sumfile="$archive.sha256"; fi
  install_archive "$archive" "$sumfile" "$replace"
}

cmd_github() {
  local tag="" repo="$DEFAULT_REPO" replace=0 ver name dl
  while [ $# -gt 0 ]; do
    case "$1" in
      --repo) [ $# -ge 2 ] || usage_error "--repo precisa de um valor"; repo="$2"; shift ;;
      --replace) replace=1 ;;
      -h|--help) usage; exit 0 ;;
      -*) usage_error "opção desconhecida: $1" ;;
      *) [ -z "$tag" ] || usage_error "informe uma única tag"; tag="$1" ;;
    esac
    shift
  done
  [ -n "$tag" ] || usage_error "informe a tag, por exemplo v1.0.0-rc.4"
  [[ "$tag" =~ ^v(.+)$ ]] || usage_error "a tag deve começar com v"
  ver="${BASH_REMATCH[1]}"
  [[ "$ver" =~ $VERSION_RE ]] || die "tag inválida: $tag"
  [[ "$repo" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || usage_error "repositório inválido: $repo"
  case "$repo" in
    *..*) usage_error "repositório inválido: $repo" ;;
  esac

  command -v gh >/dev/null 2>&1 || die "gh (GitHub CLI) não encontrado no PATH"
  gh auth status >/dev/null 2>&1 || die "gh não está autenticado; rode 'gh auth login' e tente de novo"

  name="govbr-mcp-$ver-$TARGET.tar.gz"
  dl="$WORK/download"
  mkdir -p -- "$dl"
  printf 'Baixando %s (%s) de %s...\n' "$name" "$tag" "$repo"
  gh release download "$tag" -R "$repo" -p "$name" -p "$name.sha256" -D "$dl" \
    || die "falha ao baixar a release $tag de $repo"
  [ -f "$dl/$name" ] || die "arquivo baixado não encontrado: $name"
  install_archive "$dl/$name" "$dl/$name.sha256" "$replace"
}

cmd_doctor() {
  if [ $# -eq 1 ] && { [ "$1" = -h ] || [ "$1" = --help ]; }; then
    usage; exit 0
  fi
  [ $# -eq 0 ] || usage_error "doctor não aceita argumentos"
  [ -n "$ROOT" ] || die "defina HOME ou GOVBR_MCP_HOME"
  local bad=0 bin="$ROOT/current/$SERVER_NAME" first info name version help_out flag found="" glibc_v="desconhecida" glibc_ok=0

  if [ "$(uname -m)" = x86_64 ]; then
    printf 'ok      arquitetura: x86_64\n'
  else
    printf 'falta   arquitetura %s (o binário é x86_64)\n' "$(uname -m)"; bad=1
  fi

  first="$(ldd --version 2>/dev/null | sed -n 1p || true)"
  if [[ "$first" =~ ([0-9]+)\.([0-9]+)(\.[0-9]+)?[[:space:]]*$ ]]; then
    glibc_v="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}${BASH_REMATCH[3]}"
    if [ "${BASH_REMATCH[1]}" -gt 2 ] || { [ "${BASH_REMATCH[1]}" -eq 2 ] && [ "${BASH_REMATCH[2]}" -ge 39 ]; }; then
      glibc_ok=1
    fi
  fi
  if [ "$glibc_ok" = 1 ]; then
    printf 'ok      glibc %s (mínimo 2.39)\n' "$glibc_v"
  else
    printf 'falta   glibc %s (mínimo 2.39)\n' "$glibc_v"; bad=1
  fi

  if [ -x "$bin" ]; then
    if info="$(probe_server "$bin")"; then
      name="${info%% *}"; version="${info#* }"
      if [ "$name" = "$SERVER_NAME" ]; then
        printf 'ok      binário %s responde ao initialize (versão %s)\n' "$bin" "$version"
      else
        printf 'falta   nome de servidor inesperado: %s\n' "$name"; bad=1
      fi
    else
      printf 'falta   %s não respondeu ao initialize\n' "$bin"; bad=1
    fi
    help_out="$(usage_text "$bin")"
    for flag in --browse --pick-cnis --cnis-pdf; do
      if grep -q -F -- "$flag" <<< "$help_out"; then found="$found $flag"; fi
    done
    if [ -n "$found" ]; then
      printf 'info    opções suportadas:%s\n' "$found"
    else
      printf 'info    opções suportadas: nenhuma\n'
    fi
    if grep -q -F -- --automate-cnis <<< "$help_out"; then
      printf 'ok      automação do navegador: disponível (--automate-cnis)\n'
    else
      printf 'info    automação do navegador: não suportada por esta versão (orientação guiada)\n'
    fi
  else
    printf 'falta   nenhuma versão instalada em %s (rode: %s install <arquivo>)\n' "$ROOT" "$(self_cmd)"; bad=1
  fi

  if command -v browse >/dev/null 2>&1; then
    printf 'ok      browse: encontrado (necessário para --browse e --automate-cnis)\n'
    printf '        para conferir a conexão, rode você mesmo: browse status\n'
  else
    printf 'ausente browse: necessário para --browse e --automate-cnis; veja https://github.com/anomalyco/browse\n'
  fi
  if command -v zenity >/dev/null 2>&1; then
    printf 'ok      zenity: escolha de arquivo (--pick-cnis) e confirmação local de salários (--automate-cnis)\n'
  else
    printf 'ausente zenity: necessário para --pick-cnis; sem ele, a opção com remunerações do --automate-cnis não é clicada\n'
  fi
  if command -v pdftotext >/dev/null 2>&1; then
    printf 'ok      pdftotext: leitura de PDF do CNIS\n'
  else
    printf 'ausente pdftotext: necessário para ler PDF do CNIS\n'
  fi
  if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}${BROADWAY_DISPLAY:-}" ]; then
    printf 'ok      sessão gráfica detectada\n'
  else
    printf 'ausente sessão gráfica: necessária para --pick-cnis\n'
  fi

  if [ "$bad" = 0 ]; then
    printf '\nPronto: o núcleo está ok.\n'
    return 0
  fi
  printf '\nNão está pronto: corrija os itens marcados com "falta".\n'
  return 1
}

print_json() { # $1 nome, $2 binário, demais: argumentos do servidor
  local name="$1" bin="$2" a sep="" list="" s
  shift 2
  for a in "$@"; do
    list+="$sep\"$a\""
    sep=","
  done
  s="${bin//\\/\\\\}"
  s="${s//\"/\\\"}"
  printf '{"mcpServers":{"%s":{"command":"%s","args":[%s]}}}\n' "$name" "$s" "$list"
}

# Roda add e get numa casa temporária; se falhar, a configuração real não é tocada.
rehearse() { # usa os arrays add e get
  local out="" get_out="" rc=0
  if [ -d "$ROOT" ] && [ -w "$ROOT" ]; then
    REHEARSE_DIR="$(mktemp -d "$ROOT/.staging.rehearse.XXXXXX")"
  else
    REHEARSE_DIR="$(mktemp -d)"
  fi
  mkdir -p -- "$REHEARSE_DIR/.config" "$REHEARSE_DIR/.codex" "$REHEARSE_DIR/.claude" \
    "$REHEARSE_DIR/.local/share" "$REHEARSE_DIR/.local/state" "$REHEARSE_DIR/.cache"
  local -a envs=(
    "HOME=$REHEARSE_DIR" "XDG_CONFIG_HOME=$REHEARSE_DIR/.config" "XDG_DATA_HOME=$REHEARSE_DIR/.local/share"
    "XDG_STATE_HOME=$REHEARSE_DIR/.local/state" "XDG_CACHE_HOME=$REHEARSE_DIR/.cache"
    "CODEX_HOME=$REHEARSE_DIR/.codex" "CLAUDE_CONFIG_DIR=$REHEARSE_DIR/.claude"
  )
  if out="$(env "${envs[@]}" timeout --foreground 60 "${add[@]}" </dev/null 2>&1)"; then
    if get_out="$(env "${envs[@]}" timeout --foreground 60 "${get[@]}" </dev/null 2>&1)"; then
      out+=$'\n'"$get_out"
    else
      rc=$?
      out+=$'\n'"$get_out"
    fi
  else
    rc=$?
  fi
  rm -rf -- "${REHEARSE_DIR:?}"
  REHEARSE_DIR=""
  if [ "$rc" != 0 ]; then
    [ -n "$out" ] && printf '%s\n' "$out" >&2
    if [ "$rc" -eq 124 ]; then
      die "tempo esgotado (60 s) durante o ensaio em casa temporária; a configuração real não foi alterada"
    fi
    die "o ensaio em casa temporária falhou; a configuração real não foi alterada"
  fi
}

cmd_client() {
  local target="" name="$DEFAULT_CLIENT_NAME" replace=0 dry=0 browse=0 pick=0 automate=0 bin help_out flag
  local -a args=() add=() get=() rm=()
  local existing=0 get_out="" get_rc=0 absent_ok=0
  local prev_codex_timeout="" codex_dir=""
  local cmd_rc=0 rm_out="" post_get_out="" post_get_rc=0

  [ $# -ge 1 ] || usage_error "informe claude, codex ou print"
  target="$1"
  shift
  case "$target" in
    claude|codex|print) ;;
    -h|--help) usage; exit 0 ;;
    *) usage_error "cliente desconhecido: $target" ;;
  esac
  while [ $# -gt 0 ]; do
    case "$1" in
      --browse) browse=1 ;;
      --pick-cnis) pick=1 ;;
      --automate-cnis) automate=1 ;;
      --name) [ $# -ge 2 ] || usage_error "--name precisa de um valor"; name="$2"; shift ;;
      --replace) replace=1 ;;
      --dry-run) dry=1 ;;
      -h|--help) usage; exit 0 ;;
      *) usage_error "opção desconhecida: $1" ;;
    esac
    shift
  done
  [[ "$name" =~ ^[A-Za-z0-9_-]+$ ]] || usage_error "nome inválido: $name"
  [ -n "$ROOT" ] || die "defina HOME ou GOVBR_MCP_HOME"

  bin="$ROOT/current/$SERVER_NAME"
  [ -x "$bin" ] || die "nenhuma versão instalada; rode o comando install antes"
  help_out="$(usage_text "$bin")"
  for flag in --browse --pick-cnis --automate-cnis; do
    case "$flag" in
      --browse) [ "$browse" = 1 ] || continue ;;
      --pick-cnis) [ "$pick" = 1 ] || continue ;;
      --automate-cnis) [ "$automate" = 1 ] || continue ;;
    esac
    if ! grep -q -F -- "$flag" <<< "$help_out"; then
      if [ "$flag" = --automate-cnis ]; then
        die "esta versão não suporta automação do navegador (--automate-cnis); use a orientação guiada, sem essa opção. Nada foi escrito."
      fi
      die "esta versão não suporta $flag; nada foi escrito"
    fi
  done

  args=()
  if [ "$browse" = 1 ]; then args+=(--browse); fi
  if [ "$pick" = 1 ]; then args+=(--pick-cnis); fi
  if [ "$automate" = 1 ]; then args+=(--automate-cnis); fi

  if [ "$target" = print ]; then
    print_json "$name" "$bin" "${args[@]}"
    return 0
  fi

  command -v "$target" >/dev/null 2>&1 || die "o cliente $target não está no PATH"
  case "$target" in
    claude)
      add=(claude mcp add --scope user "$name" -- "$bin" "${args[@]}")
      get=(claude mcp get "$name")
      rm=(claude mcp remove --scope user "$name")
      ;;
    codex)
      add=(codex mcp add "$name" -- "$bin" "${args[@]}")
      get=(codex mcp get "$name")
      rm=(codex mcp remove "$name")
      ;;
  esac

  if [ "$dry" = 1 ]; then
    printf 'Ensaio (casa temporária): %s\n' "${add[*]}"
    if [ "$replace" = 1 ]; then printf 'Real (se já existir): %s\n' "${rm[*]}"; fi
    printf 'Real: %s\n' "${add[*]}"
    printf 'Verificação: %s\n' "${get[*]}"
    if { [ "$browse" = 1 ] || [ "$automate" = 1 ]; } && ! command -v browse >/dev/null 2>&1; then
      printf "Aviso: --browse e --automate-cnis vão exigir 'browse' no PATH ao registrar de verdade.\n"
    fi
    if [ "$target" = codex ] && [ "$replace" = 1 ]; then
      codex_dir="${CODEX_HOME:-${HOME:-}/.codex}"
      printf "Aviso: 'codex mcp remove' + 'codex mcp add' recria [mcp_servers.%s] em %s/config.toml e descarta chaves manuais (como 'tool_timeout_sec').\n" "$name" "$codex_dir"
    fi
    return 0
  fi

  if [ "$browse" = 1 ] || [ "$automate" = 1 ]; then
    command -v browse >/dev/null 2>&1 \
      || die "--browse e --automate-cnis precisam do navegador 'browse' no PATH (https://github.com/anomalyco/browse). Nada foi instalado nem escrito."
  fi

  if get_out="$(run_client_cmd "${get[@]}" 2>&1)"; then
    get_rc=0
  else
    get_rc=$?
  fi
  if [ "$get_rc" -eq 0 ]; then
    existing=1
  elif [ "$get_rc" -eq 124 ]; then
    [ -n "$get_out" ] && printf '%s\n' "$get_out" >&2
    die "tempo esgotado (60 s) ao verificar '$name' em $target; nenhuma configuração foi alterada"
  elif [ "$get_rc" -ge 128 ]; then
    [ -n "$get_out" ] && printf '%s\n' "$get_out" >&2
    die "a verificação de '$name' em $target foi interrompida (código $get_rc); nenhuma configuração foi alterada"
  else
    if [ "$get_rc" -eq 1 ]; then
      case "$target" in
        claude)
          if grep -q -F -- "No MCP server named \"$name\"" <<< "$get_out" \
            && ! grep -qiE 'corrupted|configuration error|parse error' <<< "$get_out"; then
            absent_ok=1
          fi
          ;;
        codex)
          if grep -q -F -- "No MCP server named '$name'" <<< "$get_out" \
            && ! grep -qiE 'failed to load bootstrap configuration|TOML parse error' <<< "$get_out"; then
            absent_ok=1
          fi
          ;;
      esac
    fi
    if [ "$absent_ok" != 1 ]; then
      [ -n "$get_out" ] && printf '%s\n' "$get_out" >&2
      die "não consegui verificar se '$name' já existe em $target (código $get_rc); nenhuma configuração foi alterada"
    fi
  fi

  if [ "$existing" = 1 ] && [ "$replace" != 1 ]; then
    die "já existe uma entrada '$name' em $target; use --replace para substituí-la"
  fi

  if [ "$target" = codex ] && [ "$existing" = 1 ]; then
    if [[ "$get_out" =~ tool_timeout_sec:[[:space:]]*([0-9]+) ]]; then
      prev_codex_timeout="${BASH_REMATCH[1]}"
    fi
  fi

  rehearse
  if [ "$existing" = 1 ]; then
    if [ "$target" = codex ]; then
      codex_dir="${CODEX_HOME:-${HOME:-}/.codex}"
      if [ -n "$prev_codex_timeout" ]; then
        printf "Aviso: --replace recria [mcp_servers.%s] em %s/config.toml e descarta chaves personalizadas, incluindo o 'tool_timeout_sec = %s' atual.\n" "$name" "$codex_dir" "$prev_codex_timeout"
      else
        printf "Aviso: --replace recria [mcp_servers.%s] em %s/config.toml e descarta chaves personalizadas (como 'tool_timeout_sec').\n" "$name" "$codex_dir"
      fi
    fi
    if rm_out="$(run_client_cmd "${rm[@]}" 2>&1)"; then
      :
    else
      cmd_rc=$?
      [ -n "$rm_out" ] && printf '%s\n' "$rm_out" >&2
      if [ "$cmd_rc" -eq 124 ]; then
        die "tempo esgotado (60 s) ao remover a entrada anterior '$name'"
      fi
      die "não consegui remover a entrada anterior '$name' (código $cmd_rc)"
    fi
  fi

  if run_client_cmd "${add[@]}"; then
    :
  else
    cmd_rc=$?
    if [ "$cmd_rc" -eq 124 ]; then
      die "tempo esgotado (60 s) ao registrar em $target"
    fi
    die "falha ao registrar em $target (código $cmd_rc)"
  fi

  if post_get_out="$(run_client_cmd "${get[@]}" 2>&1)"; then
    post_get_rc=0
  else
    post_get_rc=$?
  fi
  if [ "$post_get_rc" -ne 0 ]; then
    [ -n "$post_get_out" ] && printf '%s\n' "$post_get_out" >&2
    if [ "$post_get_rc" -eq 124 ]; then
      die "tempo esgotado (60 s) ao confirmar o registro em $target (get falhou)"
    fi
    die "o cliente não confirmou o registro (get falhou, código $post_get_rc)"
  fi

  printf "Registrado em %s como '%s'.\n" "$target" "$name"
  printf 'Reinicie o cliente para carregar o servidor.\n'
  if [ "$target" = claude ]; then
    printf 'Observação: este comando apenas registra o servidor no escopo do usuário (--scope user); ele não conecta nem confia pastas automaticamente.\n'
    printf "O Claude Code só inicia o servidor em pastas em que você rodar 'claude' e aceitar a confiança interativamente.\n"
    if grep -qiE 'folder not trusted|Not checked' <<< "$post_get_out"; then
      printf "A verificação do Claude Code indicou que a pasta atual ainda não é confiável; rode 'claude' nela e aceite a confiança para usar o servidor aqui.\n"
    fi
  fi
  if [ "$automate" = 1 ] || [ "$pick" = 1 ]; then
    local motivo timeout_ms timeout_s note=""
    if [ "$automate" = 1 ]; then
      motivo="Para a automação do navegador"
      if [ "$pick" = 1 ]; then motivo="Para a automação do navegador e o seletor de extrato"; fi
      timeout_ms=180000
      timeout_s=180
      note=" (pelo menos 180 s)"
    else
      motivo="Para o seletor de extrato"
      timeout_ms=150000
      timeout_s=150
    fi
    case "$target" in
      claude)
        printf '%s, defina MCP_TOOL_TIMEOUT=%s%s no ambiente do Claude Code (não verificado de ponta a ponta).\n' "$motivo" "$timeout_ms" "$note"
        ;;
      codex)
        codex_dir="${CODEX_HOME:-${HOME:-}/.codex}"
        printf "%s, adicione 'tool_timeout_sec = %s'%s em [mcp_servers.%s] de %s/config.toml.\n" "$motivo" "$timeout_s" "$note" "$name" "$codex_dir"
        ;;
    esac
  fi
  if [ "$target" = codex ] && [ -n "$prev_codex_timeout" ]; then
    codex_dir="${CODEX_HOME:-${HOME:-}/.codex}"
    printf "Se quiser restaurar o timeout anterior, adicione novamente 'tool_timeout_sec = %s' em [mcp_servers.%s] de %s/config.toml.\n" "$prev_codex_timeout" "$name" "$codex_dir"
  fi
  printf 'Para remover depois: %s\n' "${rm[*]}"
}

cmd_rollback() {
  local cur prev
  if [ $# -eq 1 ] && { [ "$1" = -h ] || [ "$1" = --help ]; }; then
    usage; exit 0
  fi
  [ $# -eq 0 ] || usage_error "rollback não aceita argumentos"
  check_safe_root
  [ -L "$ROOT/current" ] || die "nenhuma versão atual em $ROOT"
  [ -L "$ROOT/previous" ] || die "não há versão anterior para voltar"
  cur="$(readlink "$ROOT/current")"
  [[ "$cur" =~ $VERSION_RE ]] || die "link atual inválido: $cur"
  prev="$(readlink "$ROOT/previous")"
  [[ "$prev" =~ $VERSION_RE ]] || die "link anterior inválido: $prev"
  [ -d "$ROOT/$prev" ] && [ ! -L "$ROOT/$prev" ] || die "a versão anterior ($prev) não está instalada"
  check_binary "$ROOT/$prev/$SERVER_NAME" "$prev"

  set_link current "$prev" || die "não consegui atualizar o link current"
  if ! set_link previous "$cur"; then
    set_link current "$cur" || true
    die "não consegui atualizar o link previous"
  fi
  if ! check_binary "$ROOT/current/$SERVER_NAME" "$prev"; then
    set_link current "$cur" || true
    set_link previous "$prev" || true
    die "a versão $prev falhou no teste; voltei para $cur"
  fi
  printf 'Versão atual: %s (anterior: %s)\n' "$prev" "$cur"
}

uninstall_current() {
  local cur prev="" prev_valid=0
  check_safe_root
  [ -L "$ROOT/current" ] || die "nenhuma versão atual em $ROOT"
  cur="$(readlink "$ROOT/current")"
  [[ "$cur" =~ $VERSION_RE ]] || die "link atual inválido: $cur"
  if [ -L "$ROOT/previous" ]; then
    prev="$(readlink "$ROOT/previous")"
    if [[ "$prev" =~ $VERSION_RE ]] && [ "$prev" != "$cur" ] && [ -d "$ROOT/$prev" ] && [ ! -L "$ROOT/$prev" ]; then
      prev_valid=1
    fi
  fi
  if [ "$prev_valid" = 1 ]; then
    set_link current "$prev" || die "não consegui atualizar o link current"
  else
    rm -f -- "$ROOT/current"
  fi
  rm -rf -- "${ROOT:?}/${cur:?}"
  rm -f -- "$ROOT/previous"
  printf 'Versão %s removida.\n' "$cur"
  if [ "$prev_valid" = 1 ]; then
    printf 'Versão atual: %s\n' "$prev"
  fi
  printf 'Configurações de clientes não foram alteradas. Para removê-las: claude mcp remove --scope user %s / codex mcp remove %s\n' "$DEFAULT_CLIENT_NAME" "$DEFAULT_CLIENT_NAME"
}

uninstall_version() { # $1 versão
  local v="$1"
  check_safe_root
  [[ "$v" =~ $VERSION_RE ]] || usage_error "versão inválida: $v"
  [ -d "$ROOT/$v" ] && [ ! -L "$ROOT/$v" ] || die "a versão $v não está instalada"
  if [ -L "$ROOT/current" ] && [ "$(readlink "$ROOT/current")" = "$v" ]; then
    uninstall_current
    return 0
  fi
  rm -rf -- "${ROOT:?}/${v:?}"
  if [ -L "$ROOT/previous" ] && [ "$(readlink "$ROOT/previous")" = "$v" ]; then
    rm -f -- "$ROOT/previous"
  fi
  printf 'Versão %s removida.\n' "$v"
}

uninstall_all() {
  local entry name
  check_safe_root
  if [ ! -e "$ROOT" ] && [ ! -L "$ROOT" ]; then
    printf 'Nada a remover em %s.\n' "$ROOT"
    return 0
  fi
  [ -d "$ROOT" ] && [ ! -L "$ROOT" ] || die "$ROOT não é uma pasta"
  shopt -s nullglob dotglob
  for entry in "$ROOT"/*; do
    name="${entry##*/}"
    case "$name" in
      current|previous)
        [ -L "$entry" ] || { shopt -u nullglob dotglob; die "$entry deveria ser um link; não removi nada"; } ;;
      .staging.*|.backup.*|.link.*) ;;
      *)
        if ! { [[ "$name" =~ $VERSION_RE ]] && [ -d "$entry" ] && [ ! -L "$entry" ]; }; then
          shopt -u nullglob dotglob
          die "a pasta $ROOT contém algo que não é do instalador: $name; não removi nada"
        fi ;;
    esac
  done
  shopt -u nullglob dotglob
  rm -rf -- "${ROOT:?}"
  printf 'Instalação removida de %s.\n' "$ROOT"
  printf 'Configurações de clientes não foram alteradas. Para removê-las: claude mcp remove --scope user %s / codex mcp remove %s\n' "$DEFAULT_CLIENT_NAME" "$DEFAULT_CLIENT_NAME"
}

cmd_uninstall() {
  [ $# -le 1 ] || usage_error "uninstall aceita no máximo um argumento"
  case "${1:-}" in
    "") uninstall_current ;;
    --all) uninstall_all ;;
    -h|--help) usage ;;
    -*) usage_error "opção desconhecida: $1" ;;
    *) uninstall_version "$1" ;;
  esac
}

main() {
  init_root
  local cmd="${1:-}"
  case "$cmd" in
    "") usage >&2; exit 2 ;;
    -h|--help|help) usage; exit 0 ;;
  esac
  if [ "$(id -u)" -eq 0 ]; then die "não execute o instalador como root"; fi
  require_cmds
  trap cleanup EXIT
  WORK="$(mktemp -d)"
  shift
  case "$cmd" in
    install) cmd_install "$@" ;;
    github) cmd_github "$@" ;;
    doctor) cmd_doctor "$@" ;;
    client) cmd_client "$@" ;;
    rollback) cmd_rollback "$@" ;;
    uninstall) cmd_uninstall "$@" ;;
    *) usage_error "comando desconhecido: $cmd" ;;
  esac
}

main "$@"
