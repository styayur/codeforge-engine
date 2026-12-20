#!/usr/bin/env python3
"""Check the exact staged bytes on a clean runner without release write access."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from checksum_release_assets import digest
from verify_mcp_agent_acceptance import McpClient
from verify_release_download import coordinates, require, verify_local


def verify_mcp(path: Path, version: str) -> dict:
    client = McpClient(subprocess.Popen([path], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        text=True, encoding="utf-8"))
    try:
        meta = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}}
        response = client.request("server/discover", {"_meta": meta})
        identity = response["_meta"]["io.modelcontextprotocol/serverInfo"]
        require(identity["name"] == "ergondesu-mcp" and identity["version"] == version,
                "wrong MCP binary identity")
        names = {tool["name"] for tool in client.request("tools/list", {"_meta": meta})["tools"]}
        require("evidence_export" in names and "change_apply" in names and len(names) == 13,
                "unexpected MCP registry")
    finally:
        client.close()
    subprocess.run([sys.executable, "-X", "utf8", "scripts/verify_mcp_agent_acceptance.py", path],
                   check=True, timeout=300)
    return {"identity": identity, "tools": sorted(names)}


def smoke(directory: Path, tag: str) -> dict:
    windows = sys.platform == "win32"
    target = "x86_64-pc-windows-msvc" if windows else "x86_64-unknown-linux-gnu"
    extension = ".zip" if windows else ".tar.gz"
    result = {}
    with tempfile.TemporaryDirectory() as temporary:
        for kind, name in [("cli", "ergondesu"), ("mcp", "ergondesu-mcp")]:
            stem = f"ergondesu-{kind}-{tag}-{target}"
            archive = directory / (stem + extension)
            dest = Path(temporary) / kind
            subprocess.run([sys.executable, "scripts/extract_release_archive.py",
                            "--archive", archive, "--destination", dest], check=True)
            binary = dest / stem / (name + (".exe" if windows else ""))
            require(binary.is_file() and os.access(binary, os.X_OK), "missing or non-executable binary")
            for doc in ("README.md", "LICENSE", "RELEASE_NOTES.md"):
                expected = Path(f"docs/releases/{tag}.md" if doc == "RELEASE_NOTES.md" else doc)
                require((binary.parent / doc).read_text(encoding="utf-8") == expected.read_text(encoding="utf-8"),
                        f"archived {doc} does not match the release checkout")
            result[kind] = {"archive": archive.name, "sha256": digest(binary)}
            if kind == "cli":
                version = subprocess.check_output([binary, "--version"], text=True, timeout=30).strip()
                require(version == f"ergondesu {tag[1:]}", "unexpected CLI version")
                json.loads(subprocess.check_output([binary, "scan", "fixtures", "--json"], timeout=120))
                result[kind]["version"] = version
            else:
                result[kind].update(verify_mcp(binary, tag[1:]))
    return result


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    env = os.environ
    # A retry of just the UI job still has to verify the original build attempt.
    source = coordinates(env["RELEASE_TAG"], env["GITHUB_SHA"], env["GITHUB_RUN_ID"], env["BUILD_ATTEMPT"])
    checkout = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    require(checkout == source["commit"], "checkout differs from accepted source")
    require(env["GITHUB_EVENT_NAME"] in ("push", "workflow_dispatch"), "unexpected readback event")
    stage = "draft" if env["GITHUB_EVENT_NAME"] == "push" else "rehearsal"
    inventory = verify_local(args.directory, source, env["CHECKSUM_SHA256"])
    # The installer step repeats the full digest checks without executing tools.
    if args.report:
        report = {"source": source, "stage": stage, "assets": inventory, "checkout": checkout,
                  "verification_attempt": env["GITHUB_RUN_ATTEMPT"],
                  "binaries": smoke(args.directory, source["tag"])}
        args.report.parent.mkdir(parents=True, exist_ok=True)
        with args.report.open("x", encoding="utf-8") as file:
            json.dump(report, file, indent=2)


if __name__ == "__main__":
    main()
