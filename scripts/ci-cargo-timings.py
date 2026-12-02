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
    units = []
    for row in json.loads(match[1]):
        if not re.fullmatch(r"[A-Za-z0-9_-]+", row["name"]):
            raise ValueError("unexpected crate name")
        duration = seconds(row["duration"])
        if duration == 0:
            continue
        sections = {
            name: seconds(span["end"] - span["start"])
            for name, span in (row["sections"] or [])
            if name in ("frontend", "codegen", "link")
        }
        target = row["target"]
        kind = ("test" if target.endswith("(test)") else "build-script" if "custom-build" in target
                else "doc-test" if target.endswith("(doc test)") else "other")
        units.append(dict(crate=row["name"], kind=kind, start_s=seconds(row["start"]), duration_s=duration, sections_s=sections))
    if not units:
        raise ValueError("no positive-duration Cargo compilation units")
    return {"unit_count": len(units), "slowest": sorted(units, key=lambda x: x["duration_s"], reverse=True)[:15],
            "last_finished": sorted(units, key=lambda x: x["start_s"]+x["duration_s"], reverse=True)[:5]}


if __name__ == "__main__":
    print(json.dumps(summarize(Path(sys.argv[1]).read_text()), indent=2))
