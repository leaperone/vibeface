"""Use Cargo's stable HTML timing output without publishing the HTML."""
import json
import math
from pathlib import Path
import re
import sys


def seconds(value):
    if type(value) not in (float, int) or not math.isfinite(value) or value < 0:
        raise ValueError("non-numeric Cargo timing")
    return round(value, 3)


def summarize(report):
    match = re.search(r"(?m)^const UNIT_DATA =\s*(\[.*?^\]);", report, re.S)
    if not match:
        raise ValueError("Cargo timing unit data was unavailable")
    rows = json.loads(match[1])
    units = {}
    for row in rows:
        if not re.fullmatch(r"[A-Za-z0-9_-]+", row["name"]):
            raise ValueError("unexpected crate name")
        duration = seconds(row["duration"])
        sections = {
            name: seconds(span["end"] - span["start"])
            for name, span in (row["sections"] or [])
            if name in ("frontend", "codegen", "link")
        }
        target = row["target"]
        kind = ("test" if target.endswith("(test)") else "build-script" if "custom-build" in target
                else "doc-test" if target.endswith("(doc test)") else "other")
        unit_id = row["i"]
        if type(unit_id) is not int or unit_id < 0 or unit_id in units:
            raise ValueError("invalid Cargo timing unit id")
        units[unit_id] = dict(crate=row["name"], kind=kind, start_s=seconds(row["start"]),
                              duration_s=duration, sections_s=sections)
    positive = [i for i, unit in units.items() if unit["duration_s"] > 0]
    if not positive:
        raise ValueError("no positive-duration Cargo compilation units")
    last_ids = sorted(positive, key=lambda i: units[i]["start_s"] + units[i]["duration_s"], reverse=True)[:5]
    # Cargo records release events, not every edge in the dependency graph.
    unblocks = {i: [] for i in last_ids}
    for row in rows:
        for field, kind in (("unblocked_units", "unit"), ("unblocked_rmeta_units", "metadata")):
            targets = row.get(field)
            for target in targets if isinstance(targets, list) else ():
                if type(target) is int and target in unblocks:
                    unblocks[target].append(dict(id=row["i"], edge_kind=kind, **units[row["i"]]))
    return {"unit_count": len(positive), "slowest": sorted((units[i] for i in positive),
                                                             key=lambda x: x["duration_s"], reverse=True)[:15],
            "last_finished": [units[i] for i in last_ids],
            "last_unblock_events": [{"target_id": i, "target": units[i], "sources": unblocks[i]} for i in last_ids]}


if __name__ == "__main__":
    print(json.dumps(summarize(Path(sys.argv[1]).read_text()), indent=2))
