#!/usr/bin/env bash
# Runs the Android backend's device suite on every attached device or
# emulator (`docs/android.md`, "Testing"): builds `examples/android-device-tests`
# for the device's ABI with the instrumentation, installs it, keeps the screen
# on while it runs, and prints one line per test and a summary. Exits
# non-zero when any test fails or none ran.
#
# Usage: tools/android-device-test.sh [filter]   (a substring of test names)
#        tools/android-device-test.sh --self-test   (the verdict and the settings put back; no device)
set -uo pipefail
cd "$(dirname "$0")/.."

# Says how the run whose output is `$1` and whose exit code is `$2` went,
# one line per test, and fails unless the run is known to have completed
# with something passed and nothing failed (L6-F47). A complete run ends
# with `INSTRUMENTATION_CODE: -1` (`Activity.RESULT_OK`); one that stalled,
# crashed, or lost its device has no such line, whatever passed before.
#
# Each test is a block of `INSTRUMENTATION_STATUS: key=value` lines closed
# by `INSTRUMENTATION_STATUS_CODE: 1` (started), `0` (passed), `-2`
# (failed), or `-3` (skipped: it says why this device cannot run it).
verdict() {
    tr -d '\r' < "$1" | awk -v code="$2" '
        /^INSTRUMENTATION_STATUS: test=/ { test = substr($0, index($0, "=") + 1) }
        /^INSTRUMENTATION_STATUS: stack=/ { stack = substr($0, index($0, "=") + 1); collecting = 1; next }
        /^INSTRUMENTATION_STATUS: skipped=/ { why = substr($0, index($0, "=") + 1) }
        /^INSTRUMENTATION_/ { collecting = 0 }
        collecting { stack = stack "\n    " $0 }
        /^INSTRUMENTATION_STATUS_CODE: 1$/ { started++; running = test }
        /^INSTRUMENTATION_STATUS_CODE: 0$/ { print "ok      " test; passed++; stack = ""; running = "" }
        /^INSTRUMENTATION_STATUS_CODE: -2$/ { print "FAILED  " test "\n    " stack; failures++; stack = ""; running = "" }
        /^INSTRUMENTATION_STATUS_CODE: -3$/ { print "skipped " test "\n    " why; skipped++; why = ""; running = "" }
        /^INSTRUMENTATION_RESULT: shortMsg=/ { print "crashed: " substr($0, index($0, "=") + 1); failures++ }
        /^INSTRUMENTATION_FAILED/ { print "the instrumentation did not run: " $0; failures++ }
        /^INSTRUMENTATION_CODE: -1$/ { completed = 1 }
        END {
            printf "%d passed, %d failed", passed, failures
            if (skipped) printf ", %d skipped", skipped
            print ""
            if (running != "") print "unfinished: " running
            if (code != 0) print "the run ended with exit code " code
            if (!completed) print "the run did not complete"
            exit !(completed && code == 0 && failures == 0 && passed > 0 && started == passed + skipped)
        }
    '
}

# What `verdict` printed (`$1`) of the device `$2`, for the page GitHub shows
# of a run: how many passed, failed and were skipped, and each skipped test
# with its reason. In the log alone nobody sees that a test never runs.
summary() {
    awk -v device="$2" '
        /^skipped / { test = $2; next }
        test != "" { sub(/^ +/, ""); skipped = skipped "- `" test "`: " $0 "\n"; test = "" }
        /^[0-9]+ passed, / { counts = $0 }
        END {
            print "### Android device suite, " device "\n\n" (counts == "" ? "no result" : counts) "\n"
            if (skipped != "") print "Skipped, as this device cannot run them:\n\n" skipped
        }
    ' "$1"
}

# `$1` as one word of the device's shell, which reads what `adb shell` is
# given once more: a setting's value is data there, not commands (L6-F48).
quoted() {
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

# What the device had before the run: `<namespace> <key>` to its value, for
# the settings the suite changes, and the serial they belong to, once all are
# known. The suite puts back what it changes; a run that crashed or was
# stopped cannot.
settings=(
    "global stay_on_while_plugged_in"
    "secure enabled_accessibility_services"
    "secure accessibility_enabled"
    "system font_scale"
    "global animator_duration_scale"
    "secure high_text_contrast_enabled"
    "secure contrast_level"
    "system accelerometer_rotation"
    "system user_rotation"
)
# In the order of `settings`: the bash macOS has (3.2) knows no other arrays.
had=()
device=""
saved=""
night=""
checkjni=""

device_shell() {
    # Without a terminal, so nothing here eats the script's own input.
    adb -s "$device" shell "$@" < /dev/null | tr -d '\r'
}

# Runs a command on the device and puts what it printed in `answer`. Fails
# with 1 when the command failed, and with 2 when the device did not say how
# it went: an empty answer is a value, and no answer is not (L6-F48).
ask() {
    answer="$(device_shell "$* 2> /dev/null; echo answered=\$?")"
    case "$answer" in
        *answered=0) answer="${answer%answered=0}" ;;
        *answered=*) return 1 ;;
        *) return 2 ;;
    esac
    answer="${answer%$'\n'}"
}

# Remembers what device `$1` has. Fails, with nothing to put back, when the
# device does not say all of it: what is not known must not be changed.
save_device() {
    local i
    device="$1"
    for i in "${!settings[@]}"; do
        ask settings get "${settings[$i]}" || return 1
        had[$i]="$answer"
    done
    # A device without the command has a mode the suite does not change.
    ask cmd uimode night
    case $? in
        0) night="$(printf '%s' "$answer" | sed -n 's/^Night mode: *//p')" ;;
        1) night="" ;;
        *) return 1 ;;
    esac
    ask getprop debug.checkjni || return 1
    checkjni="$answer"
    saved="$1"
}

# Puts back what `save_device` found: a setting that was not there (`null`)
# is removed, and one that was empty is empty.
restore_device() {
    local i setting
    [ -n "$saved" ] || return 0
    device="$saved"
    for i in "${!settings[@]}"; do
        setting="${settings[$i]}"
        case "${had[$i]}" in
            null) ask settings delete "$setting" ;;
            *) ask settings put "$setting" "$(quoted "${had[$i]}")" ;;
        esac || echo "android-device-test: $setting was not put back (it was: ${had[$i]})" >&2
    done
    # Whatever word it was: a schedule of the person's own is one as well.
    if [ -n "$night" ]; then
        ask cmd uimode night "$(quoted "$night")" \
            || echo "android-device-test: night mode was not put back (it was: $night)" >&2
    fi
    ask setprop debug.checkjni "$(quoted "$checkjni")" \
        || echo "android-device-test: debug.checkjni was not put back (it was: $checkjni)" >&2
    saved=""
}

# `save_device` and `restore_device` over a device made of files in `$1`.
restores() {
    local store="$1" wrong=0 key value
    # `adb -s <serial> shell <words>`: the words are read by a shell again.
    adb() {
        shift 3
        [ ! -e "$store/unplugged" ] || return 1
        (eval "$*")
    }
    settings() {
        case "$1" in
            get) [ -e "$store/$2 $3" ] && cat "$store/$2 $3" || echo null ;;
            put) [ $# -eq 4 ] && printf '%s\n' "$4" > "$store/$2 $3" ;;
            delete) rm -f "$store/$2 $3" ;;
        esac
    }
    cmd() {
        [ $# -eq 2 ] && echo "Night mode: $(cat "$store/night")" || printf '%s\n' "$3" > "$store/night"
    }
    getprop() { cat "$store/$1"; }
    setprop() { printf '%s\n' "$2" > "$store/$1"; }
    # A shell that read it would run it, so it does nothing.
    value="a 'b' ; : \$HOME"
    printf '%s\n' "$value" > "$store/secure enabled_accessibility_services"
    printf '\n' > "$store/system font_scale"
    echo custom_schedule > "$store/night"
    echo > "$store/debug.checkjni"
    if save_device fake && [ "$saved" = fake ]; then
        for key in "${settings[@]}" night debug.checkjni; do
            echo changed > "$store/$key"
        done
        restore_device
    else
        echo "android-device-test: self-test: a device that answers was not saved" >&2
        wrong=1
    fi
    # Expects `$2` in the store's file `$1`; without `$2`, no such file.
    has() {
        local found="(none)"
        [ ! -e "$store/$1" ] || found="$(cat "$store/$1")"
        if [ "$found" != "${2-(none)}" ]; then
            echo "android-device-test: self-test: $1 was put back as: $found" >&2
            wrong=1
        fi
    }
    has "secure enabled_accessibility_services" "$value"
    has "system font_scale" ""
    has "secure accessibility_enabled"
    has "global stay_on_while_plugged_in"
    has "system user_rotation"
    has night custom_schedule
    has debug.checkjni ""
    # One that went away says nothing, and nothing of it is changed.
    touch "$store/unplugged"
    if save_device fake || [ -n "$saved" ]; then
        echo "android-device-test: self-test: a device that does not answer was saved" >&2
        wrong=1
    fi
    return "$wrong"
}

# `verdict` over runs that ended each way a run ends, and the settings put back.
self_test() {
    local log wrong=0
    log="$(mktemp)"
    # Expects `$1` (0 passes, 1 fails) of a run with exit code `$2` whose
    # output is the other arguments, one line each.
    expect() {
        local wanted="$1" code="$2" got=0
        shift 2
        printf '%s\r\n' "$@" > "$log"
        verdict "$log" "$code" > /dev/null || got=1
        if [ "$got" -ne "$wanted" ]; then
            echo "android-device-test: self-test: expected $wanted, got $got, of exit code $code and: $*" >&2
            wrong=1
        fi
    }
    local name='INSTRUMENTATION_STATUS: test=a' start='INSTRUMENTATION_STATUS_CODE: 1'
    local pass='INSTRUMENTATION_STATUS_CODE: 0' fail='INSTRUMENTATION_STATUS_CODE: -2'
    local skip='INSTRUMENTATION_STATUS_CODE: -3'
    local complete='INSTRUMENTATION_CODE: -1' cancelled='INSTRUMENTATION_CODE: 0'
    expect 0 0 "$name" "$start" "$name" "$pass" "$complete"
    # One that says it could not run is none that passed.
    expect 0 0 "$name" "$start" "$name" "$pass" "$name" "$start" "$name" "$skip" "$complete"
    expect 1 0 "$name" "$start" "$name" "$skip" "$complete"
    # Stalled twice, or the device went away: the last run's code says so.
    expect 1 124 "$name" "$start" "$name" "$pass" "$name" "$start"
    expect 1 1 "$name" "$start" "$name" "$pass"
    # The output ended early while adb said all was well.
    expect 1 0 "$name" "$start" "$name" "$pass"
    expect 1 0 "$name" "$start" "$name" "$pass" "$name" "$start" "$complete"
    expect 1 0 "$name" "$start" "$name" "$fail" "$cancelled"
    expect 1 0 "$name" "$start" "$name" "$pass" "$cancelled"
    expect 1 0 'INSTRUMENTATION_RESULT: shortMsg=Process crashed.' "$cancelled"
    expect 1 0 "$complete"
    expect 1 0 ''
    # The page of the run names what was skipped, and why.
    printf '%s\n' "$name" "$start" "$name" "$pass" 'INSTRUMENTATION_STATUS: test=b' "$start" \
        'INSTRUMENTATION_STATUS: skipped=no TalkBack here' "$skip" "$complete" > "$log"
    local page
    page="$(verdict "$log" 0 > "$log.said"; summary "$log.said" "a phone")"
    if [ "$page" != $'### Android device suite, a phone\n\n1 passed, 0 failed, 1 skipped\n\nSkipped, as this device cannot run them:\n\n- `b`: no TalkBack here' ]; then
        echo "android-device-test: self-test: the summary says: $page" >&2
        wrong=1
    fi
    rm -f "$log" "$log.said"
    local store
    store="$(mktemp -d)"
    # In a shell of its own, whose `adb` is not one.
    (restores "$store") || wrong=1
    rm -rf "$store"
    [ "$wrong" -eq 0 ] && echo "android-device-test: self-test: ok"
    return "$wrong"
}

if [ "${1:-}" = --self-test ]; then
    self_test
    exit
fi

# shellcheck source=tools/android-env.sh
source tools/android-env.sh
# Git Bash would rewrite the device's paths (`/data/local/tmp`) otherwise.
export MSYS_NO_PATHCONV=1

filter="${1:-}"
package="dev.rustnative.devicetests"
runner="$package/dev.rustnative.android.RnInstrumentation"
target_dir="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' | sed 's/\\\\/\//g')"
apk="$target_dir/rustnative/android/android-device-tests/app/build/outputs/apk/debug/app-debug.apk"

trap restore_device EXIT
trap 'exit 130' INT TERM

serials="${ANDROID_SERIAL:-$(adb devices | awk 'NR > 1 && $2 == "device" { print $1 }')}"
if [ -z "$serials" ]; then
    echo "android-device-test: no device or emulator is attached (adb devices)" >&2
    exit 1
fi

failed=0
for serial in $serials; do
    abi="$(adb -s "$serial" shell getprop ro.product.cpu.abi | tr -d '\r')"
    model="$(adb -s "$serial" shell getprop ro.product.model | tr -d '\r')"
    api="$(adb -s "$serial" shell getprop ro.build.version.sdk | tr -d '\r')"
    echo "== $model ($serial, API $api, $abi)"
    # Before its first unlock a device starts no application that keeps its
    # files behind the lock, and `am instrument -w` waits for ever.
    if [ "$(adb -s "$serial" shell am get-started-user-state 0 | tr -d '\r')" = RUNNING_LOCKED ]; then
        echo "android-device-test: $serial has not been unlocked since it started" >&2
        exit 1
    fi
    if ! (cd examples/android-device-tests && cargo run -q --manifest-path ../../Cargo.toml -p rustnative-cli -- build android --abi "$abi" --instrumentation); then
        echo "android-device-test: the build failed" >&2
        exit 1
    fi
    if ! adb -s "$serial" install -r -t "$apk"; then
        echo "android-device-test: the install failed (on some devices, confirm the install on the device)" >&2
        exit 1
    fi
    # A test needs notifications not allowed yet, as at a first start, and an
    # earlier run allowed them. Before API 33 there is nothing to take back.
    adb -s "$serial" shell pm revoke "${runner%%/*}" android.permission.POST_NOTIFICATIONS > /dev/null 2>&1
    if ! save_device "$serial"; then
        echo "android-device-test: $serial does not say what its settings are: nothing was changed" >&2
        exit 1
    fi
    # Keep the screen on while plugged in for the run.
    adb -s "$serial" shell svc power stayon usb
    # Every JNI call checked, in the process the instrumentation starts: a
    # stale reference or an overflowing table ends the run and says where.
    adb -s "$serial" shell setprop debug.checkjni 1
    if [ "$(device_shell getprop debug.checkjni)" != 1 ]; then
        echo "android-device-test: CheckJNI could not be turned on" >&2
        exit 1
    fi
    log="$(mktemp)"
    # A run takes a few minutes; an emulator whose graphics stall can leave
    # `am instrument -w` waiting forever. Bound it, say which test it stopped
    # in, and give a stalled run one more try.
    for attempt in 1 2; do
        timeout 600 adb -s "$serial" shell am instrument -r -w -e filter "$(quoted "$filter")" "$runner" > "$log" 2>&1
        code=$?
        [ "$code" -ne 124 ] && break
        last="$(grep '^INSTRUMENTATION_STATUS: test=' "$log" | tail -1 | cut -d= -f2-)"
        echo "android-device-test: the run stalled for 10 minutes (attempt $attempt) in ${last:-its first test}" >&2
        adb -s "$serial" shell am force-stop "${runner%%/*}" > /dev/null 2>&1
    done
    restore_device
    outcome=0
    verdict "$log" "$code" > "$log.said" || outcome=1
    cat "$log.said"
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        summary "$log.said" "$model, API $api" >> "$GITHUB_STEP_SUMMARY"
    fi
    rm -f "$log.said"
    if [ "$outcome" -ne 0 ]; then
        failed=1
        echo "-- raw output: $log"
    else
        rm -f "$log"
    fi
done
exit "$failed"
