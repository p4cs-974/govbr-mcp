#!/usr/bin/env bash
# Packs a release binary into a deterministic archive and checks what goes in it.
# Run from the repository root:  .github/release/package.sh <binary> <outdir>
# CI and local release checks run this same script. It refuses a tree that differs from HEAD
# unless PACKAGE_ALLOW_DIRTY=1 is set, for local tests only.
set -euo pipefail

readonly BIN_NAME="govbr-mcp"
readonly TARGET="x86_64-unknown-linux-gnu"
readonly MAX_BINARY_MIB=25
readonly ALLOWLIST=".github/release/allowlist.txt"

die() {
  echo "package.sh: error: $*" >&2
  exit 1
}

# Prints the allowlist entries, one per line, without comments or blank lines.
allowlist_entries() {
  awk '/^[[:space:]]*(#|$)/ { next } { print }' "$ALLOWLIST"
}

# Fails when the release inputs are not the committed ones: the archive would then match no commit.
# Tracked files must equal HEAD, and the inputs must be tracked. Skipped only with PACKAGE_ALLOW_DIRTY=1.
check_clean_tree() {
  local reasons="" path
  local -a inputs=(Cargo.toml Cargo.lock "$ALLOWLIST")
  if ! git diff --quiet HEAD --; then
    reasons="tracked files differ from HEAD"
  fi
  while IFS= read -r path; do
    [[ $path == "$BIN_NAME" ]] || inputs+=("$path")
  done < <(allowlist_entries)
  for path in "${inputs[@]}"; do
    if ! git ls-files --error-unmatch -- "$path" >/dev/null 2>&1; then
      reasons+="${reasons:+; }$path is not tracked"
    fi
  done
  [[ -z $reasons ]] && return 0
  if [[ ${PACKAGE_ALLOW_DIRTY:-} == 1 ]]; then
    echo "package.sh: warning: PACKAGE_ALLOW_DIRTY=1, packaging anyway ($reasons). Do not publish this archive." >&2
    return 0
  fi
  die "$reasons. Commit the release inputs, or set PACKAGE_ALLOW_DIRTY=1 for a local test only."
}

# Prints the version of the [package] table in Cargo.toml.
read_cargo_version() {
  awk '
    /^\[/ { in_package = ($0 == "[package]") }
    in_package && /^version[[:space:]]*=/ {
      sub(/^[^"]*"/, "")
      sub(/".*$/, "")
      print
      exit
    }
  ' Cargo.toml
}

# Prints the version of the govbr-mcp entry in Cargo.lock.
read_lock_version() {
  awk '
    /^\[\[package\]\]/ { in_entry = 0 }
    /^name = "govbr-mcp"$/ { in_entry = 1; next }
    in_entry && /^version = / {
      sub(/^version = "/, "")
      sub(/"$/, "")
      print
      exit
    }
  ' Cargo.lock
}

# Fails unless the binary speaks MCP over stdio and reports the expected name and version.
check_initialize() {
  local binary=$1 version=$2
  python3 -I - "$binary" "$version" <<'PY' || die "initialize check failed for $binary"
import json
import subprocess
import sys

binary, expected = sys.argv[1], sys.argv[2]
request = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "package-check", "version": "0"},
    },
}
proc = subprocess.Popen(
    [binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE
)
try:
    # Closing stdin after the request lets the server exit once it has answered.
    out, err = proc.communicate((json.dumps(request) + "\n").encode(), timeout=20)
except subprocess.TimeoutExpired:
    proc.kill()
    proc.communicate()
    sys.exit("initialize did not finish within 20 s")

answer = None
for line in out.decode(errors="replace").splitlines():
    try:
        message = json.loads(line)
    except json.JSONDecodeError:
        continue
    if message.get("id") == 1:
        answer = message
        break
if answer is None or "result" not in answer:
    sys.exit(f"no initialize result; stderr: {err.decode(errors='replace')[:500]}")

info = answer["result"].get("serverInfo", {})
if info.get("name") != "govbr-mcp":
    sys.exit(f"serverInfo.name is {info.get('name')!r}, expected 'govbr-mcp'")
if info.get("version") != expected:
    sys.exit(f"serverInfo.version is {info.get('version')!r}, expected {expected!r}")
print(f"initialize ok: {info['name']} {info['version']}")
PY
}

# Expected "permissions path" lines for the archive, derived from the allowlist.
# One line for the top folder, one per parent folder of an entry (listed once), then one per file.
expected_entries() {
  local top=$1
  allowlist_entries | awk -v top="$top" -v bin="$BIN_NAME" '
    BEGIN { print "drwxr-xr-x " top "/" }
    {
      n = split($0, parts, "/")
      dir = ""
      for (i = 1; i < n; i++) {
        dir = dir parts[i] "/"
        if (!(dir in seen)) {
          seen[dir] = 1
          print "drwxr-xr-x " top "/" dir
        }
      }
      mode = ($0 == bin) ? "-rwxr-xr-x" : "-rw-r--r--"
      print mode " " top "/" $0
    }
  '
}

# Compares the tar listing of an archive with the allowlist: exact set, modes, no links.
verify_archive() {
  local archive=$1 top=$2
  local listing actual expected
  listing=$(tar -tzvf "$archive")
  if printf '%s\n' "$listing" | awk 'NF != 6 { bad = 1; print "malformed entry: " $0 } END { exit bad }'; then
    :
  else
    die "archive has entries that are not plain files or directories (links or spaces in names)"
  fi
  actual=$(printf '%s\n' "$listing" | awk '{ print $1 " " $6 }' | sort)
  expected=$(expected_entries "$top" | sort)
  if ! diff <(printf '%s\n' "$expected") <(printf '%s\n' "$actual"); then
    die "archive contents differ from $ALLOWLIST (left: expected, right: archive)"
  fi
}

# Copies the binary and every allowlisted file into <staging>/<top>, with exact modes.
# install sets modes exactly, so the umask of the runner does not leak into the archive.
stage_release() {
  local binary=$1 staging=$2 top=$3 entry sub
  install -d -m 0755 "$staging/$top"
  while IFS= read -r entry; do
    if [[ $entry == "$BIN_NAME" ]]; then
      install -m 0755 "$binary" "$staging/$top/$entry"
      continue
    fi
    sub=${entry%/*}
    if [[ $sub != "$entry" ]]; then
      install -d -m 0755 "$staging/$top/$sub"
    fi
    install -m 0644 "$entry" "$staging/$top/$entry"
  done < <(allowlist_entries)
}

# Builds the archive from the staging directory with fixed owner, order, mtime and gzip header.
make_archive() {
  local staging=$1 top=$2 archive=$3 epoch=$4
  local tmp_tar
  tmp_tar="$staging/archive.tar"
  tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$epoch" --format=gnu \
    -C "$staging" -cf "$tmp_tar" "$top"
  gzip -n -9 -c "$tmp_tar" > "$archive"
}

main() {
  if [[ $# -ne 2 ]]; then
    die "usage: package.sh <binary> <outdir>"
  fi
  local binary=$1 outdir=$2

  [[ -f Cargo.toml && -f Cargo.lock && -f $ALLOWLIST ]] \
    || die "run from the repository root (Cargo.toml, Cargo.lock and $ALLOWLIST expected)"
  [[ "$(uname -sm)" == "Linux x86_64" ]] \
    || die "target $TARGET needs a Linux x86_64 host, got: $(uname -sm)"
  check_clean_tree

  local version lock_version
  version=$(read_cargo_version)
  [[ -n $version ]] || die "no version found in Cargo.toml [package]"
  lock_version=$(read_lock_version)
  [[ "$lock_version" == "$version" ]] \
    || die "Cargo.lock has govbr-mcp $lock_version, Cargo.toml has $version (run cargo update -p $BIN_NAME)"

  # The allowlist must name the binary, and every other entry must be a regular file in the checkout.
  local entry has_binary=0
  while IFS= read -r entry; do
    if [[ $entry == "$BIN_NAME" ]]; then
      has_binary=1
    elif [[ ! -f $entry || -L $entry ]]; then
      die "missing or not a regular file: $entry (listed in $ALLOWLIST)"
    fi
  done < <(allowlist_entries)
  (( has_binary )) || die "$ALLOWLIST does not list $BIN_NAME"

  local version_re=${version//./\\.} headings
  headings=$(grep -E '^#+' CHANGELOG.md || true)
  grep -Eq "(^|[^0-9A-Za-z.+-])${version_re}([^0-9A-Za-z.+-]|\$)" <<< "$headings" \
    || die "CHANGELOG.md has no heading with version $version"

  local name="${BIN_NAME}-${version}-${TARGET}"
  local archive_file="${name}.tar.gz"
  grep -Fq -- "$archive_file" README.md \
    || die "README.md does not mention $archive_file"

  [[ -f $binary && -x $binary ]] || die "binary not found or not executable: $binary"
  local size_mib
  size_mib=$(du -m "$binary" | cut -f1)
  (( size_mib <= MAX_BINARY_MIB )) \
    || die "binary is ${size_mib} MiB, the cap is ${MAX_BINARY_MIB} MiB"

  check_initialize "$binary" "$version"

  local epoch=${SOURCE_DATE_EPOCH:-}
  if [[ -z $epoch ]]; then
    epoch=$(git log -1 --format=%ct) || die "no SOURCE_DATE_EPOCH set and git log failed"
  fi
  [[ $epoch =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH is not a number: $epoch"

  # Global on purpose: the EXIT trap runs after main has returned.
  STAGING=$(mktemp -d)
  trap 'rm -rf -- "${STAGING:-}"' EXIT

  mkdir -p "$outdir"
  stage_release "$binary" "$STAGING" "$name"

  local archive="$outdir/$archive_file"
  rm -f -- "$archive" "$archive.sha256"
  make_archive "$STAGING" "$name" "$archive" "$epoch"
  verify_archive "$archive" "$name"

  (cd "$outdir" && sha256sum "$archive_file" > "$archive_file.sha256")
  (cd "$outdir" && sha256sum -c "$archive_file.sha256" >/dev/null) \
    || die "checksum file does not verify"

  local sha
  sha=$(cut -d' ' -f1 "$outdir/$archive_file.sha256")
  echo "archive:  $archive"
  echo "sha256:   $sha  ($archive_file)"
  echo "binary:   $binary  $(du -m "$binary" | cut -f1) MiB (cap ${MAX_BINARY_MIB})"
  echo "epoch:    $epoch"
}

# Runs only when executed; sourcing the file gives the functions for tests.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
