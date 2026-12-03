"""Offline checksum and deterministic AUR metadata tests."""

import hashlib
from pathlib import Path
import tempfile
import unittest

import generate_package_manager_assets as assets


class GeneratorTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.name = assets.asset_name("1.2.3", assets.LINUX_X64_TARGET, "tar.gz")
        self.path = self.root / self.name
        self.path.write_bytes(b"verified archive")
        self.digest = hashlib.sha256(self.path.read_bytes()).hexdigest()
        self.checksum = self.root / (self.name + ".sha256")
        self.checksum.write_text(f"{self.digest}  {self.name}\n")

    def test_checks_actual_asset_bytes(self):
        self.assertEqual(assets.sha256_for(self.root, self.name), self.digest)
        self.path.write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "asset bytes"):
            assets.sha256_for(self.root, self.name)

    def test_rejects_missing_wrong_filename_and_nonhex_sidecars(self):
        for value in ("", "z" * 64, f"{self.digest}  other", f"{'z' * 64}  {self.name}"):
            self.checksum.write_text(value)
            with self.subTest(value=value), self.assertRaises(ValueError):
                assets.sha256_for(self.root, self.name)
        self.checksum.unlink()
        with self.assertRaises(FileNotFoundError):
            assets.sha256_for(self.root, self.name)

    def test_srcinfo_matches_pkgbuild_fields_and_is_deterministic(self):
        output = self.root / "output"
        assets.write_aur_pkgbuild(output, self.root, "owner/repo", "1.2.3")
        pkgbuild = (output / "aur/PKGBUILD").read_text()
        info_path = output / "aur/.SRCINFO"
        info = info_path.read_bytes()
        text = info.decode()
        for field in (
            "pkgver = 1.2.3", "pkgrel = 1", "url = https://github.com/owner/repo",
            "arch = x86_64", "license = Apache-2.0", "depends = glibc",
            "depends = gcc-libs", f"sha256sums = {self.digest}",
        ):
            self.assertIn(field, text)
        source = f"h5v-1.2.3.tar.gz::{assets.release_url('owner/repo', '1.2.3', self.name)}"
        self.assertIn(f"source = {source}", text)
        self.assertIn(self.digest, pkgbuild)
        self.assertIn('pkgver=1.2.3', pkgbuild)
        self.assertIn("depends=('glibc' 'gcc-libs')", pkgbuild)
        self.assertIn("pkgname = h5v-bin", text)
        assets.write_aur_pkgbuild(output, self.root, "owner/repo", "1.2.3")
        self.assertEqual(info_path.read_bytes(), info)


if __name__ == "__main__":
    unittest.main()
