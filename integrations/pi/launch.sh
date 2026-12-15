#!/bin/sh
# This file lives beside the bundled extension in one terminal's private directory.
# Find Pi after login startup (nvm, Homebrew, etc.), without recursively executing
# this launcher or removing the `rowser` command from Pi's inherited PATH.
dir=${0%/*}
real=
IFS=:
set -f
for bin in $PATH; do
    [ -n "$bin" ] && [ -f "$bin/pi" ] && [ -x "$bin/pi" ] || continue
    [ "$bin/pi" -ef "$0" ] && continue
    real=$bin/pi
    break
done
if [ -z "${real:-}" ]; then
    echo 'Rowser needs the Pi coding agent on your login PATH. Install Pi, then open + Pi again.' >&2
    exit 127
fi
# Leave management commands, explicit opt-outs and existing user installations alone.
case ${1:-} in
    auth|mcp|install|remove|uninstall|update|list|config|--version|-v|--help|-h) exec "$real" "$@" ;;
esac
agent=${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}
next_dir=no
for arg do
    if [ "$next_dir" = yes ]; then agent=$arg; next_dir=no; continue; fi
    case $arg in
        --) break ;;
        --agent-dir) next_dir=yes ;;
        --no-extensions|-ne|"$dir/rowser.ts") exec "$real" "$@" ;;
    esac
done
if [ -f "$agent/extensions/rowser.ts" ]; then exec "$real" "$@"; fi
exec "$real" --extension "$dir/rowser.ts" "$@"
