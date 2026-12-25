#!/usr/bin/env bash
set -euo pipefail

# Stage and optionally build Arch Linux pacman split packages (pilotd-hub, pilotd-agent).
# All staging, source archives, and package outputs stay under /data/pilotd/dev/ by default.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/env.sh
source "$SCRIPT_DIR/lib/env.sh"

PKG_DIR="$PILOTD_REPO_ROOT/packaging/archlinux"
OUT_DIR="$PILOTD_BUILD_DIR/pacman/out"
STAGE_DIR="$PILOTD_BUILD_DIR/pacman/stage"
REF="HEAD"
PKGVER=""
PKGREL="1"
SOURCE_ONLY=0
NO_CHECK=0
SYNCDEPS=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      shift
      OUT_DIR="${1:?--out-dir requires a path}"
      ;;
    --stage-dir)
      shift
      STAGE_DIR="${1:?--stage-dir requires a path}"
      ;;
    --ref)
      shift
      REF="${1:?--ref requires a git ref}"
      ;;
    --pkgver)
      shift
      PKGVER="${1:?--pkgver requires a version}"
      ;;
    --pkgrel)
      shift
      PKGREL="${1:?--pkgrel requires a release number}"
      ;;
    --source-only)
      SOURCE_ONLY=1
      ;;
    --no-check)
      NO_CHECK=1
      ;;
    --syncdeps)
      SYNCDEPS=1
      ;;
    -h|--help)
      cat <<'EOF'
usage: scripts/build-pacman.sh [options]

Options:
  --out-dir <dir>     Output directory for built .pkg.tar.* packages
  --stage-dir <dir>   Isolated staging directory for tarball and PKGBUILD
  --ref <git-ref>     Git ref to archive (default: HEAD)
  --pkgver <ver>      Override pkgver (default: Cargo.toml workspace version)
  --pkgrel <rel>      Override pkgrel (default: 1)
  --source-only       Generate staged source archive, PKGBUILD, and real checksums only
  --no-check          Pass --nocheck to makepkg
  --syncdeps          Pass --syncdeps to makepkg
EOF
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
  esac
  shift
done

if [[ -z "$PKGVER" ]]; then
  PKGVER="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)"/\1/p}' "$PILOTD_REPO_ROOT/Cargo.toml" | head -n 1)"
fi
if [[ -z "$PKGVER" ]]; then
  echo "error: could not determine workspace version from Cargo.toml" >&2
  exit 1
fi
if [[ ! "$PKGVER" =~ ^[A-Za-z0-9._]+$ ]]; then
  echo "error: invalid Arch pkgver: $PKGVER" >&2
  exit 1
fi
if [[ ! "$PKGREL" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
  echo "error: invalid Arch pkgrel: $PKGREL" >&2
  exit 1
fi

COMMIT_SHA="$(git -C "$PILOTD_REPO_ROOT" rev-parse --verify "${REF}^{commit}")"
SOURCE_EPOCH="$(git -C "$PILOTD_REPO_ROOT" show -s --format=%ct "$COMMIT_SHA")"
BUILD_TIME="$(date -u -d "@$SOURCE_EPOCH" +%Y-%m-%dT%H:%M:%SZ)"

rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR" "$OUT_DIR"

TARBALL="pilotd-${PKGVER}.tar.gz"
git -C "$PILOTD_REPO_ROOT" archive \
  --format=tar.gz \
  --prefix="pilotd-${PKGVER}/" \
  "$COMMIT_SHA" > "$STAGE_DIR/$TARBALL"

for f in \
  PKGBUILD \
  pilotd-hub.install \
  pilotd-agent.install \
  pilotd-hub.sysusers \
  pilotd-agent.sysusers \
  pilotd-hub.tmpfiles \
  pilotd-agent.tmpfiles; do
  cp "$PKG_DIR/$f" "$STAGE_DIR/$f"
done

sum_tar="$(sha256sum "$STAGE_DIR/$TARBALL" | awk '{print $1}')"
sum_hub_sysusers="$(sha256sum "$STAGE_DIR/pilotd-hub.sysusers" | awk '{print $1}')"
sum_agent_sysusers="$(sha256sum "$STAGE_DIR/pilotd-agent.sysusers" | awk '{print $1}')"
sum_hub_tmpfiles="$(sha256sum "$STAGE_DIR/pilotd-hub.tmpfiles" | awk '{print $1}')"
sum_agent_tmpfiles="$(sha256sum "$STAGE_DIR/pilotd-agent.tmpfiles" | awk '{print $1}')"

PKG_SHA_BLOCK="sha256sums=(\n  '${sum_tar}'\n  '${sum_hub_sysusers}'\n  '${sum_agent_sysusers}'\n  '${sum_hub_tmpfiles}'\n  '${sum_agent_tmpfiles}'\n)"

awk -v pkgver="$PKGVER" -v pkgrel="$PKGREL" -v block="$PKG_SHA_BLOCK" '
  /^pkgver=/ { print "pkgver=" pkgver; next }
  /^pkgrel=/ { print "pkgrel=" pkgrel; next }
  /^sha256sums=\(/ { in_sums=1; next }
  in_sums && /^\)/ { in_sums=0; printf "%s\n", block; next }
  in_sums { next }
  { print }
' "$STAGE_DIR/PKGBUILD" > "$STAGE_DIR/PKGBUILD.tmp"
mv "$STAGE_DIR/PKGBUILD.tmp" "$STAGE_DIR/PKGBUILD"

cat <<EOF > "$STAGE_DIR/build.env"
PILOTD_GIT_SHA=$COMMIT_SHA
PILOTD_GIT_DIRTY=false
PILOTD_BUILD_TIME=$BUILD_TIME
SOURCE_DATE_EPOCH=$SOURCE_EPOCH
EOF

echo "[build-pacman] staged pilotd $PKGVER-$PKGREL ($COMMIT_SHA) at $STAGE_DIR"

if [[ "$SOURCE_ONLY" -eq 1 ]]; then
  exit 0
fi

if ! command -v makepkg >/dev/null 2>&1; then
  echo "error: makepkg not found; run on Arch Linux (or pass --source-only to stage inputs)" >&2
  exit 1
fi
if [[ "$(id -u)" -eq 0 ]]; then
  echo "error: makepkg must not be run as root; run as a non-root build user" >&2
  exit 1
fi

MAKEPKG_ARGS=(-f)
if [[ "$NO_CHECK" -eq 1 ]]; then
  MAKEPKG_ARGS+=(--nocheck)
fi
if [[ "$SYNCDEPS" -eq 1 ]]; then
  MAKEPKG_ARGS+=(--syncdeps)
fi

cd "$STAGE_DIR"
export PILOTD_GIT_SHA="$COMMIT_SHA"
export PILOTD_GIT_DIRTY="false"
export PILOTD_BUILD_TIME="$BUILD_TIME"
export SOURCE_DATE_EPOCH="$SOURCE_EPOCH"
export PKGDEST="$OUT_DIR"

makepkg "${MAKEPKG_ARGS[@]}"
echo "[build-pacman] built packages in $OUT_DIR"
