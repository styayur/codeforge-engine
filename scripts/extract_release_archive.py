#!/usr/bin/env python3
"""Extract a release archive so verification can run against shipped bytes.

ADR-0011 decision 4 requires the MCP server to be verified from the *unpacked
archive*, not from `target/release/`: a green run against a build directory says
nothing about what a consumer actually downloads. This helper exists because the
build job (zip on Windows, tar.gz on Linux) and the publish job (the downloaded
Linux archive) both need it, and inline heredocs in workflow YAML rot quickly.

Standard library only, no network.
"""

from __future__ import annotations

import argparse
import sys
import tarfile
import zipfile
from pathlib import Path


def fail(message: str) -> str:
    sys.stderr.write(f"extract error: {message}\n")
    raise SystemExit(1)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--destination", required=True, type=Path)
    args = parser.parse_args()

    archive = args.archive
    if not archive.is_file():
        fail(f"archive does not exist: {archive}")
    destination = args.destination
    if destination.exists():
        fail(f"destination already exists: {destination}")
    destination.mkdir(parents=True)

    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as bundle:
            bundle.extractall(destination)
    elif archive.name.endswith(".tar.gz") or archive.suffix == ".gz":
        with tarfile.open(archive, "r:gz") as bundle:
            bundle.extractall(destination)
    else:
        fail(f"unsupported archive format: {archive.name}")

    extracted = sorted(path for path in destination.rglob("*") if path.is_file())
    if not extracted:
        fail(f"archive produced no files: {archive.name}")
    for path in extracted:
        sys.stdout.write(f"{path.relative_to(destination)}\n")


if __name__ == "__main__":
    main()