#!/usr/bin/env bash
# Standalone installer for the Arch packages published by release-pacman.sh.
set -euo pipefail

usage() {
  echo 'Usage: install.sh [agent|hub|all] (default: all)'
}

fail() {
  echo "pilotd: $*" >&2
  exit 1
}

if (( $# > 1 )); then usage >&2; exit 2; fi
case "${1-all}" in
  all) components=(hub agent) ;;
  hub|agent) components=("$1") ;;
  -h|--help) usage; exit 0 ;;
  *) usage >&2; exit 2 ;;
esac

download() {
  local base=https://github.com/xingjianxu/pilotd/releases/latest/download
  curl -q -fsSL --proto '=https' -o "$1" "$base/$1" ||
    fail "cannot download $1 from the latest GitHub Release"
}

install_release() {
  command -v pacman >/dev/null || fail 'Arch Linux with pacman is required'
  local -a elevate=() packages=()
  if (( EUID != 0 )); then
    command -v sudo >/dev/null || fail 'install sudo or run as root'
    elevate=(sudo)
  fi

  local arch component digest file selected pattern
  arch="$(uname -m)"
  work="$(mktemp -d)"
  trap 'rm -rf -- "$work"' EXIT
  cd "$work"
  download SHA256SUMS

  for component in "${components[@]}"; do
    selected=''
    pattern="^pilotd-$component-[A-Za-z0-9._]+-[0-9]+([.][0-9]+)?-$arch[.]pkg[.]tar[.][a-zA-Z0-9]+$"
    while read -r digest file; do
      [[ "$file" =~ $pattern ]] || continue
      [[ -z "$selected" && "$digest" =~ ^[0-9a-f]{64}$ ]] || fail "invalid checksum list for $component"
      selected="$file"
      printf '%s  %s\n' "$digest" "$file" >>selected.sha256
    done <SHA256SUMS
    [[ -n "$selected" ]] || fail "no pilotd-$component package for $arch"
    download "$selected"
    packages+=("$selected")
  done

  sha256sum --check --strict selected.sha256
  "${elevate[@]}" pacman -U --noconfirm "${packages[@]}"
}

install_release
