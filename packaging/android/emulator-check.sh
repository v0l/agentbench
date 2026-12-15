#!/usr/bin/env bash
set -euo pipefail
if [ $# -lt 3 ]; then
    echo "usage: $0 APK URL TOKEN [SHOT.png]" >&2
    echo "env: AVD (ab2100) PORT (5554) BACKEND (gl) EMULATOR_ARGS PIN (certificate fingerprint) SETTLE (seconds after boot, 40); run with the real HOME" >&2
    exit 2
fi
APK=$1; URL=$2; TOKEN=$3; SHOT=${4:-emulator-check.png}
AVD=${AVD:-ab2100}
PORT=${PORT:-5554}
BACKEND=${BACKEND:-gl}
PKG=io.v0l.agentbench
SERIAL=emulator-$PORT
SDK=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}
ADB=$SDK/platform-tools/adb
adb() { "$ADB" -s "$SERIAL" "$@"; }

wait_for() {
    local tries=$1; shift
    for _ in $(seq "$tries"); do
        if "$@"; then return 0; fi
        sleep 1
    done
    return 1
}
marker_seen() { adb logcat -d -s agentbench:I | grep -q "agentbench frame loop started"; }
dump_log() { adb logcat -d | grep -iE "agentbench|AndroidRuntime|FATAL|DEBUG|wgpu|died" | tail -40 >&2; }
booted() { [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; }

if "$ADB" devices | grep -q "^$SERIAL"; then
    echo "an emulator already answers on $SERIAL, stop it first" >&2
    exit 1
fi

START=$(date +%s)
read -ra EXTRA_ARGS <<<"${EMULATOR_ARGS:-}"
"$SDK/emulator/emulator" -avd "$AVD" -port "$PORT" -gpu swiftshader_indirect -memory 3072 \
    -no-window -no-boot-anim -no-audio -no-snapshot -read-only "${EXTRA_ARGS[@]}" \
    >"${TMPDIR:-/tmp}/emulator-$PORT.log" 2>&1 &
EMU=$!
trap 'adb emu kill >/dev/null 2>&1 || true; kill $EMU 2>/dev/null || true' EXIT

wait_for 300 booted || { echo "FAIL: the emulator did not boot" >&2; exit 1; }
echo "booted in $(($(date +%s) - START)) s"
sleep "${SETTLE:-40}"
adb install -r "$APK" >/dev/null
adb shell pm grant "$PKG" android.permission.POST_NOTIFICATIONS 2>/dev/null || true
adb shell am force-stop "$PKG"
adb shell run-as "$PKG" sh -c "'mkdir -p files; echo $BACKEND > files/probe'"
PAIRING="{\"url\":\"$URL\",\"token\":\"$TOKEN\"${PIN:+,\"pin\":\"$PIN\"}}"
printf '%s' "$PAIRING" | adb shell run-as "$PKG" sh -c "'cat > files/pairing.json'"
adb logcat -c
adb shell am start -W -n "$PKG/.MainActivity" >/dev/null
wait_for 60 marker_seen || { echo "FAIL: the app drew no frame" >&2; dump_log; exit 1; }
adb logcat -d -s agentbench:I | grep "agentbench frame loop started" | head -1
sleep 10
kill -0 $EMU 2>/dev/null || { echo "FAIL: the emulator died" >&2; exit 1; }
if ! adb shell dumpsys activity activities | grep -q "topResumedActivity=.*$PKG"; then
    echo "FAIL: the app is not in front" >&2
    adb shell dumpsys activity activities | grep topResumedActivity >&2
    adb logcat -d | grep -E "agentbench|AndroidRuntime|FATAL" | grep -v "Gms\|ProximityAuth\|MediaPlayer\|ImeTr\|ActivityManager\|ActivityTask" | tail -15 | cut -c1-300 >&2
    exit 1
fi
if adb logcat -d | grep -q "agentbench::client.*request failed"; then
    echo "FAIL: the server could not be reached" >&2
    adb logcat -d | grep "agentbench::client" | tail -3 >&2
    exit 1
fi
adb exec-out screencap -p >"$SHOT"
echo "screenshot $SHOT"
