#!/usr/bin/env bash
set -uo pipefail
SCRIPT=$(dirname "$0")/emulator-check.sh
out=$("$SCRIPT" 2>&1)
code=$?
[ "$code" = 2 ] || { echo "FAIL: expected exit 2 with no arguments, got $code"; exit 1; }
grep -q "^usage: .*APK URL TOKEN" <<<"$out" || { echo "FAIL: no usage line: $out"; exit 1; }
out=$("$SCRIPT" a.apk https://x 2>&1)
[ $? = 2 ] || { echo "FAIL: two arguments must print usage"; exit 1; }
echo "ok usage"
