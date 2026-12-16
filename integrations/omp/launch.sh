#!/bin/sh
# This file lives beside the bundled extension in one terminal's private directory.
# Find omp after login startup (Bun, Homebrew, etc.), without recursively executing
# this launcher or removing the `rowser` command from omp's inherited PATH.
dir=${0%/*}
real=
IFS=:
set -f
for bin in $PATH; do
    [ -n "$bin" ] && [ -f "$bin/omp" ] && [ -x "$bin/omp" ] || continue
    [ "$bin/omp" -ef "$0" ] && continue
    real=$bin/omp
    break
done
if [ -z "${real:-}" ]; then
    echo 'Rowser needs omp on your login PATH. Install omp, then open + omp again.' >&2
    exit 127
fi
# omp still dispatches subcommands after a leading -e. Leave explicit opt-outs,
# exclusive extension allowlists and existing user installations alone.
root=$HOME/${PI_CONFIG_DIR:-.omp}
agent=${PI_CODING_AGENT_DIR:-$root/agent}
next_profile=no
for arg do
    if [ "$next_profile" = yes ]; then agent=$root/profiles/$arg/agent; next_profile=no; continue; fi
    case $arg in
        --) break ;;
        --profile) next_profile=yes ;;
        --profile=*) agent=$root/profiles/${arg#--profile=}/agent ;;
        --no-extensions|--no-tools|--trusted-extension|--trusted-extension=*|"$dir/rowser.ts"|--extension="$dir/rowser.ts") exec "$real" "$@" ;;
    esac
done
if [ -f "$agent/extensions/rowser.ts" ]; then exec "$real" "$@"; fi
exec "$real" -e "$dir/rowser.ts" "$@"
