#!/usr/bin/env bash
set -euo pipefail

recipe_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "${1:-$recipe_root}"
root=$(pwd -P)
: "${GUARDED_CARGO:?Set GUARDED_CARGO to the path of the guarded Cargo executable}"

revision=$(git rev-parse --verify HEAD)
git_root=$(git rev-parse --show-toplevel)
changes=$(git status --porcelain --untracked-files=all)
if [[ $git_root != "$root" || ! $revision =~ ^[0-9a-f]{40}$ || -n $changes ]]; then
    echo "Keeper image staging requires a clean Logkeeper source checkout" >&2
    exit 1
fi

build_dir="$root/target/image-build"
LOGKEEPER_BUILD_REVISION="$revision" "$GUARDED_CARGO" logkeeper build --locked --release --all-features -p logkeeper-server --bin logkeeper \
    --target aarch64-unknown-linux-musl --target x86_64-unknown-linux-musl --target-dir "$build_dir"

current_revision=$(git rev-parse --verify HEAD)
changes=$(git status --porcelain --untracked-files=all)
if [[ $current_revision != "$revision" || -n $changes ]]; then
    echo "Logkeeper source changed during keeper image staging" >&2
    exit 1
fi

mkdir -p target/keeper-image/{arm64,amd64}
rm -f target/keeper-image/revision
install -m 0555 "$build_dir/aarch64-unknown-linux-musl/release/logkeeper" target/keeper-image/arm64/logkeeper
install -m 0555 "$build_dir/x86_64-unknown-linux-musl/release/logkeeper" target/keeper-image/amd64/logkeeper
printf '%s\n' "$revision" > target/keeper-image/revision
