"""Exercise release-set checks without issuing a tag or network request."""
import contextlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest import mock

import checksum_release_assets as assets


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


if __name__ == "__main__":
    unittest.main()
