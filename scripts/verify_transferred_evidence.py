#!/usr/bin/env python3
"""Rehash unchanged generated evidence ZIPs after transfer to another platform."""

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import sys
import zipfile


def sha256(blob):
    return hashlib.sha256(blob).hexdigest()


def verify_bundle(path):
    with zipfile.ZipFile(path) as archive:
        names = archive.namelist()
        if len(names) != len(set(names)):
            raise ValueError("duplicate ZIP entries")
        inventory = json.loads(archive.read("inventory.json"))
        if set(names) != set(inventory) | {"inventory.json"}:
            raise ValueError("inventory does not cover every evidence file")
        blobs = {}
        for name, expected in inventory.items():
            parts = PurePosixPath(name).parts
            if "\\" in name or len(parts) != 3 or parts[:2] != (".codeforge", "evidence") or parts[2] in (".", ".."):
                raise ValueError("invalid evidence path: %r" % name)
            blob = archive.read(name)
            if expected != {"sha256": sha256(blob), "bytes": len(blob)}:
                raise ValueError("transferred bytes differ: %s" % name)
            blobs[name] = blob
        manifests = [name for name in blobs if PurePosixPath(name).name.startswith("manifest-") and name.endswith(".json")]
        if not manifests:
            raise ValueError("no generated manifest")
        hashes = []
        referenced = set(manifests)
        for name in manifests:
            manifest = json.loads(blobs[name])
            if manifest["schema_version"] != 2 or manifest["signature"] != "absent":
                raise ValueError("unexpected manifest schema or signature state")
            artifacts = manifest["artifacts"]
            if not artifacts:
                raise ValueError("manifest contains no artifacts")
            for artifact in artifacts:
                relative = artifact["relative_path"]
                if relative != ".codeforge/evidence/" + artifact["name"] or relative not in blobs:
                    raise ValueError("artifact location does not match the transferred index")
                blob = blobs[relative]
                digest = sha256(blob)
                if artifact["sha256"] != digest or artifact["bytes"] != len(blob):
                    raise ValueError("artifact hash or size differs: %s" % relative)
                prefix = artifact["name"].rsplit(".", 1)[0].rsplit("-", 1)[-1]
                if len(prefix) != 12 or not digest.startswith(prefix):
                    raise ValueError("artifact name does not carry its content hash")
                referenced.add(relative)
            digest = sha256(json.dumps(artifacts, separators=(",", ":"), ensure_ascii=False).encode("utf-8"))
            if manifest["bundle_hash"] != digest:
                raise ValueError("bundle hash differs after transfer")
            hashes.append(digest)
        if referenced != set(blobs):
            raise ValueError("unreferenced evidence file")
    return {"archive": str(path), "archive_sha256": sha256(path.read_bytes()), "bundle_hashes": hashes, "files": len(blobs), "platform": sys.platform}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archives", nargs="+", type=Path)
    args = parser.parse_args()
    for path in args.archives:
        print(json.dumps(verify_bundle(path), sort_keys=True), flush=True)


if __name__ == "__main__":
    main()
