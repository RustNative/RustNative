#!/usr/bin/env python3
"""Fails on a ZAP finding of medium risk or higher (Task 8.3).

Usage: python3 -I tools/gate/zap.py <report.json> | --lint | --self-test

`report.json` is what `zap-baseline.py -J` writes. Its own exit status does
not tell the risks apart, so this reads each alert's `riskcode`: 0 is
information, 1 low, 2 medium, 3 high. A finding judged and accepted is in
`zap-accepted.toml`, with an owner and a reason. A report without a scanned
site, or an alert without a risk this knows, fails too: a scan that reached
nothing found nothing. `--lint` checks the accepted ones alone.
"""
import json
import pathlib
import sys
import tomllib

ACCEPTED = pathlib.Path(__file__).resolve().parent / "zap-accepted.toml"
RISKS = {"0": "information", "1": "low", "2": "medium", "3": "high"}
KEYS = {"alert", "owner", "reason"}


def entry_problems(entries):
    found, seen = [], set()
    for number, entry in enumerate(entries, 1):
        name = f"accepted entry {number} ({entry.get('alert', 'no alert')})"
        for key in sorted(KEYS - entry.keys() | {k for k in KEYS & entry.keys() if not str(entry[k]).strip()}):
            found.append(f"{name}: no {key}")
        for key in sorted(entry.keys() - KEYS):
            found.append(f"{name}: unknown key {key}")
        if entry.get("alert") in seen:
            found.append(f"{name}: twice")
        seen.add(entry.get("alert"))
    return found


def problems(report, entries):
    found = entry_problems(entries)
    sites = report.get("site") if isinstance(report, dict) else None
    if not sites or not all("alerts" in site for site in sites):
        return found + ["the report names no scanned site: the scan reached nothing"]
    accepted, met = {entry.get("alert") for entry in entries}, set()
    for site in sites:
        for alert in site["alerts"]:
            reference = str(alert.get("alertRef") or alert.get("pluginid"))
            code = str(alert.get("riskcode"))
            risk = RISKS.get(code)
            met.add(reference)
            if (risk is None or int(code) >= 2) and reference not in accepted:
                places = [place.get("uri", "?") for place in alert.get("instances", [])]
                found.append(f"{risk or f'unknown risk {code}'}: {reference} {alert.get('name', '')} at {', '.join(places[:5]) or site.get('@name')}")
    return found + [f"accepted {alert} is not found any more: take it out" for alert in sorted(accepted - met, key=str)]


def self_test():
    alert = lambda reference, risk: {"alertRef": reference, "name": "planted", "riskcode": risk, "instances": [{"uri": "http://127.0.0.1/"}]}
    report = lambda *alerts: {"site": [{"@name": "http://127.0.0.1:8080", "alerts": list(alerts)}]}
    entry = {"alert": "3-1", "owner": "a", "reason": "r"}
    low, medium, high = alert("1-1", "1"), alert("2-1", "2"), alert("3-1", "3")
    assert problems(report(), []) == [] and problems(report(alert("0", "0"), low), []) == []
    assert problems(report(low, high), [entry]) == [], "an accepted finding passes"
    # Planted: each must be found.
    found = problems(report(low, medium, high), [])
    assert len(found) == 2 and found[0].startswith("medium: 2-1") and found[1].startswith("high: 3-1"), found
    assert problems(report(medium, high), [entry]) == problems(report(medium), []), "one accepted finding hides no other"
    assert problems(report(alert("4", None)), []) and problems(report(alert("4", "9")), []), "an unknown risk"
    for nothing in ({}, [], {"site": []}, {"site": [{"@name": "x"}]}):
        assert problems(nothing, []), f"a scan of nothing passed: {nothing}"
    assert problems(report(low), [entry]) == ["accepted 3-1 is not found any more: take it out"]
    for wrong in ({**entry, "reason": " "}, {"alert": "3-1"}, {**entry, "until": "x"}):
        assert problems(report(high), [wrong]), f"accepted {wrong}"
    assert problems(report(high), [entry, entry]), "one twice"
    print("zap self-test: ok")


def main(argv):
    if argv == ["--self-test"]:
        self_test()
        return 0
    entries = tomllib.loads(ACCEPTED.read_text(encoding="utf-8")).get("accepted", [])
    if argv == ["--lint"]:
        found = entry_problems(entries)
    elif len(argv) == 1 and not argv[0].startswith("-"):
        found = problems(json.loads(pathlib.Path(argv[0]).read_text(encoding="utf-8")), entries)
    else:
        sys.exit(__doc__)
    print("\n".join(found) or f"zap: nothing of medium risk or higher ({len(entries)} accepted)")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
