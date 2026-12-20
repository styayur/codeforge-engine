#!/usr/bin/env python3
"""Verify a separately downloaded release against the reviewed build.

Pass the checksum file's SHA-256 from the release-set workflow artifact,
never from the directory being checked. This script does not execute assets.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import subprocess
import tarfile
import tomllib

import checksum_release_assets as assets

REPO = "styayur/Ergondesu"
REPO_ID = "1400085574"
WORKFLOW = ".github/workflows/release.yml"


def require(condition: bool, message: str) -> None:
    if not condition:
        raise SystemExit(message)


def coordinates(tag: str, commit: str, run: str, attempt: str) -> dict[str, str]:
    require(re.fullmatch(r"v[0-9][0-9A-Za-z.-]+", tag), "invalid tag")
    require(re.fullmatch(r"[0-9a-f]{40}", commit), "invalid commit")
    require(all(re.fullmatch(r"[1-9][0-9]*", v) for v in (run, attempt)), "invalid run or attempt")
    return dict(repository=REPO, repository_id=REPO_ID, tag=tag, commit=commit, run=run, attempt=attempt)


def verify_local(directory: Path, source: dict[str, str], checksum_sha256: str) -> dict:
    tag = source["tag"]
    manifest = directory / "checksums.txt"
    require(not directory.is_symlink() and all(not p.is_symlink() and p.is_file() for p in directory.iterdir()),
            "unexpected entry in download directory")
    require(assets.digest(manifest) == checksum_sha256, "independent checksum manifest mismatch")
    assets.validate_prerelease(directory, tag, "all", complete=True)
    assets.verify(manifest, directory)
    require(json.loads((directory / "source.json").read_bytes()) == source, "build identity mismatch")
    sbom = json.loads((directory / "sbom.spdx.json").read_bytes())
    require(sbom["spdxVersion"].startswith("SPDX-") and
            {"serde", "react"} <= {p["name"] for p in sbom["packages"]}, "incomplete SPDX inventory")
    sdk = f"ergondesu-sdk-{tag}"
    with tarfile.open(directory / f"{sdk}.tar.gz", "r:gz") as tar:
        workspace = tomllib.load(tar.extractfile(f"{sdk}/Cargo.toml"))
        package = tomllib.load(tar.extractfile(f"{sdk}/crates/ergondesu-sdk/Cargo.toml"))["package"]
        require(package["name"] == "ergondesu-sdk" and package["version"] == {"workspace": True}
                and workspace["workspace"]["package"]["version"] == tag[1:], "SDK version mismatch")
    return {p.name: {"size": p.stat().st_size, "sha256": assets.digest(p)}
            for p in sorted(directory.iterdir())}


def api(endpoint: str, *flags: str):
    return json.loads(subprocess.check_output(["gh", "api", f"repos/{REPO}/{endpoint}", *flags]))


def check_remote(source: dict[str, str], inventory: dict, stage: str) -> int:
    tag, sha = source["tag"], source["commit"]
    require(api(f"commits/refs/tags/{tag}")["sha"] == sha, "live tag target mismatch")
    run = api(f"actions/runs/{source['run']}/attempts/{source['attempt']}")
    require(str(run["repository"]["id"]) == REPO_ID and run["repository"]["full_name"] == REPO
            and str(run["id"]) == source["run"] and str(run["run_attempt"]) == source["attempt"]
            and run["event"] == "push" and run["path"] == WORKFLOW and run["head_sha"] == sha
            and run["head_branch"] == tag, "release workflow identity mismatch")
    # The by-tag endpoint does not reliably expose drafts. List with push access
    # and require one unique record rather than trusting the first match.
    matches = [r for page in api("releases?per_page=100", "--paginate", "--slurp")
               for r in page if r["tag_name"] == tag]
    require(len(matches) == 1, "missing or ambiguous release")
    release = matches[0]
    require(release["draft"] is (stage == "draft") and release["prerelease"] is ("-" in tag),
            "unexpected publication state")
    if tag == "v2.0.0":
        require(release["name"] == "Ergondesu v2.0.0 — Genesis", "wrong Genesis release name")
    if stage == "public" and "-" not in tag:
        require(api("releases/latest")["id"] == release["id"], "stable release is not Latest")
    require(len(release["assets"]) == len(inventory) and
            {a["name"] for a in release["assets"]} == set(inventory), "unexpected GitHub asset set")
    for asset in release["assets"]:
        record = inventory[asset["name"]]
        require(asset["state"] == "uploaded" and asset["size"] == record["size"] > 0 and
                asset["digest"] == "sha256:" + record["sha256"], f"asset mismatch: {asset['name']}")
    return release["id"]


def attest(directory: Path, source: dict[str, str], inventory: dict) -> None:
    for name in inventory:
        subprocess.run(["gh", "attestation", "verify", str(directory / name), "--repo", REPO,
                        "--source-digest", source["commit"], "--source-ref", f"refs/tags/{source['tag']}",
                        "--signer-workflow", f"{REPO}/{WORKFLOW}",
                        "--predicate-type", "https://slsa.dev/provenance/v1"], check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    for key in ["tag", "commit", "run", "attempt", "checksum-sha256"]:
        parser.add_argument("--" + key, required=True)
    parser.add_argument("--stage", choices=["draft", "public"], required=True)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    source = coordinates(args.tag, args.commit, args.run, args.attempt)
    inventory = verify_local(args.directory, source, args.checksum_sha256)
    release_id = check_remote(source, inventory, args.stage)
    attest(args.directory, source, inventory)
    result = json.dumps({"stage": args.stage, "release_id": release_id, "source": source,
                         "assets": inventory, "attested": list(inventory)}, indent=2)
    print(result)
    if args.report:
        with args.report.open("x", encoding="utf-8") as output:
            output.write(result + "\n")


if __name__ == "__main__":
    main()
