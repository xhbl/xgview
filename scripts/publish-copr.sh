#!/usr/bin/env bash
#
# Triggers a COPR build of the current release tag and waits for its result.
#
# COPR builds the package from packaging/linux/rpm/xgview.spec in the git checkout, and
# the spec's Source0 is the GitHub release asset
# xgview-<version>-linux-x86_64.tar.gz. So three things have to be true before
# this can work:
#
#   1. Cargo.toml's version, packaging/linux/rpm/xgview.spec's Version and the tag
#      xgview-v<version> agree;
#   2. that tag is pushed to GitHub (COPR clones it);
#   3. the Linux tarball is uploaded to that GitHub release (COPR downloads it
#      into the build chroot, which needs internet access enabled on the
#      COPR project).
#
# The local version check always runs; the tag and release-asset checks can be
# skipped with --skip-checks. Then it runs `copr-cli buildscm`. By default it
# builds the release tag; set XGVIEW_COPR_COMMIT to build another committish
# (for example master) while still checking the release asset named after the
# tag. It needs ~/.config/copr (the default config file copr-cli reads) with a
# COPR API token; see the COPR API page.
#
# Usage:
#   scripts/publish-copr.sh              # trigger and wait; non-zero if a build fails
#   scripts/publish-copr.sh --nowait     # trigger only, return immediately
#   scripts/publish-copr.sh --skip-checks
#
# Environment overrides:
#   XGVIEW_COPR_OWNER      COPR namespace         (default: newxhbl)
#   XGVIEW_COPR_PROJECT    COPR project name      (default: xgview)
#   XGVIEW_COPR_CLONE_URL  repository COPR clones (default: the GitHub URL)
#   XGVIEW_COPR_CONFIG     alternative copr-cli config file
#   XGVIEW_COPR_TAG        release tag            (default: xgview-v<version>)
#   XGVIEW_COPR_COMMIT     committish to build    (default: $XGVIEW_COPR_TAG)
#
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OWNER="${XGVIEW_COPR_OWNER:-newxhbl}"
PROJECT="${XGVIEW_COPR_PROJECT:-xgview}"
CLONE_URL="${XGVIEW_COPR_CLONE_URL:-https://github.com/xhbl/xgview.git}"
SPEC_REL="packaging/linux/rpm/xgview.spec"
SPEC="$REPO_ROOT/$SPEC_REL"
ASSET_URL_BASE="https://github.com/xhbl/xgview/releases/download"

usage() {
    cat <<'EOF'
Usage: scripts/publish-copr.sh [--nowait] [--skip-checks]

  --nowait       submit the build and return without waiting for it
  --skip-checks  skip the tag and release-asset checks (network)
  -h, --help     print this

The build goes to the COPR project named by XGVIEW_COPR_OWNER and
XGVIEW_COPR_PROJECT (default newxhbl/xgview); the SCM package must already
exist in that project, pointing at packaging/linux/rpm/xgview.spec.
EOF
}

NOWAIT=0
SKIP_CHECKS=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --nowait)      NOWAIT=1 ;;
        --skip-checks) SKIP_CHECKS=1 ;;
        -h|--help)     usage; exit 0 ;;
        *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done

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

CARGO_VERSION="$(read_version "$REPO_ROOT/Cargo.toml")"
SPEC_VERSION="$(sed -n 's/^Version:[[:space:]]*//p' "$SPEC" | head -n 1 | tr -d '[:space:]')"
if [[ -z "$SPEC_VERSION" ]]; then
    echo "error: no Version: line in $SPEC_REL" >&2
    exit 1
fi
if [[ "$CARGO_VERSION" != "$SPEC_VERSION" ]]; then
    echo "error: Cargo.toml is $CARGO_VERSION but $SPEC_REL Version is $SPEC_VERSION" >&2
    echo "       bump the spec with the next release so COPR builds the version the tag names" >&2
    exit 1
fi

TAG="${XGVIEW_COPR_TAG:-xgview-v$CARGO_VERSION}"
COMMIT="${XGVIEW_COPR_COMMIT:-$TAG}"
TARBALL_NAME="xgview-$CARGO_VERSION-linux-x86_64.tar.gz"
ASSET_URL="$ASSET_URL_BASE/$TAG/$TARBALL_NAME"
echo "==> Publishing $OWNER/$PROJECT from $SPEC_REL"
echo "    version : $CARGO_VERSION"
echo "    tag     : $TAG"
echo "    commit  : $COMMIT"
echo "    asset   : $ASSET_URL"

if [[ "$SKIP_CHECKS" -eq 0 ]]; then
    if ! command -v git >/dev/null 2>&1; then
        echo "error: git is required to check that the tag is on GitHub" >&2
        exit 1
    fi
    if ! git ls-remote --exit-code --tags "$CLONE_URL" "refs/tags/$TAG" >/dev/null 2>&1; then
        echo "error: tag $TAG is not on $CLONE_URL; push the tag before triggering COPR" >&2
        exit 1
    fi
    if ! command -v curl >/dev/null 2>&1; then
        echo "error: curl is required to check the release asset" >&2
        exit 1
    fi
    if ! curl -fsIL --retry 2 --max-time 30 "$ASSET_URL" >/dev/null 2>&1; then
        echo "error: $ASSET_URL is not available yet" >&2
        echo "       upload $TARBALL_NAME to release $TAG before triggering COPR" >&2
        exit 1
    fi
fi

if ! command -v copr-cli >/dev/null 2>&1; then
    echo "error: copr-cli not found" >&2
    echo "       install it with: sudo apt install copr-cli" >&2
    echo "                   or: python3 -m pip install --user copr-cli" >&2
    exit 1
fi
COPR_CONFIG="${XGVIEW_COPR_CONFIG:-$HOME/.config/copr}"
if [[ ! -f "$COPR_CONFIG" ]]; then
    echo "error: no copr-cli config at $COPR_CONFIG" >&2
    echo "       save the API block from https://copr.fedorainfracloud.org/api/ there" >&2
    exit 1
fi

ARGS=(--config "$COPR_CONFIG" --no-color buildscm
    --clone-url "$CLONE_URL"
    --commit "$COMMIT"
    --spec "$SPEC_REL"
    --type git)
if [[ "$NOWAIT" -eq 1 ]]; then
    ARGS+=(--nowait)
fi
ARGS+=("$OWNER/$PROJECT")

mkdir -p "$REPO_ROOT/target"
LOG="$REPO_ROOT/target/copr-build-$CARGO_VERSION.log"
echo "==> Triggering copr-cli buildscm (log: $LOG)"
status=0
copr-cli "${ARGS[@]}" 2>&1 | tee "$LOG" || status=$?
if [[ "$status" -ne 0 ]]; then
    echo >&2
    echo "error: COPR build failed or was refused (copr-cli exit $status)" >&2
    echo "       log saved to $LOG" >&2
    echo "       build pages: https://copr.fedorainfracloud.org/coprs/$OWNER/$PROJECT/builds/" >&2
    echo "       per-chroot build logs: copr-cli download-build <build-id> --logs --dest target/copr-logs" >&2
    exit "$status"
fi

if [[ "$NOWAIT" -eq 1 ]]; then
    echo
    echo "==> Submitted; watch it with: copr-cli watch-build <build-id>"
else
    echo
    echo "==> COPR build succeeded"
    BUILD_IDS="$(sed -n 's/^Created builds: //p' "$LOG" | tail -n 1)"
    if [[ -n "$BUILD_IDS" ]]; then
        echo "    fetch the x86_64 rpm with:"
        for id in $BUILD_IDS; do
            echo "      scripts/fetch-copr-rpm.sh $id"
        done
    else
        echo "    fetch the x86_64 rpm from the build id above with:"
        echo "      scripts/fetch-copr-rpm.sh <build-id>"
    fi
fi
