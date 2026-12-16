#!/usr/bin/env bash
#
# Downloads the x86_64 binary rpm from a COPR build and names it after the
# release asset convention: target/xgview-<version>-linux-x86_64.rpm.
#
# COPR builds one rpm per chroot (Fedora 44, Fedora 45, ...). The one uploaded
# to the GitHub release is a single file; this script picks the rpm from the
# first chroot it finds, or the one named with --chroot.
#
# Usage:
#   scripts/fetch-copr-rpm.sh <build-id>
#   scripts/fetch-copr-rpm.sh <build-id> --chroot fedora-45-x86_64
#
# The build id is printed by scripts/publish-copr.sh ("Created builds: N") and
# is the number in https://copr.fedorainfracloud.org/coprs/build/N.
#
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

usage() {
    cat <<'EOF'
Usage: scripts/fetch-copr-rpm.sh <build-id> [--chroot CHROOT] [--out-dir DIR]

  <build-id>       COPR build number (see the publish log or the build URL)
  --chroot NAME    Take the rpm from this chroot (default: the first found)
  --out-dir DIR    Write the renamed rpm here (default: <repo>/target)
  -h, --help       print this
EOF
}

BUILD_ID=""
CHROOT=""
OUT_DIR="$REPO_ROOT/target"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --chroot)    CHROOT="${2:?--chroot needs a value}"; shift ;;
        --chroot=*)  CHROOT="${1#*=}" ;;
        --out-dir)   OUT_DIR="${2:?--out-dir needs a value}"; shift ;;
        --out-dir=*) OUT_DIR="${1#*=}" ;;
        -h|--help)   usage; exit 0 ;;
        -*) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
        *)
            if [[ -z "$BUILD_ID" ]]; then
                BUILD_ID="$1"
            else
                echo "error: unexpected argument: $1" >&2
                usage >&2
                exit 2
            fi
            ;;
    esac
    shift
done
if [[ -z "$BUILD_ID" ]]; then
    usage >&2
    exit 2
fi
if [[ ! "$BUILD_ID" =~ ^[0-9]+$ ]]; then
    echo "error: build id must be a number, got '$BUILD_ID'" >&2
    exit 2
fi

# Reads the workspace version from Cargo.toml, the same way build-linux.sh
# does: `[workspace.package]` first, else the package's own version.
read_version() {
    local manifest="$1" section="" package_version=""
    while IFS= read -r line; do
        if [[ "$line" =~ ^[[:space:]]*\[(.+)\][[:space:]]*$ ]]; then
            section="${BASH_REMATCH[1]}"
            continue
        fi
        if [[ "$line" =~ ^[[:space:]]*version[[:space:]]*=[[:space:]]*\"([^\"]+)\" ]]; then
            if [[ "$section" == "workspace.package" ]]; then
                printf '%s\n' "${BASH_REMATCH[1]}"
                return 0
            fi
            if [[ "$section" == "package" && -z "$package_version" ]]; then
                package_version="${BASH_REMATCH[1]}"
            fi
        fi
    done < "$manifest"
    if [[ -n "$package_version" ]]; then
        printf '%s\n' "$package_version"
        return 0
    fi
    echo "error: no version found in $manifest" >&2
    return 1
}

for tool in copr-cli wget; do
    command -v "$tool" >/dev/null 2>&1 \
        || { echo "error: '$tool' is required; install it first (see scripts/publish-copr.sh)" >&2; exit 1; }
done
COPR_CONFIG="${XGVIEW_COPR_CONFIG:-$HOME/.config/copr}"
if [[ ! -f "$COPR_CONFIG" ]]; then
    echo "error: no copr-cli config at $COPR_CONFIG" >&2
    exit 1
fi

VERSION="$(read_version "$REPO_ROOT/Cargo.toml")"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

ARGS=(--config "$COPR_CONFIG" --no-color download-build "$BUILD_ID" --rpms --dest "$WORK")
if [[ -n "$CHROOT" ]]; then
    ARGS+=(--chroot "$CHROOT")
fi

echo "==> Downloading rpms of build $BUILD_ID"
copr-cli "${ARGS[@]}"

mapfile -t RPMS < <(find "$WORK" -type f -name 'xgview-*.x86_64.rpm' | sort)
if [[ "${#RPMS[@]}" -eq 0 ]]; then
    echo "error: build $BUILD_ID produced no xgview x86_64 rpm" >&2
    exit 1
fi
CHOSEN="${RPMS[0]}"
if [[ "${#RPMS[@]}" -gt 1 ]]; then
    echo "note: ${#RPMS[@]} chroots downloaded; using $CHOSEN (pass --chroot to choose)" >&2
fi
if [[ "$(basename "$CHOSEN")" != *"-$VERSION-"* ]]; then
    echo "note: the rpm is $(basename "$CHOSEN") but Cargo.toml says $VERSION" >&2
fi

mkdir -p "$OUT_DIR"
OUT="$OUT_DIR/xgview-$VERSION-linux-x86_64.rpm"
cp "$CHOSEN" "$OUT"
size_bytes="$(stat -c '%s' "$OUT")"
printf '==> %s (%.1f MB)\n' "$OUT" "$(awk -v b="$size_bytes" 'BEGIN { print b / 1048576 }')"
echo "    sha256: $(sha256sum "$OUT" | awk '{ print $1 }')"
echo "    upload it beside the tar.gz and .deb for release xgview-v$VERSION"
