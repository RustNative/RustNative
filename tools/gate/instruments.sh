#!/usr/bin/env bash
# What the tests need beside cargo, for `gate.sh` and the pre-push hook
# (sourced): required, unless GATE_WITHOUT names it. Without that a test that
# needs one skips and counts as passed, and the gate said nothing (L11-F2).

for instrument in ${GATE_WITHOUT:-}; do
    case "$instrument" in browser | node) ;; *) echo "GATE_WITHOUT: browser, node or both, not '$instrument'" >&2; exit 2 ;; esac
done

without() {
    local instrument
    for instrument in ${GATE_WITHOUT:-}; do [ "$instrument" != "$1" ] || return 0; done
    return 1
}

require_instruments() {
    export RUSTNATIVE_BROWSER_REQUIRED=1 RUSTNATIVE_NODE_REQUIRED=1
    if without browser; then unset RUSTNATIVE_BROWSER_REQUIRED; fi
    if without node; then unset RUSTNATIVE_NODE_REQUIRED; fi
}

# not_proved <log of tests>...: what the run says nothing about. A test can
# be skipped with a browser there too, for what its driver lacks.
not_proved() {
    if without browser; then echo "== NOT PROVED: every test that needs a browser (GATE_WITHOUT)"; fi
    if without node; then echo "== NOT PROVED: every test that needs Node.js (GATE_WITHOUT)"; fi
    local log
    for log in "$@"; do
        if [ -f "$log" ]; then sed -n 's/^skipped \([A-Za-z0-9_: -]*:.*\)/   skipped: \1/p' "$log"; fi
    done
}
