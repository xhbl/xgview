#!/usr/bin/env bash
#
# Builds the Debian/Ubuntu package from the Linux release tarball.
#
# The tarball is the self-contained bundle that scripts/build-linux.sh makes:
# the executable beside its trimmed FFmpeg and libva libraries, linked through
# an $ORIGIN rpath. This script only wraps it into a .deb - no Rust is rebuilt
# and the bundle's folder is kept whole under /usr/lib/xgview, with a symlink
# in /usr/bin. The desktop entry, icons, copyright file and dependency list
# come from packaging/linux/; see packaging/linux/deb/control.in.
#
# Needs dpkg-deb (and fakeroot only on old dpkg versions that lack
# --root-owner-group). Run it on Linux or under WSL:
#
#   scripts/pack-linux-deb.sh
#   scripts/pack-linux-deb.sh --tarball target/xgview-2.4.76-linux-x86_64.tar.gz
#
# The output is target/xgview-<version>-linux-amd64.deb, named to match the
# tar.gz and rpm release assets.
#
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

usage() {
    cat <<'EOF'
Usage: scripts/pack-linux-deb.sh [--tarball PATH] [--out-dir DIR]

  --tarball PATH   Use this Linux tarball (default: the Cargo.toml version's
                   target/xgview-<version>-linux-x86_64.tar.gz)
  --out-dir DIR    Write the .deb here (default: <repo>/target)
  -h, --help       print this

Requires dpkg-deb. The tarball's version is read from its file name, so a
tarball built for another version can be packaged for testing without
touching Cargo.toml.
EOF
}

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

TARBALL=""
OUT_DIR="$REPO_ROOT/target"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --tarball)   TARBALL="${2:?--tarball needs a value}"; shift ;;
        --tarball=*) TARBALL="${1#*=}" ;;
        --out-dir)   OUT_DIR="${2:?--out-dir needs a value}"; shift ;;
        --out-dir=*) OUT_DIR="${1#*=}" ;;
        -h|--help)   usage; exit 0 ;;
        *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done

if [[ -z "$TARBALL" ]]; then
    VERSION="$(read_version "$REPO_ROOT/Cargo.toml")"
    TARBALL="$REPO_ROOT/target/xgview-$VERSION-linux-x86_64.tar.gz"
    if [[ ! -f "$TARBALL" ]]; then
        echo "error: no tarball at $TARBALL" >&2
        echo "       build it first with scripts/build-linux.sh --docker" >&2
        exit 1
    fi
else
    if [[ ! -f "$TARBALL" ]]; then
        echo "error: no tarball at $TARBALL" >&2
        echo "       build it first with scripts/build-linux.sh --docker" >&2
        exit 1
    fi
    # Resolve relative to the caller's directory before any cd.
    TARBALL="$(cd "$(dirname "$TARBALL")" && pwd)/$(basename "$TARBALL")"
    base="$(basename "$TARBALL")"
    if [[ "$base" =~ ^xgview-(.+)-linux-x86_64\.tar\.gz$ ]]; then
        VERSION="${BASH_REMATCH[1]}"
    else
        echo "error: $base is not named xgview-<version>-linux-x86_64.tar.gz" >&2
        exit 1
    fi
fi

for tool in dpkg-deb tar; do
    command -v "$tool" >/dev/null 2>&1 \
        || { echo "error: '$tool' is required; run this under Linux or WSL" >&2; exit 1; }
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "==> Unpacking $(basename "$TARBALL")"
tar -xzf "$TARBALL" -C "$WORK"
UNPACKED="$WORK/xgview-$VERSION-linux-x86_64"
if [[ ! -x "$UNPACKED/xgview" ]]; then
    echo "error: $TARBALL does not contain xgview-$VERSION-linux-x86_64/xgview" >&2
    exit 1
fi
for need in langs icons/hicolor; do
    if [[ ! -e "$UNPACKED/$need" ]]; then
        echo "error: the tarball is missing $need; rebuild it with scripts/build-linux.sh" >&2
        exit 1
    fi
done
if ! compgen -G "$UNPACKED/*.so*" >/dev/null; then
    echo "error: the tarball carries no shared libraries; it is not a complete bundle" >&2
    exit 1
fi

ROOT="$WORK/root"
LIBDIR="$ROOT/usr/lib/xgview"
install -d "$LIBDIR" \
    "$ROOT/usr/bin" \
    "$ROOT/usr/share/applications" \
    "$ROOT/usr/share/icons/hicolor" \
    "$ROOT/usr/share/doc/xgview" \
    "$ROOT/DEBIAN"

echo "==> Assembling the package tree"
install -m 0755 "$UNPACKED/xgview" "$LIBDIR/"
# The .so files and their versioned symlinks travel together; the directory
# must stay whole for the $ORIGIN rpath to find them.
cp -a "$UNPACKED"/*.so* "$LIBDIR/"
cp -a "$UNPACKED/langs" "$LIBDIR/"
ln -s ../lib/xgview/xgview "$ROOT/usr/bin/xgview"

cp -a "$UNPACKED/icons/hicolor/." "$ROOT/usr/share/icons/hicolor/"
install -m 0644 "$REPO_ROOT/packaging/linux/xgview.desktop" "$ROOT/usr/share/applications/xgview.desktop"
install -m 0755 "$REPO_ROOT/packaging/linux/deb/postinst" "$ROOT/DEBIAN/postinst"

# Debian asks for a copyright file in every package; the MIT text is the
# project's LICENSE, word for word.
{
    cat <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: xgview
Upstream-Contact: XHBL <newxhbl@hotmail.com>
Source: https://github.com/xhbl/xgview

Files: *
Copyright: XHBL
License: MIT

EOF
    sed 's/^/ /' "$REPO_ROOT/LICENSE"
} > "$ROOT/usr/share/doc/xgview/copyright"
chmod 0644 "$ROOT/usr/share/doc/xgview/copyright"

# Installed-Size is in KiB, as dpkg computes it for the control file.
INSTALLED_SIZE="$(du -sk "$ROOT/usr" | awk '{ print $1 }')"
sed -e "s/@VERSION@/$VERSION/" \
    -e "s/@INSTALLED_SIZE@/$INSTALLED_SIZE/" \
    "$REPO_ROOT/packaging/linux/deb/control.in" > "$ROOT/DEBIAN/control"
chmod 0644 "$ROOT/DEBIAN/control"

# Checksums of every regular file, so `dpkg --verify xgview` can check an
# installed copy. Paths are relative to the root, as dpkg lists them.
(
    cd "$ROOT"
    find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums
)
chmod 0644 "$ROOT/DEBIAN/md5sums"

mkdir -p "$OUT_DIR"
OUT="$OUT_DIR/xgview-$VERSION-linux-amd64.deb"

echo "==> Building $OUT"
if dpkg-deb --help 2>&1 | grep -q -- '--root-owner-group'; then
    dpkg-deb --root-owner-group --build "$ROOT" "$OUT" >/dev/null
elif command -v fakeroot >/dev/null 2>&1; then
    fakeroot dpkg-deb --build "$ROOT" "$OUT" >/dev/null
else
    echo "error: this dpkg-deb lacks --root-owner-group and fakeroot is not installed" >&2
    exit 1
fi

echo "==> Checking the package"
dpkg-deb --info "$OUT" | sed 's/^/    /'
# The program is inside the package with its libraries and runs from the
# assembled tree exactly as the installed one will.
if ! "$LIBDIR/xgview" --version >/dev/null 2>&1; then
    echo "error: the packaged executable did not answer --version" >&2
    exit 1
fi
if ! dpkg-deb --contents "$OUT" | grep -q 'usr/bin/xgview -> ../lib/xgview/xgview'; then
    echo "error: the /usr/bin/xgview symlink is missing from the package" >&2
    exit 1
fi

size_bytes="$(stat -c '%s' "$OUT")"
printf '==> %s (%.1f MB)\n' "$OUT" "$(awk -v b="$size_bytes" 'BEGIN { print b / 1048576 }')"
echo "    sha256: $(sha256sum "$OUT" | awk '{ print $1 }')"
