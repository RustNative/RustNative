#!/usr/bin/env bash
# Runs a command the way the Linux backend's tests need it run
# (`docs/superpowers/plans/2026-09-29-linux-milestone-34.md`, "Verification
# gate"):
#
#   tools/linux-session.sh <wayland|x11|xvfb> <command> [args...]
#   tools/linux-session.sh check <wayland|xvfb>
#
# `check` runs a session of that kind and fails when its server outlives it.
#
# - a private D-Bus session bus, so the AT-SPI2 accessibility bus, fake
#   portals, and fake notification servers a test registers never reach the
#   person's own session;
# - the chosen display server. `wayland` and `xvfb` always start their own, a
#   headless Weston and an Xvfb, and stop it after the run: nothing the
#   command does reaches the person's desktop or clipboard. `x11` is the one
#   that uses the session's own X server (WSLg's Xwayland, say) when it is
#   reachable, and an Xvfb otherwise;
# - `GDK_BACKEND` pinned, so GTK cannot quietly pick the other one.
set -euo pipefail

usage() {
    echo "usage: $0 <wayland|x11|xvfb> <command> [args...]" >&2
    echo "       $0 check <wayland|xvfb>" >&2
    exit 2
}

server="${1:-}"
shift || true
check=""
if [[ "$server" == "check" ]]; then
    [[ $# -eq 1 && ("$1" == "wayland" || "$1" == "xvfb") ]] || usage
    check="$1"
elif [[ "$server" != "wayland" && "$server" != "x11" && "$server" != "xvfb" ]] || [[ $# -eq 0 ]]; then
    usage
fi

# Everything this run starts or creates is undone by the one EXIT trap
# (L4-F22: a second `trap … EXIT` replaced this one, and the display
# server outlived the run). Add to these lists; never set another trap.
cleanup_pids=()
cleanup_paths=()
cleanup() {
    for pid in "${cleanup_pids[@]:-}"; do
        [[ -n "$pid" ]] && kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true
    done
    for path in "${cleanup_paths[@]:-}"; do
        if [[ -n "$path" ]]; then rm -rf "$path"; fi
    done
}
trap cleanup EXIT

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
if [[ ! -d "$XDG_RUNTIME_DIR" ]]; then
    XDG_RUNTIME_DIR="$(mktemp -d)"
    export XDG_RUNTIME_DIR
fi

# The names of the servers a run starts, from the run's pid. The check below
# looks for these same names, so that the two cannot drift apart (they had:
# the check looked for display numbers no longer given out).
#
# Of one run alone: two that met on one number shared a server, and the first
# to end took it from the other.
display_of() {
    echo ":$((100 + $1 % 50000))"
}
socket_of() {
    echo "rustnative-test-$1"
}

x11_reachable() {
    [[ -n "${DISPLAY:-}" ]] && xdotool getdisplaygeometry >/dev/null 2>&1
}

start_weston() {
    # Always a compositor of this run's own, on every machine: on the
    # session's (WSLg's among them) the tests would open their windows on the
    # person's desktop and write to the person's clipboard.
    if ! command -v weston >/dev/null; then
        echo "linux-session: weston is missing (package weston); \`wayland\` runs the command on a headless Weston of its own" >&2
        exit 1
    fi
    # In a runtime directory of the run's own as well: Weston's socket and its
    # lock go with it, and so does the accessibility bus's. That one has the
    # same name in every session without an X server, so that a second run, or
    # the person's own session, would lose its bus to this one.
    XDG_RUNTIME_DIR="$(mktemp -d)"
    export XDG_RUNTIME_DIR
    cleanup_paths+=("$XDG_RUNTIME_DIR")
    local socket socket_path weston_log weston_pid
    socket="$(socket_of $$)"
    socket_path="$XDG_RUNTIME_DIR/$socket"
    weston_log="$XDG_RUNTIME_DIR/weston.log"
    weston --backend=headless --no-config --socket="$socket" --idle-time=0 >"$weston_log" 2>&1 &
    weston_pid="$!"
    cleanup_pids+=("$weston_pid")
    for _ in $(seq 1 200); do
        [[ -S "$socket_path" ]] && break
        kill -0 "$weston_pid" 2>/dev/null || break
        sleep 0.05
    done
    if [[ ! -S "$socket_path" ]]; then
        echo "linux-session: Weston ended, or gave no socket within 10 s, at $socket_path; its output:" >&2
        cat "$weston_log" >&2
        exit 1
    fi
    export WAYLAND_DISPLAY="$socket"
}

start_xvfb() {
    local display
    display="$(display_of $$)"
    Xvfb "$display" -screen 0 1600x1000x24 -nolisten tcp >/dev/null 2>&1 &
    cleanup_pids+=("$!")
    export DISPLAY="$display"
    for _ in $(seq 1 100); do
        x11_reachable && break
        sleep 0.05
    done
}

# Whether a server of the run with pid $1 is still there; prints it.
server_left() {
    local status=0
    pgrep -fl "(Xvfb $(display_of "$1")|weston .*--socket=$(socket_of "$1"))( |\$)" || status=$?
    # 1 is "none found"; anything else says nothing about servers.
    if [[ $status -gt 1 ]]; then
        echo "linux-session: pgrep failed ($status), so nothing was checked" >&2
        exit 1
    fi
    return "$status"
}

if [[ -n "$check" ]]; then
    "$0" "$check" true &
    run="$!"
    wait "$run"
    sleep 1
    if server_left "$run"; then
        echo "linux-session: the \`$check\` server above outlived its run (L4-F22)" >&2
        exit 1
    fi
    # The canary: a server started the same way and left running is seen.
    if [[ "$check" == "wayland" ]]; then start_weston; else start_xvfb; fi
    if ! server_left $$; then
        echo "linux-session: a \`$check\` server left running on purpose was not seen; this check can no longer fail" >&2
        exit 1
    fi
    echo "linux-session: \`$check\` stops its server, and one left running is seen"
    exit 0
fi

case "$server" in
wayland)
    start_weston
    # The session's X server is as much the person's desktop, and an
    # inherited connection would go before the name.
    unset DISPLAY WAYLAND_SOCKET
    export GDK_BACKEND=wayland
    export RUSTNATIVE_CLIPBOARD_TESTS=1
    ;;
x11 | xvfb)
    # `xvfb` always starts a private X server: the one place a test can
    # inject real input (XTest) and have it land, because no compositor
    # decides focus there. `x11` prefers the session's own server.
    if [[ "$server" == "xvfb" ]] || ! x11_reachable; then
        start_xvfb
        # The tests that write the clipboard run where it is nobody's.
        export RUSTNATIVE_CLIPBOARD_TESTS=1
    fi
    export GDK_BACKEND=x11
    if [[ "$server" == "xvfb" ]]; then
        # Tests that inject input through XTest run only here.
        export RUSTNATIVE_PRIVATE_X=1
    fi
    ;;
esac

# GTK's own accessibility goes to the AT-SPI2 bus, which the private session
# activates on demand (`org.a11y.Bus`).
export GTK_A11Y=atspi
export NO_AT_BRIDGE=0

# GLib counts the live instances of each type only when told to as it
# starts; the inspector and the leak tests read the counts.
export GOBJECT_DEBUG="${GOBJECT_DEBUG:-instance-count}"

# The private bus starts nothing but the accessibility bus on demand. A
# desktop's own services (the portal, a keyring, a notification server)
# would otherwise be started by the first call to their name — and differ
# from one distribution to the next — taking names the tests' fakes must own
# and routing dialogs to a portal instead of GTK's in-process chooser.
#
# With RUSTNATIVE_OTHER_USER the bus also lets other users in, which a
# session bus never does: the tests that a call from one is refused need one
# that arrives.
other_users=""
if [[ -n "${RUSTNATIVE_OTHER_USER:-}" ]]; then
    other_users='<allow user="*"/>'
fi
bus_dir="$(mktemp -d)"
cleanup_paths+=("$bus_dir")
mkdir -p "$bus_dir/services"
for dir in /usr/share/dbus-1/services /usr/local/share/dbus-1/services; do
    [[ -f "$dir/org.a11y.Bus.service" ]] && ln -sf "$dir/org.a11y.Bus.service" "$bus_dir/services/"
done
cat > "$bus_dir/session.conf" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <keep_umask/>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <servicedir>$bus_dir/services</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
    $other_users
  </policy>
</busconfig>
CONF
# GTK 4.14 looks the accessibility bus up the first time a window is
# created, and when that lookup fails (the bus launcher still starting, or
# slow under load) it prints `Unrecognized accessibility backend "atspi"`
# and leaves every window off the bus for the rest of the run. So the bus is
# started here, before the command, and its address handed to GTK in
# `AT_SPI_BUS_ADDRESS`, which GTK reads before asking the session bus. If it
# cannot be started the reason is printed, and only the tests that read the
# accessible tree fail.
# shellcheck disable=SC2016 # expanded by the inner shell
dbus-run-session --config-file="$bus_dir/session.conf" -- bash -c '
    reply=""
    if ! command -v gdbus >/dev/null; then
        echo "linux-session: gdbus is missing (libglib2.0-bin); the accessibility bus is left to GTK" >&2
    else
        for _ in $(seq 1 100); do
            reply="$(gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus \
                --method org.a11y.Bus.GetAddress 2>/dev/null)" && break
            reply=""
            sleep 0.1
        done
        address="$(printf "%s" "$reply" | sed -nE "s/^\(\x27(.+)\x27,\)\$/\1/p")"
        if [[ -n "$address" ]]; then
            export AT_SPI_BUS_ADDRESS="$address"
        else
            echo "linux-session: org.a11y.Bus gave no address within 10 s (is at-spi2-core installed?); accessibility tests will not find their windows" >&2
        fi
    fi
    # The private bus is the system bus too, so a test can stand in for
    # logind, and nothing a test does reaches the machine itself.
    export DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
    exec "$@"
' linux-session "$@"
