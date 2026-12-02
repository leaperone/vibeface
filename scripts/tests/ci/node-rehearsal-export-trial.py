"""Two disposable runner rehearsals and repeated export timing on the same checked image."""
import gzip
import json
from pathlib import Path
import runpy
import shutil
import subprocess
from time import perf_counter

root = Path(".artifacts/node-rehearsal-trial").resolve()
core = root / "core"
source = runpy.run_path("scripts/deploy-run.py")
verify = runpy.run_path("scripts/deploy-activate.py")["archive_images"]
baseline, candidate = root / "baseline", root / "candidate"
report = {"rehearsals": [], "exports": []}


def save():
    (root / "result.json").write_text(json.dumps(report, indent=2) + "\n")


rehearse, build = source["rehearse"], source["build"]
for name, path in (("baseline", baseline), ("candidate", candidate)):
    path.mkdir()
    shutil.copyfile(core / "deployment.json", path / "deployment.json")
    if path == baseline:
        # Exercise the original predecessor export on the same checkout.
        rehearse.__globals__["build"] = lambda service, tag, output, **_: build(service, tag, output)
    else:
        rehearse.__globals__["build"] = build
    began = perf_counter()
    try:
        result = rehearse(path)
    except BaseException:
        report["rehearsals"].append({"arm": name, "pass": False, "seconds": perf_counter() - began})
        save()
        raise
    previous = json.loads((path / "previous/deployment.json").read_text())
    archive = path / "previous/core.image.tar.gz"
    assert archive.is_file() == (path == baseline)
    assert result["rehearsal"] == ["activated", "activated", "already_active"]
    assert result["identity_and_data_preserved"]
    pin = {key: previous[key] for key in ("tag", "version", "source_sha", "manifest_sha256", "images")}
    report["rehearsals"].append({"arm": name, "pass": True, "seconds": perf_counter() - began,
                                 "predecessor": pin, "receipt": result})
    save()
a, b = report["rehearsals"]
assert a["receipt"] == b["receipt"] and a["predecessor"] == b["predecessor"]
current = json.loads((core / "deployment.json").read_text())
candidate_archive = core / "core.image.tar.gz"
assert candidate_archive.is_file()
report["candidate_archive_identities"] = verify(candidate_archive, current["images"]["core"])

old_image = a["predecessor"]["images"]["core"]
expected = verify(baseline / "previous/core.image.tar.gz", old_image)
for i in range(5):
    output = root / f"export-{i}.tar.gz"
    began = perf_counter()
    with gzip.open(output, "wb", compresslevel=6) as out:
        with subprocess.Popen(["docker", "save", old_image], stdout=subprocess.PIPE) as process:
            shutil.copyfileobj(process.stdout, out)
            assert process.wait() == 0
    identities = verify(output, old_image)
    assert identities == expected
    report["exports"].append({"seconds": perf_counter() - began, "compressed_bytes":output.stat().st_size,
                              "image_identities": identities})
    output.unlink()
    save()
print("Node rehearsal export trial: " + json.dumps(report), flush=True)
