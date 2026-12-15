#!/usr/bin/env bash
# Boot an x86_64 AVD, install the APK, pair it with a server and save a screenshot.
#
#   packaging/android/emulator-check.sh APK URL TOKEN [SHOT.png]
#
# The x86_64 emulator segfaults when the app creates its wgpu Vulkan device, so the app's probe
# file is written before the first launch and wgpu uses GL. Environment: AVD (default ab2100),
# PORT (default 5554), BACKEND (default gl), EMULATOR_ARGS. Give the shell 16000 MB when a
# server runs beside the emulator. Run it with the real HOME so ~ resolves.
set -euo pipefail
APK=${1:?apk}; URL=${2:?server url}; TOKEN=${3:?token}; SHOT=${4:-emulator-check.png}
AVD=${AVD:-ab2100}
PORT=${PORT:-5554}
BACKEND=${BACKEND:-gl}
PKG=io.v0l.agentbench
SERIAL=emulator-$PORT
SDK=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}
adb() { command "$SDK/platform-tools/adb" -s "$SERIAL" "$@"; }

wait_for() {
    local tries=$1; shift
    for _ in $(seq "$tries"); do
        if "$@"; then return 0; fi
        sleep 1
    done
    return 1
}
marker_seen() { adb logcat -d -s agentbench:I | grep -q "agentbench frame loop started"; }
booted() { [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; }

if "$SDK/platform-tools/adb" devices | grep -q "^$SERIAL"; then
    echo "an emulator already answers on $SERIAL, stop it first" >&2
    exit 1
fi

"$SDK/emulator/emulator" -avd "$AVD" -port "$PORT" -gpu swiftshader_indirect -memory 3072 \
    -no-window -no-boot-anim -no-audio -no-snapshot -read-only ${EMULATOR_ARGS:-} \
    >"${TMPDIR:-/tmp}/emulator-$PORT.log" 2>&1 &
EMU=$!
trap 'kill $EMU 2>/dev/null || true' EXIT

wait_for 300 booted || { echo "FAIL: the emulator did not boot" >&2; exit 1; }
adb install -r "$APK" >/dev/null
adb shell pm grant "$PKG" android.permission.POST_NOTIFICATIONS 2>/dev/null || true
adb shell run-as "$PKG" sh -c "echo $BACKEND > files/probe"
adb logcat -c
adb shell am start -W -a android.intent.action.VIEW \
    -d "'agentbench://pair?url=$URL&token=$TOKEN'" >/dev/null
wait_for 60 marker_seen || { echo "FAIL: the app drew no frame" >&2; exit 1; }
kill -0 $EMU 2>/dev/null || { echo "FAIL: the emulator died" >&2; exit 1; }
sleep 8
adb exec-out screencap -p >"$SHOT"
echo "screenshot $SHOT"
