#!/usr/bin/env bash
# scripts/android-emulator-settle.sh — wait until a booted Android emulator's
# system services answer, then close a system dialog and wake the screen.
#
# Why this exists (#346)
# ----------------------
# `sys.boot_completed` is set before every system service answers. A release
# run's gate-native-android sent `adb shell am broadcast -a
# android.intent.action.CLOSE_SYSTEM_DIALOGS` 40 ms after the property turned
# "1", and adb exited 255: the activity manager was not there yet. No Sky code
# had run. So this script waits, with one bound for the whole wait, for:
#
#   1. the adb transport (`adb wait-for-device`),
#   2. `sys.boot_completed` = 1,
#   3. the activity and package services (`service check activity|package`
#      say "found"),
#   4. the package manager answering (`cmd package list packages` lists
#      `package:android`),
#
# and then runs each setup call (the close-dialogs broadcast, the wake key)
# with a bounded retry. Past the bound it FAILS, naming the step that did not
# answer and its last output. It never skips a step.
#
# Usage:  scripts/android-emulator-settle.sh
#   SKY_EMULATOR_SETTLE_SECS  the whole bound in seconds (default 600)
#   ANDROID_SERIAL            the device, as adb reads it (optional)

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=lib/with-timeout.sh
source "$ROOT/scripts/lib/with-timeout.sh"

BUDGET="${SKY_EMULATOR_SETTLE_SECS:-600}"
case "$BUDGET" in
    '' | *[!0-9]*)
        echo "android-emulator-settle: SKY_EMULATOR_SETTLE_SECS must be a whole number of seconds" >&2
        exit 2
        ;;
esac
DEADLINE=$((SECONDS + BUDGET))
LAST=""

# One adb call, bounded so a wedged transport cannot hang the wait.
adb_once() {
    LAST="$(with_timeout 30 adb "$@" 2>&1)"
}

# wait_for <what> <grep-pattern> <adb args...>: repeat the adb call until it
# exits 0 and its output matches the pattern, or the bound passes.
wait_for() {
    local what="$1" pattern="$2"
    shift 2
    local tries=0
    while :; do
        tries=$((tries + 1))
        if adb_once "$@" && printf '%s\n' "$LAST" | grep -Eq -- "$pattern"; then
            echo "android-emulator-settle: $what (try $tries, ${SECONDS}s)"
            return 0
        fi
        if [ "$SECONDS" -ge "$DEADLINE" ]; then
            echo "android-emulator-settle: FAILED: $what did not answer within ${BUDGET}s ($tries tries)." >&2
            echo "android-emulator-settle: the last call was: adb $*" >&2
            echo "android-emulator-settle: its last output was: ${LAST:-<none>}" >&2
            exit 1
        fi
        sleep 2
    done
}

remaining() {
    local r=$((DEADLINE - SECONDS))
    [ "$r" -lt 1 ] && r=1
    echo "$r"
}

if ! with_timeout "$(remaining)" adb wait-for-device; then
    echo "android-emulator-settle: FAILED: no adb device came online within ${BUDGET}s" >&2
    exit 1
fi
wait_for "sys.boot_completed is 1" '^1[[:space:]]*$' shell getprop sys.boot_completed
# `service check` prints "Service activity: found" or "...: not found".
wait_for "the activity service is up" ': found' shell service check activity
wait_for "the package service is up" ': found' shell service check package
wait_for "the package manager answers" '^package:android[[:space:]]*$' shell cmd package list packages
# The setup calls themselves, each retried within the same bound.
wait_for "closed the system dialogs" 'Broadcast completed' \
    shell am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS
wait_for "woke the screen" '.*' shell input keyevent KEYCODE_WAKEUP
echo "android-emulator-settle: the emulator is ready"
