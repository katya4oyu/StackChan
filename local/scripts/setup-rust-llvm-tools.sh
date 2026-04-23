#!/usr/bin/env bash
set -euo pipefail

if ! command -v rustc >/dev/null 2>&1; then
  echo "rustc is required" >&2
  exit 1
fi

if ! command -v rustup >/dev/null 2>&1; then
  echo "rustup is required" >&2
  exit 1
fi

rustup component add llvm-tools >/dev/null

sysroot="$(rustc --print sysroot)"
host="$(rustc -vV | sed -n 's/^host: //p')"
tools_dir="${sysroot}/lib/rustlib/${host}/bin"
mkdir -p "${tools_dir}"

rustup_rustc="$(rustup which rustc)"
toolchain_root="$(cd "$(dirname "${rustup_rustc}")/../../.." && pwd)"
fallback_dir="${toolchain_root}/lib/rustlib/${host}/bin"

ensure_tool() {
  local name="$1"
  local destination="${tools_dir}/${name}"
  local fallback="${fallback_dir}/${name}"

  if [[ -x "${destination}" ]]; then
    echo "${name}: ok (${destination})"
    return
  fi

  if [[ -x "${fallback}" ]]; then
    ln -sf "${fallback}" "${destination}"
    echo "${name}: linked ${destination} -> ${fallback}"
    return
  fi

  echo "${name}: not found in ${destination} or ${fallback}" >&2
  exit 1
}

ensure_tool llvm-nm
ensure_tool llvm-objcopy
