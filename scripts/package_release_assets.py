#!/usr/bin/env python3
"""Create normalized CLI and MCP archives plus installer assets for a release.

The CLI and MCP archives use the Ergondesu brand. When `--mcp` is given, a
separate `ergondesu-mcp-<tag>-<target>.*` archive is produced beside it so an MCP
client can be pointed at a real executable without downloading the desktop
installers (ADR-0011 decision 1). Earlier release assets remain unchanged.
"""

from __future__ import annotations

import argparse
import sys
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path


def fail(message: str) -> None:
    raise SystemExit(f"release packaging error: {message}")


def package_genesis_deb(source: Path, destination: Path, expected: str) -> None:
    # dpkg treats the historical "-rc.5" as a Debian revision higher than
    # implicit revision zero. Keep the Project and binary SemVer unchanged.
    version = "2.0.0+genesis.1"
    subprocess.run(["dpkg", "--compare-versions", version, "gt", "2.0.0-rc.5"], check=True)
    subprocess.run(["dpkg", "--compare-versions", version, "lt", "2.0.1"], check=True)
    with tempfile.TemporaryDirectory() as tmp:
        unpacked = Path(tmp) / "package"
        subprocess.run(["dpkg-deb", "--raw-extract", source, unpacked], check=True)
        control = unpacked / "DEBIAN" / "control"
        text = control.read_text(encoding="utf-8")
        updated, count = re.subn(r"^Version:[ \t]*" + re.escape(expected) + r"$",
                                 "Version: " + version, text, flags=re.MULTILINE)
        if count != 1 or control.is_symlink():
            fail("unexpected DEB version control field")
        control.write_text(updated, encoding="utf-8")
        subprocess.run(["dpkg-deb", "--root-owner-group", "--build", unpacked, destination], check=True)
        actual = subprocess.check_output(["dpkg-deb", "-f", destination, "Version"], text=True).strip()
        if actual != version:
            fail("packaged DEB version mismatch")


def normalized(name: str) -> str:
    result = re.sub(r"\s+", ".", name.strip())
    result = re.sub(r"[^A-Za-z0-9._-]", ".", result)
    return result.strip(".")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--platform", required=True, choices=("windows", "linux"))
    parser.add_argument("--tag", required=True)
    parser.add_argument(
        "--cli",
        type=Path,
        default=None,
        help="codeforge CLI binary; required unless --mcp-only (ADR-0011 decision 1)",
    )
    parser.add_argument(
        "--mcp",
        type=Path,
        default=None,
        help="Optional ergondesu-mcp binary; when given, a separate MCP archive "
        "is produced beside the CLI archive (ADR-0011 decision 1)",
    )
    parser.add_argument(
        "--bundle-dir",
        type=Path,
        default=None,
        help="Desktop bundle directory carrying installer assets; required "
        "unless --mcp-only",
    )
    parser.add_argument(
        "--mcp-only",
        action="store_true",
        help="Package only the MCP server (no CLI, no desktop installers, no "
        "release notes). This is the same MCP archive code path the release "
        "pipeline uses, invoked from PR CI so the unpacked-archive acceptance "
        "runs against the exact staging this repository ships.",
    )
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[1]
    tag = args.tag.strip()
    if not tag.startswith("v"):
        fail(f"tag must start with v: {tag!r}")
    cli = args.cli.resolve() if args.cli is not None else None
    mcp = args.mcp.resolve() if args.mcp is not None else None
    bundle = args.bundle_dir.resolve() if args.bundle_dir is not None else None
    output = args.output.resolve()
    if args.mcp_only:
        if mcp is None:
            fail("--mcp-only requires --mcp")
    else:
        if cli is None:
            fail("--cli is required unless --mcp-only")
        if bundle is None or not bundle.is_dir():
            fail(f"bundle directory does not exist: {bundle}")
    if cli is not None and not cli.is_file():
        fail(f"CLI binary does not exist: {cli}")
    if mcp is not None and not mcp.is_file():
        fail(f"MCP binary does not exist: {mcp}")
    if output.name != "artifacts" or not output.is_relative_to(root):
        fail(f"output must be an artifacts directory inside the repository: {output}")
    if output.exists():
        shutil.rmtree(output)
    output.mkdir(parents=True)

    release_notes = root / "docs" / "releases" / f"{tag}.md"
    if not args.mcp_only and not release_notes.is_file():
        fail(f"release notes do not exist: {release_notes}")
    for required in (root / "README.md", root / "LICENSE"):
        if not required.is_file():
            fail(f"required distribution file does not exist: {required}")

    if args.platform == "windows":
        suffix = ".exe"
        expected_installers = {".msi", ".exe"}
        target = "x86_64-pc-windows-msvc"
        extension = ".zip"
    else:
        suffix = ""
        expected_installers = {".appimage", ".deb"}
        target = "x86_64-unknown-linux-gnu"
        extension = ".tar.gz"

    if cli is not None and cli.suffix.lower() != suffix:
        fail(f"CLI binary suffix {cli.suffix!r} does not match platform {args.platform!r}")
    if mcp is not None and mcp.suffix.lower() != suffix:
        fail(f"MCP binary suffix {mcp.suffix!r} does not match platform {args.platform!r}")

    # One archive per binary. The MCP server ships separately (ADR-0011 decision 1).
    archives = []
    if cli is not None:
        archives.append(("cli", cli, f"ergondesu-cli-{tag}-{target}"))
    if mcp is not None:
        archives.append(("mcp", mcp, f"ergondesu-mcp-{tag}-{target}"))

    with tempfile.TemporaryDirectory(prefix="codeforge-release-") as temporary:
        for _, binary, archive_root in archives:
            staging = Path(temporary) / archive_root
            staging.mkdir()
            shutil.copy2(binary, staging / binary.name)
            shutil.copy2(root / "README.md", staging / "README.md")
            shutil.copy2(root / "LICENSE", staging / "LICENSE")
            if not args.mcp_only:
                shutil.copy2(release_notes, staging / "RELEASE_NOTES.md")

            archive = output / f"{archive_root}{extension}"
            if args.platform == "windows":
                with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle_file:
                    for path in sorted(staging.iterdir()):
                        bundle_file.write(path, arcname=f"{archive_root}/{path.name}")
            else:
                # The binary in this archive is the only executable; the documentation
                # staged beside it must not inherit its mode.
                executables = {binary.name}
                os.chmod(staging / binary.name, 0o755)
                with tarfile.open(archive, "w:gz") as bundle_file:
                    for path in sorted(staging.iterdir()):
                        info = bundle_file.gettarinfo(str(path), arcname=f"{archive_root}/{path.name}")
                        info.mode = 0o755 if path.name in executables else 0o644
                        with path.open("rb") as source:
                            bundle_file.addfile(info, source)

    if args.mcp_only:
        installers = []
    else:
        found = [path for path in bundle.rglob("*") if path.is_file()]
        installers = [path for path in found if path.suffix.lower() in expected_installers]
        if not installers:
            fail(f"no {args.platform} installer assets found under {bundle}")
    seen: set[str] = set()
    for installer in installers:
        destination_name = normalized(installer.name)
        # Tauri productName remains the historical installer upgrade key.
        if destination_name.startswith("CodeForge.Engine_"):
            destination_name = "ergondesu_" + destination_name.removeprefix("CodeForge.Engine_")
        if not destination_name or destination_name in seen:
            fail(f"installer names are empty or collide after normalization: {installer.name!r}")
        seen.add(destination_name)
        if tag == "v2.0.0" and installer.suffix == ".deb":
            package_genesis_deb(installer, output / destination_name, "2.0.0")
        else:
            shutil.copy2(installer, output / destination_name)

    for path in sorted(output.iterdir()):
        sys.stdout.write(f"{path.name}\t{path.stat().st_size} bytes\n")


if __name__ == "__main__":
    main()
