#!/usr/bin/env bash
# Print the toolchain and disk availability for a wave worktree.
set -u
cd -- "$(dirname -- "$0")/../.." || exit 1

LK_TOOLS=${LK_TOOLS:-"$HOME/code/codesign-agents/tools"}
lake=${LAKE:-lake}
if [[ "$lake" == lake ]] && ! command -v lake >/dev/null; then
    lake="$HOME/.elan/bin/lake"
fi
z3=${VERUS_Z3_PATH:-z3}
if [[ "$z3" == z3 ]] && ! command -v z3 >/dev/null; then
    for candidate in "$LK_TOOLS/bin/z3" "$LK_TOOLS/z3" "$LK_TOOLS"/z3-4.16.0*/bin/z3; do
        if [[ -f "$candidate" && -x "$candidate" ]]; then
            z3=$candidate
            break
        fi
    done
fi
java=${JAVA_BIN:-${JAVA_HOME:+"$JAVA_HOME/bin/java"}}
if [[ -z "$java" ]]; then
    java=java
    if [[ -x "$HOME/cycle3/jdk/Contents/Home/bin/java" ]]; then
        java="$HOME/cycle3/jdk/Contents/Home/bin/java"
    fi
fi

status=0
probe() {
    printf '\n$'
    printf ' %q' "$@"
    printf '\n'
    "$@" || status=1
}

probe hostname -s
probe df -h "$HOME"
probe git rev-parse HEAD
probe cargo --version
(cd verification/lean && probe "$lake" --version && exit "$status") || status=1
probe "$LK_TOOLS/verus" --version
probe "$z3" --version
probe "$java" -version

# POSIX df reports KiB when -k is supplied. The launch override requires 30 GiB.
available_kib=$(df -Pk "$HOME" | awk 'NR == 2 { print $4 }')
if [[ ! "$available_kib" =~ ^[0-9]+$ ]] || (( available_kib < 30 * 1024 * 1024 )); then
    printf '\nWave requires at least 30 GiB free under %s.\n' "$HOME" >&2
    status=1
fi
exit "$status"
