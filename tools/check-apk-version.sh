#!/usr/bin/env bash
# Reads versionCode and versionName back from a built APK and compares them with Cargo.toml (issue #29).
# The expected values come from the same rule the build uses (AppVersion.java). Needs Java and ANDROID_HOME.
set -euo pipefail
apk=$1
root=$(cd "$(dirname "$0")/.." && pwd)
want=$(java "$root/android/buildSrc/src/main/java/dev/vetro/version/AppVersion.java" "$root/Cargo.toml")
aapt2=$(ls -d "$ANDROID_HOME"/build-tools/*/ | sort -V | tail -n 1)aapt2
got=$("$aapt2" dump badging "$apk" | grep '^package:')
echo "$got"
if [[ "$got" != *"$want"* ]]; then
    echo "::error::$apk does not have the version of Cargo.toml: expected $want"
    exit 1
fi
echo "Version metadata OK: $apk ($want)"
