#!/usr/bin/env python3
"""Generate or verify SHA-256 checksums for release assets."""

from __future__ import annotations

import argparse
import hashlib
import re
import subprocess
import sys
from pathlib import Path


def digest(path: Path) -> str:
    hasher = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def parse_checksums(path: Path) -> dict[str, str]:
    expected: dict[str, str] = {}
    for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip():
            continue
        parts = line.split("  ", 1)
        if (len(parts) != 2 or not re.fullmatch(r"[0-9a-f]{64}", parts[0])
                or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", parts[1])
                or parts[1] == "checksums.txt" or parts[1] in expected):
            raise SystemExit(f"invalid checksum line {line_number}: {line!r}")
        expected[parts[1]] = parts[0]
    if not expected:
        raise SystemExit("empty checksum manifest")
    return expected


def validate_prerelease(directory: Path, tag: str, platform: str, *, complete: bool = False) -> None:
    version = tag.removeprefix("v")
    legacy = re.fullmatch(r"v2\.0\.0-rc\.[1-5]", tag) is not None
    prefix, product = ("codeforge", "CodeForge.Engine") if legacy else ("ergondesu", "ergondesu")
    kinds = ("cli",) if tag == "v2.0.0-rc.4" else ("cli", "mcp")
    windows = {
        f"{prefix}-{kind}-{tag}-x86_64-pc-windows-msvc.zip" for kind in kinds
    } | {f"{product}_{version}_x64-setup.exe"}
    if "-" not in tag:
        windows.add(f"{product}_{version}_x64_en-US.msi")
    linux = {
        f"{prefix}-{kind}-{tag}-x86_64-unknown-linux-gnu.tar.gz" for kind in kinds
    } | {f"{product}_{version}_amd64.{suffix}" for suffix in ("AppImage", "deb")}
    expected = {"windows": windows, "linux": linux, "all": windows | linux}[platform]
    if complete:
        if platform != "all" or legacy:
            raise SystemExit("complete inventory requires a new cross-platform release")
        expected.update({"sbom.spdx.json", "checksums.txt", "source.json", f"ergondesu-sdk-{tag}.tar.gz"})
    actual = {path.name for path in directory.iterdir() if path.is_file()}
    if actual != expected:
        raise SystemExit(f"release asset set mismatch; missing={sorted(expected - actual)}, "
                         f"extra={sorted(actual - expected)}")


def generate(directory: Path) -> None:
    files = sorted(directory.iterdir())
    if any(path.is_symlink() or not path.is_file() or path.name == "checksums.txt"
           or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", path.name) for path in files):
        raise SystemExit("unexpected file or existing manifest in release directory")
    if not files:
        raise SystemExit(f"no release assets found in {directory}")
    names = [path.name for path in files]
    if len(names) != len(set(names)):
        raise SystemExit("release asset names are not unique")
    for name in names:
        if any(character.isspace() for character in name):
            raise SystemExit(f"release asset name contains whitespace: {name!r}")
    lines = [f"{digest(path)}  {path.name}" for path in files]
    (directory / "checksums.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    sys.stdout.write(f"wrote {directory / 'checksums.txt'} with {len(lines)} assets\n")


def verify(checksums: Path, directory: Path) -> None:
    expected = parse_checksums(checksums)
    if any(path.is_symlink() or not path.is_file() for path in directory.iterdir()):
        raise SystemExit("unexpected release directory entry")
    actual_names = {
        path.name
        for path in directory.iterdir()
        if path.is_file() and path.name != "checksums.txt"
    }
    expected_names = set(expected)
    if actual_names != expected_names:
        missing = sorted(expected_names - actual_names)
        extra = sorted(actual_names - expected_names)
        raise SystemExit(f"published asset set mismatch; missing={missing}, extra={extra}")
    for name, expected_hash in sorted(expected.items()):
        actual_hash = digest(directory / name)
        if actual_hash != expected_hash:
            sys.stderr.write(
                f"checksum mismatch for {name}: expected {expected_hash}, got {actual_hash}\n"
            )
            raise SystemExit(1)
    sys.stdout.write(f"verified {len(expected)} published assets and checksums\n")


# Freeze the published checksum files for the two pre-attestation upgrade
# fixtures. A filename alone must never select the historical trust policy.
HISTORICAL = {
    "v2.0.0-rc.4": "63de0cfdfbaef97ae1069554308aea2643cb3e55b45eb8845237ad63c90cbcc4",
    "v2.0.0-rc.5": "3520eff099398a6ab2967fc69bb6cd7ff79c534461d0c3522e67d42b4d713b23",
}


def verify_installers(directory: Path, tag: str, platform: str) -> None:
    if not re.fullmatch(r"v[0-9][0-9A-Za-z.-]+", tag):
        raise SystemExit("unexpected release tag")
    product = "CodeForge.Engine" if tag in HISTORICAL else "ergondesu"
    suffixes = {"windows": ["x64-setup.exe"], "linux": ["amd64.AppImage", "amd64.deb"]}
    names = {f"{product}_{tag[1:]}_{suffix}" for suffix in suffixes[platform]}
    files = list(directory.iterdir())
    if (any(p.is_symlink() or not p.is_file() for p in files)
            or {p.name for p in files} != names | {"checksums.txt"}):
        raise SystemExit("unexpected desktop installer set")
    manifest = directory / "checksums.txt"
    checksums = parse_checksums(manifest)
    for name in names:
        if checksums.get(name) != digest(directory / name):
            raise SystemExit(f"invalid installer checksum for {name}")
    if tag in HISTORICAL:
        if digest(manifest) != HISTORICAL[tag]:
            raise SystemExit("historical checksum manifest changed")
        print(f"{tag} matches frozen historical checksums, no attestation claimed")
        return
    repo = "styayur/Ergondesu"
    ref = f"refs/tags/{tag}"
    sha = subprocess.check_output(["gh", "api", f"repos/{repo}/commits/{ref}",
                                   "--jq", ".sha"], text=True).strip()
    if not re.fullmatch("[0-9a-f]{40}", sha):
        raise SystemExit("invalid release commit")
    for name in sorted(names | {"checksums.txt"}):
        subprocess.run(["gh", "attestation", "verify", str(directory / name),
                        "--repo", repo, "--source-ref", ref, "--source-digest", sha,
                        "--signer-workflow", f"{repo}/.github/workflows/release.yml",
                        "--predicate-type", "https://slsa.dev/provenance/v1"], check=True)


def main() -> None:
    parser = argparse.ArgumentParser()
    subparsers = parser.add_subparsers(dest="command", required=True)
    generate_parser = subparsers.add_parser("generate")
    generate_parser.add_argument("directory", type=Path)
    validate_parser = subparsers.add_parser("validate-prerelease", aliases=["validate-payloads"])
    validate_parser.add_argument("directory", type=Path)
    validate_parser.add_argument("tag")
    validate_parser.add_argument("--complete", action="store_true")
    validate_parser.add_argument("--platform", choices=("windows", "linux", "all"), default="all")
    verify_parser = subparsers.add_parser("verify")
    verify_parser.add_argument("checksums", type=Path)
    verify_parser.add_argument("directory", type=Path)
    install = subparsers.add_parser("verify-installers")
    install.add_argument("directory", type=Path)
    install.add_argument("tag")
    install.add_argument("platform", choices=("windows", "linux"))
    args = parser.parse_args()
    if args.command == "verify-installers":
        verify_installers(args.directory, args.tag, args.platform)
    elif args.command == "generate":
        generate(args.directory)
    elif args.command in ("validate-prerelease", "validate-payloads"):
        validate_prerelease(args.directory, args.tag, args.platform, complete=args.complete)
    else:
        verify(args.checksums, args.directory)


if __name__ == "__main__":
    main()
