"""Exercise release-set checks without issuing a tag or network request."""
import contextlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock

import checksum_release_assets as assets
import verify_release_download as readback


class Inventory(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.manifest = self.root / "checksums.txt"

    def test_installer_trust_follows_the_tag_and_checks_the_manifest(self):
        old = self.root / "CodeForge.Engine_2.0.0_x64-setup.exe"
        old.write_bytes(b"sample")
        assets.generate(self.root)
        with self.assertRaises(SystemExit):
            assets.verify_installers(self.root, "v2.0.0", "windows")
        self.manifest.unlink()
        candidate = old.rename(self.root / "ergondesu_2.0.0_x64-setup.exe")
        assets.generate(self.root)
        with mock.patch("subprocess.check_output", return_value="a"*40), mock.patch("subprocess.run") as run:
            assets.verify_installers(self.root, "v2.0.0", "windows")
            self.assertEqual({call.args[0][3] for call in run.call_args_list},
                             {str(self.manifest), str(candidate)})
            for call in run.call_args_list:
                self.assertTrue(call.kwargs["check"])
                for value in ("refs/tags/v2.0.0", "a"*40, "styayur/Ergondesu/.github/workflows/release.yml"):
                    self.assertIn(value, call.args[0])
        self.manifest.unlink()
        candidate.rename(self.root / "CodeForge.Engine_2.0.0-rc.5_x64-setup.exe")
        assets.generate(self.root)
        with self.assertRaises(SystemExit):
            assets.verify_installers(self.root, "v2.0.0-rc.5", "windows")

    def test_inventory_and_readback(self):
        for name in ("codeforge.zip", "source.json", "sbom.spdx.json"):
            (self.root / name).write_bytes(name.encode())
        with contextlib.redirect_stdout(io.StringIO()):
            assets.generate(self.root)
            assets.verify(self.manifest, self.root)
        with self.assertRaises(SystemExit):
            assets.generate(self.root)
        (self.root / "unexpected").touch()
        with self.assertRaises(SystemExit):
            assets.verify(self.manifest, self.root)
        (self.root / "unexpected").unlink()
        (self.root / "source.json").write_bytes(b"different")
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            assets.verify(self.manifest, self.root)
        (self.root / "source.json").unlink()
        with self.assertRaises(SystemExit):
            assets.verify(self.manifest, self.root)

    def test_rejects_invalid_manifest(self):
        prefix = "a" * 64 + "  "
        for bad in ("", "00  file", prefix + "../out", prefix + "checksums.txt",
                    prefix + "file\\n" + prefix + "file", prefix + "file\n" + prefix + "file", prefix + "file name"):
            self.manifest.write_text(bad, encoding="utf-8")
            with self.subTest(bad=bad), self.assertRaises(SystemExit):
                assets.parse_checksums(self.manifest)

    def test_rc4_predates_the_separate_mcp_archive(self):
        for name in ("codeforge-cli-v2.0.0-rc.4-x86_64-pc-windows-msvc.zip",
                     "CodeForge.Engine_2.0.0-rc.4_x64-setup.exe"):
            (self.root / name).touch()
        assets.validate_prerelease(self.root, "v2.0.0-rc.4", "windows")

    def test_historical_payloads_keep_their_original_brand(self):
        for name in ("codeforge-cli-v2.0.0-rc.5-x86_64-pc-windows-msvc.zip",
                     "codeforge-mcp-v2.0.0-rc.5-x86_64-pc-windows-msvc.zip",
                     "CodeForge.Engine_2.0.0-rc.5_x64-setup.exe"):
            (self.root / name).touch()
        assets.validate_prerelease(self.root, "v2.0.0-rc.5", "windows")
        with self.assertRaises(SystemExit):
            assets.validate_prerelease(self.root, "v2.0.0", "windows")

    def test_download_must_have_all_subjects_even_if_checksums_agree(self):
        for name in ("ergondesu-cli-v2.0.0-x86_64-pc-windows-msvc.zip",
                     "ergondesu-mcp-v2.0.0-x86_64-pc-windows-msvc.zip",
                     "ergondesu-cli-v2.0.0-x86_64-unknown-linux-gnu.tar.gz",
                     "ergondesu-mcp-v2.0.0-x86_64-unknown-linux-gnu.tar.gz",
                     "ergondesu_2.0.0_x64-setup.exe", "ergondesu_2.0.0_amd64.AppImage",
                     "ergondesu_2.0.0_amd64.deb", "ergondesu-sdk-v2.0.0.tar.gz",
                     "sbom.spdx.json", "checksums.txt", "source.json"):
            (self.root / name).touch()
        with self.assertRaises(SystemExit):
            assets.validate_prerelease(self.root, "v2.0.0", "all", complete=True)
        (self.root / "ergondesu_2.0.0_x64_en-US.msi").touch()
        assets.validate_prerelease(self.root, "v2.0.0", "all", complete=True)

    def test_stable_requires_both_windows_installers(self):
        for name in ("ergondesu-cli-v2.0.0-x86_64-pc-windows-msvc.zip",
                     "ergondesu-mcp-v2.0.0-x86_64-pc-windows-msvc.zip",
                     "ergondesu_2.0.0_x64-setup.exe"):
            (self.root / name).touch()
        with self.assertRaises(SystemExit):
            assets.validate_prerelease(self.root, "v2.0.0", "windows")
        (self.root / "ergondesu_2.0.0_x64_en-US.msi").touch()
        assets.validate_prerelease(self.root, "v2.0.0", "windows")


class ReleaseReadback(unittest.TestCase):
    def setUp(self):
        self.source = readback.coordinates("v2.0.0", "a" * 40, "421", "2")
        self.run = dict(id=421, event="push", run_attempt=2, path=readback.WORKFLOW,
                        head_branch="v2.0.0", head_sha=self.source["commit"],
                        repository=dict(id=1400085574, full_name="styayur/Ergondesu"))
        self.asset = dict(name="checksums.txt", state="uploaded", size=12, digest="sha256:" + "b" * 64)
        self.inventory = {"checksums.txt": dict(size=12, sha256="b" * 64)}
        self.release = dict(id=9, draft=True, prerelease=False, assets=[self.asset],
                            name="Ergondesu v2.0.0 — Genesis", tag_name="v2.0.0")

    def test_source_and_sdk_in_actual_archive_must_match_separate_manifest_pin(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            for kind in ("cli", "mcp"):
                for target in ("pc-windows-msvc.zip", "unknown-linux-gnu.tar.gz"):
                    (directory / f"ergondesu-{kind}-v2.0.0-x86_64-{target}").write_bytes(b"fixture")
            for suffix in ("x64-setup.exe", "x64_en-US.msi", "amd64.AppImage", "amd64.deb"):
                (directory / f"ergondesu_2.0.0_{suffix}").write_bytes(b"fixture")
            (directory / "source.json").write_text(json.dumps(self.source), encoding="utf-8")
            sbom = dict(spdxVersion="SPDX-2.3", packages=[dict(name="serde"), dict(name="react")])
            (directory / "sbom.spdx.json").write_text(json.dumps(sbom), encoding="utf-8")
            manifest = directory / "checksums.txt"
            for version in ("2.0.0", "2.0.0-rc.5"):
                with tarfile.open(directory / "ergondesu-sdk-v2.0.0.tar.gz", "w:gz") as archive:
                    for path, data in (
                        ("Cargo.toml", f'workspace.package.version = "{version}"'.encode()),
                        ("crates/ergondesu-sdk/Cargo.toml",
                         b'package.name = "ergondesu-sdk"\npackage.version.workspace = true'),
                    ):
                        item = tarfile.TarInfo("ergondesu-sdk-v2.0.0/" + path)
                        item.size = len(data)
                        archive.addfile(item, io.BytesIO(data))
                with contextlib.redirect_stdout(io.StringIO()):
                    assets.generate(directory)
                    pinned = assets.digest(manifest)
                    if version == "2.0.0":
                        self.assertEqual(len(readback.verify_local(directory, self.source, pinned)), 12)
                        with self.assertRaisesRegex(SystemExit, "independent checksum"):
                            readback.verify_local(directory, self.source, "f" * 64)
                        with self.assertRaisesRegex(SystemExit, "identity"):
                            readback.verify_local(directory, dict(self.source, attempt="1"), pinned)
                    else:
                        with self.assertRaisesRegex(SystemExit, "SDK version"):
                            readback.verify_local(directory, self.source, pinned)
                manifest.unlink()

    def check_remote(self, stage="draft", *, commit=None, run=None, pages=None, latest=9):
        responses = [{"sha": commit or self.source["commit"]}, run or self.run,
                     pages or [[], [self.release]], {"id": latest}]
        with mock.patch.object(readback, "api", side_effect=responses):
            return readback.check_remote(self.source, self.inventory, stage)

    def test_remote_rejects_wrong_source_or_competing_draft(self):
        self.assertEqual(self.check_remote(), 9)
        with self.assertRaisesRegex(SystemExit, "live tag"):
            self.check_remote(commit="d" * 40)
        for change in (dict(run_attempt=1), dict(path="wrong.yml"), dict(event="workflow_dispatch"),
                       dict(repository=dict(id=0, full_name=readback.REPO))):
            with self.subTest(change=change), self.assertRaisesRegex(SystemExit, "workflow identity"):
                self.check_remote(run=dict(self.run, **change))
        with self.assertRaisesRegex(SystemExit, "ambiguous release"):
            self.check_remote(pages=[[self.release], [self.release]])

    def test_rejects_remote_size_digest_and_incomplete_upload(self):
        for change in (dict(size=13), dict(digest="sha256:" + "c" * 64), dict(state="starter")):
            release = dict(self.release, assets=[dict(self.asset, **change)])
            with self.subTest(change=change), self.assertRaisesRegex(SystemExit, "asset mismatch"):
                self.check_remote(pages=[[release]])

    def test_stable_public_must_be_latest_and_not_a_prerelease(self):
        with self.assertRaisesRegex(SystemExit, "publication state"):
            self.check_remote("public")
        self.release["draft"] = False
        with self.assertRaisesRegex(SystemExit, "Latest"):
            self.check_remote("public", latest=8)
        self.assertEqual(self.check_remote("public"), 9)
        self.release["prerelease"] = True
        with self.assertRaisesRegex(SystemExit, "publication state"):
            self.check_remote("public")

    def test_attestation_required_for_payload_and_checksum_manifest(self):
        names = ["checksums.txt", "source.json", "ergondesu_2.0.0_x64_en-US.msi"]
        with mock.patch("subprocess.run") as verify:
            readback.attest(Path("download"), self.source, dict.fromkeys(names))
            self.assertEqual([Path(call.args[0][3]).name for call in verify.call_args_list], names)
            for call in verify.call_args_list:
                self.assertTrue(call.kwargs["check"])
                for value in ("refs/tags/v2.0.0", "a" * 40, "styayur/Ergondesu/.github/workflows/release.yml",
                              "https://slsa.dev/provenance/v1"):
                    self.assertIn(value, call.args[0])
            verify.side_effect = subprocess.CalledProcessError(1, "gh")
            with self.assertRaises(subprocess.CalledProcessError):
                readback.attest(Path("download"), self.source, self.inventory)


if __name__ == "__main__":
    unittest.main()
