#!/usr/bin/env bash
set -euo pipefail

# Stage and build Arch Linux pacman split packages (pilotd-hub, pilotd-agent).
# On non-Arch hosts without makepkg, automatically builds inside an archlinux
# container via podman (preferred) or docker.
# Persistent packages are published atomically to /data/pilotd/dev/packages/archlinux/
# by default, keeping only the current build's packages alongside SHA256SUMS and manifest.json.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/env.sh
source "$SCRIPT_DIR/lib/env.sh"

PKG_SOURCE_DIR="packaging/archlinux"
DEFAULT_OUT_DIR="$PILOTD_DEV_ROOT/packages/archlinux"
OUT_DIR="${PILOTD_PKG_OUT_DIR:-$DEFAULT_OUT_DIR}"
STAGE_DEST=""
PACMAN_CACHE_DIR="${PILOTD_PACMAN_CACHE_DIR:-$PILOTD_CACHE_DIR/pacman}"
REF="HEAD"
PKGVER=""
PKGREL=""
SOURCE_ONLY=0
NO_CHECK=0
SYNCDEPS=0
FORCE_CONTAINER=0
CONTAINER_ENGINE=""
CONTAINER_IMAGE=""
KEEP_OLD=0
PUBLISH=0
CARGO_VOLUME="pilotd-arch-cargo"
PNPM_VOLUME="pilotd-arch-pnpm"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      shift
      OUT_DIR="${1:?--out-dir requires a path}"
      ;;
    --stage-dir)
      shift
      STAGE_DEST="${1:?--stage-dir requires a path}"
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
    --container)
      FORCE_CONTAINER=1
      ;;
    --engine)
      shift
      CONTAINER_ENGINE="${1:?--engine requires podman or docker}"
      FORCE_CONTAINER=1
      ;;
    --image)
      shift
      CONTAINER_IMAGE="${1:?--image requires a container image ref}"
      FORCE_CONTAINER=1
      ;;
    --publish)
      PUBLISH=1
      ;;
    --keep-old)
      KEEP_OLD=1
      ;;
    -h|--help)
      cat <<'EOF'
usage: scripts/build-pacman.sh [options]

Options:
  --out-dir <dir>        Output directory for .pkg.tar.* packages, SHA256SUMS, and manifest.json
                         (default: $PILOTD_PKG_OUT_DIR or /data/pilotd/dev/packages/archlinux)
  --stage-dir <dir>      Write staged sources to this directory, preserving unrelated files
                         (default: unique temporary directory, kept for --source-only)
  --ref <git-ref>        Git ref to archive (default: HEAD)
  --pkgver <ver>         Override pkgver (default: Cargo.toml workspace version)
  --pkgrel <rel>         Override pkgrel (default: packaging/archlinux/PKGBUILD)
  --source-only          Generate staged source archive, PKGBUILD, and real checksums only
  --no-check             Pass --nocheck to makepkg
  --syncdeps             Pass --syncdeps to native makepkg (ignored in container mode)
  --container            Force building inside an archlinux container
  --engine <name>        Container engine (podman or docker; implies --container)
  --image <ref>          Container image ref (implies --container)
  --publish              Publish the verified development VM build as GitHub Latest
  --keep-old             Do not remove superseded pilotd-{hub,agent}-*.pkg.tar.* from --out-dir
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

COMMIT_SHA="$(git -C "$PILOTD_REPO_ROOT" rev-parse --verify "${REF}^{commit}")"
if (( PUBLISH )); then
  if (( SOURCE_ONLY || NO_CHECK )) || [[ -n "$PKGVER$PKGREL" || "$(realpath -m "$OUT_DIR")" != "$(realpath -m "$DEFAULT_OUT_DIR")" ||
      ! -r "$PILOTD_RUNTIME_DIR/etc/agent-vms.ssh-config" ]]; then
    echo "error: --publish requires the standard checked build, recipe version and development VMs" >&2
    exit 2
  fi
  remote_head="$(gh api --hostname github.com repos/xingjianxu/pilotd/commits/HEAD --jq .sha)"
  if [[ "$COMMIT_SHA" != "$remote_head" ]]; then
    echo "error: --publish requires the GitHub default branch tip ($remote_head)" >&2
    exit 1
  fi
fi
if [[ -z "$PKGVER" ]]; then
  PKGVER="$(git -C "$PILOTD_REPO_ROOT" show "$COMMIT_SHA:Cargo.toml" |
    sed -n '/^\[workspace\.package\]/,/^\[/{s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)"/\1/p}' | head -n 1)"
fi
if [[ -z "$PKGVER" ]]; then
  echo "error: could not determine workspace version from Cargo.toml" >&2
  exit 1
fi
if [[ ! "$PKGVER" =~ ^[A-Za-z0-9._]+$ ]]; then
  echo "error: invalid Arch pkgver: $PKGVER" >&2
  exit 1
fi
if [[ -z "$PKGREL" ]]; then
  PKGREL="$(git -C "$PILOTD_REPO_ROOT" show "$COMMIT_SHA:$PKG_SOURCE_DIR/PKGBUILD" |
    sed -n 's/^pkgrel=//p')"
fi
if [[ ! "$PKGREL" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
  echo "error: invalid Arch pkgrel: $PKGREL" >&2
  exit 1
fi
if [[ -n "$CONTAINER_ENGINE" && "$CONTAINER_ENGINE" != "podman" && "$CONTAINER_ENGINE" != "docker" ]]; then
  echo "error: --engine must be podman or docker, got: $CONTAINER_ENGINE" >&2
  exit 2
fi

if (( PUBLISH )); then
  current="$(gh api --hostname github.com repos/xingjianxu/pilotd/releases/latest --jq .tag_name)"
  "$SCRIPT_DIR/check-package-version.sh" "${current#v}" "$PKGVER-$PKGREL" || {
    echo "error: to verify an existing release, retry release-pacman.sh --latest without rebuilding" >&2
    exit 1
  }
fi

SOURCE_EPOCH="$(git -C "$PILOTD_REPO_ROOT" show -s --format=%ct "$COMMIT_SHA")"
BUILD_TIME="$(date -u -d "@$SOURCE_EPOCH" +%Y-%m-%dT%H:%M:%SZ)"
BUILT_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

if (( ! SOURCE_ONLY )); then
  mkdir -p -- "$OUT_DIR"
  OUT_DIR="$(realpath -- "$OUT_DIR")"
  exec 9>>"$OUT_DIR/.build.lock"
  if ! flock -n 9; then
    echo "error: another packaging run holds $OUT_DIR/.build.lock" >&2
    exit 1
  fi
fi

temporary_dirs=()
cleanup_tmp() {
  local dir
  for dir in "${temporary_dirs[@]}"; do
    rm -rf -- "$dir"
  done
}
trap cleanup_tmp EXIT

# Build only from our own inputs, even when a caller reuses --stage-dir.
stage_root="$(realpath -m -- "$PILOTD_BUILD_DIR/pacman")"
mkdir -p -- "$stage_root"
STAGE_DIR="$(mktemp -d "$stage_root/stage.XXXXXXXX")"
temporary_dirs+=("$STAGE_DIR")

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
  git -C "$PILOTD_REPO_ROOT" show "$COMMIT_SHA:$PKG_SOURCE_DIR/$f" > "$STAGE_DIR/$f"
done

# Compile the same archived revision as the userspace Agent, including for --ref.
# Keeping the BPF toolchain outside makepkg also works for an offline Arch builder.
if grep -q "'pilotd-ebpf.o'" "$STAGE_DIR/PKGBUILD"; then
  (
    src="$(mktemp -d "$TMPDIR/ebpf-source.XXXXXXXX")"
    trap 'rm -rf "$src"' EXIT
    tar xzf "$STAGE_DIR/$TARBALL" --strip-components=1 -C "$src"
    export PILOTD_EBPF_TARGET_DIR="$src/target"
    PILOTD_GIT_SHA="$COMMIT_SHA" PILOTD_GIT_DIRTY=false "$src/scripts/build-ebpf.sh"
    install -m0644 "$PILOTD_EBPF_TARGET_DIR/bpfel-unknown-none/ebpf-release/pilotd-ebpf" "$STAGE_DIR/pilotd-ebpf.o"
  )
fi

sum_tar="$(sha256sum "$STAGE_DIR/$TARBALL" | awk '{print $1}')"
sum_hub_sysusers="$(sha256sum "$STAGE_DIR/pilotd-hub.sysusers" | awk '{print $1}')"
sum_agent_sysusers="$(sha256sum "$STAGE_DIR/pilotd-agent.sysusers" | awk '{print $1}')"
sum_hub_tmpfiles="$(sha256sum "$STAGE_DIR/pilotd-hub.tmpfiles" | awk '{print $1}')"
sum_agent_tmpfiles="$(sha256sum "$STAGE_DIR/pilotd-agent.tmpfiles" | awk '{print $1}')"

PKG_SHA_BLOCK="sha256sums=(\n  '${sum_tar}'\n  '${sum_hub_sysusers}'\n  '${sum_agent_sysusers}'\n  '${sum_hub_tmpfiles}'\n  '${sum_agent_tmpfiles}'\n)"

if [[ -f "$STAGE_DIR/pilotd-ebpf.o" ]]; then
  sum_ebpf="$(sha256sum "$STAGE_DIR/pilotd-ebpf.o" | awk '{print $1}')"
  PKG_SHA_BLOCK="${PKG_SHA_BLOCK%)}  '$sum_ebpf'\n)"
fi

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

if [[ -n "$STAGE_DEST" ]]; then
  mkdir -p -- "$STAGE_DEST"
  (
    flock 7
    for file in "$STAGE_DIR"/*; do
      install -m 0644 -T -- "$file" "$STAGE_DEST/${file##*/}"
    done
  ) 7<"$STAGE_DEST"
elif (( SOURCE_ONLY )); then
  temporary_dirs=()
fi
echo "[build-pacman] staged pilotd $PKGVER-$PKGREL ($COMMIT_SHA) at ${STAGE_DEST:-$STAGE_DIR}"

if (( SOURCE_ONLY )); then
  exit 0
fi

BUILD_MODE=""
if [[ "$FORCE_CONTAINER" -eq 1 ]]; then
  BUILD_MODE="container"
elif command -v makepkg >/dev/null 2>&1; then
  BUILD_MODE="native"
elif command -v podman >/dev/null 2>&1 || command -v docker >/dev/null 2>&1; then
  BUILD_MODE="container"
else
  echo "error: neither makepkg nor podman/docker found; run on Arch Linux, install podman/docker, or pass --source-only" >&2
  exit 1
fi

PKG_TMP_OUT="$(mktemp -d "$TMPDIR/pilotd-pacman-out.XXXXXX")"
temporary_dirs+=("$PKG_TMP_OUT")

if [[ "$BUILD_MODE" == "native" ]]; then
  if [[ "$(id -u)" -eq 0 ]]; then
    echo "error: native makepkg must not be run as root; run as a non-root build user or pass --container" >&2
    exit 1
  fi

  MAKEPKG_ARGS=(-f)
  if [[ "$NO_CHECK" -eq 1 ]]; then
    MAKEPKG_ARGS+=(--nocheck)
  fi
  if [[ "$SYNCDEPS" -eq 1 ]]; then
    MAKEPKG_ARGS+=(--syncdeps)
  fi

  (
    cd "$STAGE_DIR"
    export PILOTD_GIT_SHA="$COMMIT_SHA"
    export PILOTD_GIT_DIRTY="false"
    export PILOTD_BUILD_TIME="$BUILD_TIME"
    export SOURCE_DATE_EPOCH="$SOURCE_EPOCH"
    export PKGDEST="$PKG_TMP_OUT"
    makepkg "${MAKEPKG_ARGS[@]}"
  )
else
  if [[ -z "$CONTAINER_ENGINE" ]]; then
    if command -v podman >/dev/null 2>&1; then
      CONTAINER_ENGINE="podman"
    elif command -v docker >/dev/null 2>&1; then
      CONTAINER_ENGINE="docker"
    else
      echo "error: podman or docker not found" >&2
      exit 1
    fi
  fi
  if ! command -v "$CONTAINER_ENGINE" >/dev/null 2>&1; then
    echo "error: container engine not found: $CONTAINER_ENGINE" >&2
    exit 1
  fi

  PULL_ARGS=()
  if [[ -z "$CONTAINER_IMAGE" ]]; then
    if "$CONTAINER_ENGINE" image inspect docker.io/library/archlinux:latest >/dev/null 2>&1; then
      CONTAINER_IMAGE="docker.io/library/archlinux:latest"
      PULL_ARGS=(--pull=never)
    else
      local_img_id="$("$CONTAINER_ENGINE" images --filter reference=docker.io/library/archlinux --format '{{.ID}}' 2>/dev/null | head -n 1 || true)"
      if [[ -n "$local_img_id" ]]; then
        CONTAINER_IMAGE="$local_img_id"
        PULL_ARGS=(--pull=never)
      else
        CONTAINER_IMAGE="docker.io/library/archlinux:latest"
      fi
    fi
  fi

  mkdir -p "$PACMAN_CACHE_DIR"
  "$CONTAINER_ENGINE" volume inspect "$CARGO_VOLUME" >/dev/null 2>&1 || "$CONTAINER_ENGINE" volume create "$CARGO_VOLUME" >/dev/null
  "$CONTAINER_ENGINE" volume inspect "$PNPM_VOLUME" >/dev/null 2>&1 || "$CONTAINER_ENGINE" volume create "$PNPM_VOLUME" >/dev/null

  MAKEPKG_FLAG_STR="-f"
  if [[ "$NO_CHECK" -eq 1 ]]; then
    MAKEPKG_FLAG_STR+=" --nocheck"
  fi

  echo "[build-pacman] building in $CONTAINER_ENGINE container ($CONTAINER_IMAGE)"
  "$CONTAINER_ENGINE" run --rm "${PULL_ARGS[@]}" \
    -v "$STAGE_DIR:/stage:ro" \
    -v "$PKG_TMP_OUT:/out" \
    -v "$PACMAN_CACHE_DIR:/var/cache/pacman/pkg" \
    -v "$CARGO_VOLUME:/cache/cargo" \
    -v "$PNPM_VOLUME:/cache/pnpm" \
    -e "MAKEPKG_FLAG_STR=$MAKEPKG_FLAG_STR" \
    "$CONTAINER_IMAGE" \
    bash -euo pipefail -c '
      pacman-key --init >/dev/null 2>&1 || true
      pacman-key --populate archlinux >/dev/null 2>&1 || true
      pacman -Syu --needed --noconfirm base-devel rust nodejs pnpm protobuf arch-install-scripts

      id -u builder >/dev/null 2>&1 || useradd -m -s /bin/bash builder
      builder_uid="$(id -u builder)"
      mkdir -p /work/out /cache/cargo /cache/pnpm
      rm -rf /work/stage
      cp -a /stage /work/stage
      chown -R builder:builder /work
      if [[ "$(stat -c %u /cache/cargo)" != "$builder_uid" ]]; then
        chown -R builder:builder /cache/cargo
      fi
      if [[ "$(stat -c %u /cache/pnpm)" != "$builder_uid" ]]; then
        chown -R builder:builder /cache/pnpm
      fi

      su -s /bin/bash builder -c "
        set -euo pipefail
        cd /work/stage
        set -a && source build.env && set +a
        export CARGO_HOME=/cache/cargo
        export PNPM_STORE_DIR=/cache/pnpm
        export PKGDEST=/work/out
        makepkg ${MAKEPKG_FLAG_STR}
      "

      cp -f /work/out/*.pkg.tar.* /out/
    '
fi

hub_pkgs=()
agent_pkgs=()
shopt -s nullglob
for p in "$PKG_TMP_OUT/pilotd-hub-${PKGVER}-${PKGREL}-"*.pkg.tar.*; do
  hub_pkgs+=("$(basename "$p")")
done
for p in "$PKG_TMP_OUT/pilotd-agent-${PKGVER}-${PKGREL}-"*.pkg.tar.*; do
  agent_pkgs+=("$(basename "$p")")
done
shopt -u nullglob

if [[ "${#hub_pkgs[@]}" -ne 1 || "${#agent_pkgs[@]}" -ne 1 ]]; then
  echo "error: expected exactly one pilotd-hub and one pilotd-agent package for ${PKGVER}-${PKGREL}, got hub=${#hub_pkgs[@]} agent=${#agent_pkgs[@]}" >&2
  ls -la "$PKG_TMP_OUT" >&2
  exit 1
fi

HUB_PKG="${hub_pkgs[0]}"
AGENT_PKG="${agent_pkgs[0]}"
PKG_ARCH="$(printf '%s\n' "$HUB_PKG" | sed -n "s/^pilotd-hub-${PKGVER}-${PKGREL}-\(.*\)\.pkg\.tar\..*/\1/p")"
if [[ -z "$PKG_ARCH" ]]; then
  PKG_ARCH="unknown"
fi

DEPLOY_VM_AGENTS=0
if [[ "$OUT_DIR" -ef "$DEFAULT_OUT_DIR" && -f "$PILOTD_RUNTIME_DIR/etc/agent-vms.ssh-config" ]]; then
  DEPLOY_VM_AGENTS=1
  exec 8>"$OUT_DIR/../archlinux-publish.lock"
  flock 8
  if [[ -f "$OUT_DIR/manifest.json" ]]; then
    published_sha="$(jq -er '.git_sha' "$OUT_DIR/manifest.json")"
    if ! git -C "$PILOTD_REPO_ROOT" merge-base --is-ancestor "$published_sha" "$COMMIT_SHA"; then
      echo "error: refusing to replace the development package $published_sha with $COMMIT_SHA" >&2
      exit 1
    fi
  fi
fi

PUBLISH_TMP="$(mktemp -d "$OUT_DIR/.publish.XXXXXX")"
temporary_dirs+=("$PUBLISH_TMP")
install -m 0644 "$PKG_TMP_OUT/$HUB_PKG" "$PUBLISH_TMP/$HUB_PKG"
install -m 0644 "$PKG_TMP_OUT/$AGENT_PKG" "$PUBLISH_TMP/$AGENT_PKG"

(
  cd "$PUBLISH_TMP"
  sha256sum "$HUB_PKG" "$AGENT_PKG" > SHA256SUMS
)

jq -n \
  --arg sha "$COMMIT_SHA" \
  --arg pkgver "$PKGVER" \
  --arg pkgrel "$PKGREL" \
  --arg arch "$PKG_ARCH" \
  --arg built_at "$BUILT_AT" \
  --arg build_mode "$BUILD_MODE" \
  --arg hub_pkg "$HUB_PKG" \
  --arg agent_pkg "$AGENT_PKG" \
  --arg hub_sha256 "$(sha256sum "$PUBLISH_TMP/$HUB_PKG" | awk '{print $1}')" \
  --arg agent_sha256 "$(sha256sum "$PUBLISH_TMP/$AGENT_PKG" | awk '{print $1}')" \
  --argjson hub_size "$(stat -c %s "$PUBLISH_TMP/$HUB_PKG")" \
  --argjson agent_size "$(stat -c %s "$PUBLISH_TMP/$AGENT_PKG")" \
  '{
    git_sha: $sha,
    dirty: false,
    pkgver: $pkgver,
    pkgrel: $pkgrel,
    arch: $arch,
    built_at: $built_at,
    build_mode: $build_mode,
    packages: [
      {name: "pilotd-hub", filename: $hub_pkg, sha256: $hub_sha256, size_bytes: $hub_size},
      {name: "pilotd-agent", filename: $agent_pkg, sha256: $agent_sha256, size_bytes: $agent_size}
    ]
  }' > "$PUBLISH_TMP/manifest.json"

mv -f "$PUBLISH_TMP/$HUB_PKG" "$OUT_DIR/$HUB_PKG"
mv -f "$PUBLISH_TMP/$AGENT_PKG" "$OUT_DIR/$AGENT_PKG"
mv -f "$PUBLISH_TMP/SHA256SUMS" "$OUT_DIR/SHA256SUMS"
mv -f "$PUBLISH_TMP/manifest.json" "$OUT_DIR/manifest.json"

if [[ "$KEEP_OLD" -eq 0 ]]; then
  shopt -s nullglob
  for old in "$OUT_DIR"/pilotd-hub-*.pkg.tar.* "$OUT_DIR"/pilotd-agent-*.pkg.tar.*; do
    old_base="$(basename "$old")"
    if [[ "$old_base" != "$HUB_PKG" && "$old_base" != "$AGENT_PKG" ]]; then
      rm -f "$old"
    fi
  done
  shopt -u nullglob
fi

(
  cd "$OUT_DIR"
  sha256sum -c SHA256SUMS
)

if [[ "$DEPLOY_VM_AGENTS" -eq 1 ]]; then
  PILOTD_RUNTIME_DIR="$PILOTD_RUNTIME_DIR" "$SCRIPT_DIR/deploy-dev-agents.sh" "$OUT_DIR"
fi

if (( PUBLISH )); then
  [[ "$DEPLOY_VM_AGENTS" -eq 1 ]] || { echo "error: development VMs were not verified" >&2; exit 1; }
  "$SCRIPT_DIR/release-pacman.sh" --package-dir "$OUT_DIR" --latest
fi

echo "[build-pacman] SUCCESS ($BUILD_MODE) sha=$COMMIT_SHA out=$OUT_DIR"
