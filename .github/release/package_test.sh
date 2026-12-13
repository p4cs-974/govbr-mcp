#!/usr/bin/env bash
# Offline self-test of package.sh. It stages a synthetic binary with the real allowlist, breaks the
# archive in known ways and checks that verify_archive accepts only the correct one.
# No cargo, no network, no real binary. Run from anywhere: .github/release/package_test.sh
set -uo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo_root" || exit 1

# shellcheck source=.github/release/package.sh
source .github/release/package.sh
# package.sh enables errexit. This script counts failures itself, so turn it off again.
set +e

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

failures=0
pass() { printf 'PASS %s\n' "$1"; }
fail() { printf 'FAIL %s\n' "$1"; failures=$((failures + 1)); }

version=$(read_cargo_version)
top="${BIN_NAME}-${version}-${TARGET}"

# Synthetic binary: the archive check looks only at names, modes and types.
printf '#!/bin/sh\n' > "$work/$BIN_NAME"
chmod 0755 "$work/$BIN_NAME"

# Mutations run on the staged tree before the archive is built. $1 is the staging directory.
mut_missing_license() { rm -- "$1/$top/LICENSE"; }
mut_missing_icon() { rm -- "$1/$top/assets/icon.svg"; }
mut_missing_automation_doc() { rm -- "$1/$top/docs/automation.md"; }
mut_extra_file() { printf 'x\n' > "$1/$top/EXTRA.txt"; }
mut_extra_nested() { mkdir -p "$1/$top/assets/sub" && printf 'x\n' > "$1/$top/assets/sub/extra.svg"; }
mut_symlink() { ln -s README.md "$1/$top/LINK.md"; }
mut_license_exec() { chmod 0755 "$1/$top/LICENSE"; }
mut_binary_readonly() { chmod 0644 "$1/$top/$BIN_NAME"; }
mut_assets_private() { chmod 0700 "$1/$top/assets"; }

# run_case <name> <expect: pass|fail> [mutation]
# Stages, optionally mutates, packs and verifies. A failing case must fail inside verify_archive
# (its own error message), not in some unrelated command.
run_case() {
  local name=$1 expect=$2 mutation=${3:-}
  local stage="$work/$name/stage" archive="$work/$name/$top.tar.gz" log="$work/$name/log"
  local status message_ok=0
  mkdir -p "$stage"
  stage_release "$work/$BIN_NAME" "$stage" "$top" || { fail "$name: staging failed"; return; }
  if [[ -n $mutation ]]; then
    "$mutation" "$stage" || { fail "$name: could not apply $mutation"; return; }
  fi
  make_archive "$stage" "$top" "$archive" 1700000000 || { fail "$name: could not pack"; return; }
  ( verify_archive "$archive" "$top" ) > "$log" 2>&1
  status=$?
  if grep -Fq 'package.sh: error: archive' "$log"; then
    message_ok=1
  fi
  if [[ $expect == pass ]]; then
    if (( status == 0 )); then pass "$name"; else fail "$name: expected pass, got status $status"; fi
  else
    if (( status != 0 && message_ok )); then
      pass "$name"
    else
      fail "$name: expected verify_archive to refuse (status $status, error message: $message_ok)"
    fi
  fi
}

run_case correct pass
run_case missing-license fail mut_missing_license
run_case missing-icon fail mut_missing_icon
run_case missing-automation-doc fail mut_missing_automation_doc
run_case extra-file fail mut_extra_file
run_case extra-nested-file fail mut_extra_nested
run_case symlink fail mut_symlink
run_case license-mode-0755 fail mut_license_exec
run_case binary-mode-0644 fail mut_binary_readonly
run_case assets-dir-0700 fail mut_assets_private

# The assets, docs and scripts folders must each appear once in the expected listing, and no folder may be listed twice.
for dir in assets docs scripts; do
  dir_lines=$(expected_entries "$top" | grep -cFx "drwxr-xr-x $top/$dir/")
  if [[ $dir_lines == 1 ]]; then
    pass "expected_entries lists $top/$dir/ once"
  else
    fail "expected_entries lists $top/$dir/ $dir_lines times"
  fi
done
if [[ -z $(expected_entries "$top" | sort | uniq -d) ]]; then
  pass "expected_entries has no duplicate lines"
else
  fail "expected_entries has duplicate lines"
fi

printf '%s\n' "failures: $failures"
(( failures == 0 ))
