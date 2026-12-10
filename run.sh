#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${CEF_PATH:-}" ]]; then
    if [[ -d "$HOME/.local/share/cef-proprietary" ]]; then
        export CEF_PATH="$HOME/.local/share/cef-proprietary"
    else
        export CEF_PATH="$HOME/.local/share/cef"
    fi
fi

PROFILE="release"
if [[ "${1:-}" == "--debug" ]]; then
    PROFILE="debug"
    shift
elif [[ "${1:-}" == "--release" ]]; then
    PROFILE="release"
    shift
fi

BIN="$SCRIPT_DIR/target/$PROFILE/rowser"

run_cargo() {
    if command -v mise >/dev/null 2>&1 && [[ -f "$SCRIPT_DIR/mise.toml" ]]; then
        mise exec -- cargo "$@"
    else
        cargo "$@"
    fi
}

if [[ ! -x "$BIN" ]]; then
    echo "[rowser] Building ($PROFILE)..."
    if [[ "$PROFILE" == "release" ]]; then
        (cd "$SCRIPT_DIR" && run_cargo build --release)
    else
        (cd "$SCRIPT_DIR" && run_cargo build)
    fi
fi

exec "$BIN" "$@"
