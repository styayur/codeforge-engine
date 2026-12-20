"""Reconstruct the exact allowed serde_with delta from the registry tarball."""
import argparse
import hashlib
import io
import json
import subprocess
from pathlib import Path, PurePosixPath
import tarfile
import tomllib
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
VENDOR = ROOT / "vendor/serde_with"
SHA256 = "56cb1ca7c93ae63d6439b5250f6b6b040f7e121f32e5dd2f5d523dd4149b3204"
ARCHIVE = "https://static.crates.io/crates/serde_with/serde_with-3.25.0.crate"


def payload(blob):
    if hashlib.sha256(blob).hexdigest() != SHA256:
        raise SystemExit("serde_with registry checksum mismatch")
    files = {}
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as archive:
        for entry in archive:
            path = PurePosixPath(entry.name).relative_to("serde_with-3.25.0")
            if not entry.isfile() or ".." in path.parts or path.is_absolute() or path in files:
                raise SystemExit("invalid registry archive entry")
            if str(path) == "Cargo.lock":
                continue  # standalone upstream development lock, not used in path builds
            data = archive.extractfile(entry).read()
            if str(path) == "Cargo.toml":
                for feature in ("alloc", "clock", "std"):
                    line = f'    "chrono_0_4?/{feature}",\n'.encode()
                    if data.count(line) != 1:
                        raise SystemExit("unexpected serde_with feature manifest")
                    data = data.replace(line, b"")
            files[path] = data
    return files


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--archive", type=Path)
    parser.add_argument("--materialize", action="store_true")
    args = parser.parse_args()
    if args.archive:
        blob = args.archive.read_bytes()
    else:
        with urllib.request.urlopen(ARCHIVE, timeout=60) as response:
            blob = response.read()
    files = payload(blob)
    if args.materialize:
        VENDOR.mkdir(exist_ok=False)
        for path, data in files.items():
            dest = VENDOR / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
    actual = {}
    for path in VENDOR.rglob("*"):
        if path.is_symlink():
            raise SystemExit(f"unexpected link {path}")
        if path.is_file():
            actual[PurePosixPath(path.relative_to(VENDOR))] = path.read_bytes()
    if files != actual:
        raise SystemExit("serde_with differs from allowed upstream delta")
    if not args.materialize:
        packages = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
        if any(p["name"] == "chrono" for p in packages):
            raise SystemExit("Chrono returned to the workspace lockfile")
        resolved = [(p["version"], p.get("source")) for p in packages if p["name"] == "serde_with"]
        if resolved != [("3.25.0", None)]:
            raise SystemExit("unexpected serde_with source")
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--all-features", "--locked"], cwd=ROOT))
        sources = [Path(p["manifest_path"]).resolve(strict=True) for p in metadata["packages"]
                   if p["name"] == "serde_with"]
        if sources != [(VENDOR / "Cargo.toml").resolve(strict=True)]:
            raise SystemExit("resolved serde_with is not the verified vendor tree")
    print(f"Verified {len(files)} files against {SHA256}, three weak forwards removed")


if __name__ == "__main__":
    main()
