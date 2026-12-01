#!/usr/bin/env python3
"""Compose a CI package from native inputs built by the same workflow run."""
import sys
import tempfile
from pathlib import Path

import release_archive
import release_assembly
import release_context
import release_format


def assemble(native, output):
    target = "x86_64-unknown-linux-gnu"
    names = release_format.program_names(target)
    for name in ("SOURCE", "SHA256SUMS", *names):
        path = native / name
        release_format.require(path.is_file() and not path.is_symlink(), f"Missing regular native input: {name}")
    source = release_context.run("git", "rev-parse", "HEAD")
    release_format.require((native / "SOURCE").read_text() == f"{source}\n{target}\n",
                           "Native inputs do not match the source and target")
    expected = "".join(f"{release_archive.digest(native / name)}  {name}\n" for name in names)
    release_format.require((native / "SHA256SUMS").read_text() == expected, "Native input checksums do not match")
    web = release_assembly.prepare_node_web()
    name = f"vibeface-{release_context.read_version('cli')}-{target}"
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".vibeface-package.", dir=output) as directory:
        package = Path(directory) / name
        release_assembly.stage_node_binaries(package, target, *(native / name for name in names))
        for program in names:
            (package / program).chmod(0o755)
        release_assembly.archive_local_node(package, target, web, output / f"{name}.tar.gz")


if __name__ == "__main__":
    assemble(*map(Path, sys.argv[1:]))
