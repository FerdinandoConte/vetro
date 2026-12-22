#!/usr/bin/env bash
# One shard of the deletion experiment (.github/workflows/mutants.yml): each mutant is tested against its own crate's
# tests, then the survivors against the whole workspace's tests. Changes the working tree in place: CI only.
# usage: run-shard.sh SHARD SHARDS OUT_DIR [MISSED.txt ...]   (LIST_ARGS: extra `cargo mutants --list` filters)
set -euo pipefail
here=$(dirname "$0")
shard=$1 shards=$2 out=$3
shift 3
mkdir -p "$out"

# Test code outside `#[cfg(test)]` modules, and the Android JNI and codec code, which only builds for Android.
list=(--list --json
  --exclude '**/invariants.rs' --exclude '**/hw_tests.rs' --exclude 'crates/vetro-client/src/android/**')

# 2 = some mutants survived, 3 = some timed out: both are results. Anything else (a failing baseline is 4) is an error.
mutants() {
  local code=0
  cargo mutants --in-place --cap-lints=true --minimum-test-timeout 60 "$@" || code=$?
  [[ $code == 0 || $code == 2 || $code == 3 ]]
}

# shellcheck disable=SC2086 # LIST_ARGS is a list of words
n=$(cargo mutants "${list[@]}" ${LIST_ARGS:-} | python "$here/shard.py" "$shard" "$shards" "$out/own.toml" "$@")
echo "shard $shard/$shards: $n mutants"
[[ $n -gt 0 ]] || exit 0
mutants --config "$out/own.toml" -o "$out/own"

missed=$out/own/mutants.out/missed.txt
[[ -s $missed ]] || exit 0
cargo mutants "${list[@]}" | python "$here/shard.py" 0 1 "$out/workspace.toml" "$missed"
mutants --config "$out/workspace.toml" -o "$out/workspace" --test-workspace=true
