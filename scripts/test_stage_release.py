#!/usr/bin/env python3
"""Offline release-version tests; no application build or repository mutation."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/stage_release.py"
FILES = ("Cargo.toml", "macros/Cargo.toml", "Cargo.lock")
MANIFEST = '''[workspace]
members = [".", "macros"]
resolver = "2"

[package]
name = "h5v"
version = "0.1.0" # preserve this comment
edition = "2021"

[package.metadata.example]
version = "9.8.7"

[dependencies]
macros = { package = "h5v-macros", version = "0.1.0", path = "./macros" } # keep
'''
MACROS = '''[package]
name = "h5v-macros"
version = "0.1.0"
edition = "2021"

[lib]
proc-macro = true

[dependencies]
'''
LOCK = '''# preserve the lockfile header
version = 4

[[package]]
name = "h5v"
version = "0.1.0"
dependencies = [
 "h5v-macros",
]

[[package]]
name = "h5v-macros"
version = "0.1.0"
'''
UNRELATED_LOCK = '''
[[package]]
name = "unrelated"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "keep-this-checksum"
'''


class StageReleaseTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="h5v-stage-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        (self.root / "macros").mkdir()
        for name, text in zip(FILES, (MANIFEST, MACROS, LOCK + UNRELATED_LOCK)):
            (self.root / name).write_text(text, encoding="utf-8")

    def snapshot(self):
        return {name: (self.root / name).read_bytes() for name in FILES}

    def run_stage(self, version="1.2.3", default_root=False):
        # Bind leading-dash values explicitly so argparse passes them to validation.
        command = [sys.executable, str(SCRIPT), f"--version={version}"]
        if not default_root:
            command += ["--root", str(self.root)]
        return subprocess.run(command, cwd=self.root, capture_output=True, text=True)

    def assert_rejected(self, version="1.2.3"):
        before = self.snapshot()
        result = self.run_stage(version)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("stage_release:", result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(before, self.snapshot(), "validation failure must not write inputs")

    def test_stages_only_intended_fields_and_is_idempotent(self):
        before = self.snapshot()
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("H5V_RELEASE_VERSION=1.2.3", result.stdout)
        after = self.snapshot()
        self.assertEqual(
            after["Cargo.toml"],
            before["Cargo.toml"].replace(b'version = "0.1.0"', b'version = "1.2.3"'),
        )
        self.assertEqual(
            after["macros/Cargo.toml"],
            before["macros/Cargo.toml"].replace(b'version = "0.1.0"', b'version = "1.2.3"'),
        )
        self.assertTrue(after["Cargo.lock"].endswith(UNRELATED_LOCK.encode()))
        locked = tomllib.loads(after["Cargo.lock"].decode())["package"]
        self.assertEqual([(p["name"], p["version"]) for p in locked],
                         [("h5v", "1.2.3"), ("h5v-macros", "1.2.3"), ("unrelated", "0.1.0")])
        self.assertEqual(self.run_stage().returncode, 0)
        self.assertEqual(after, self.snapshot())

    def test_version_qualified_lock_dependency(self):
        path = self.root / "Cargo.lock"
        path.write_text(LOCK.replace('"h5v-macros",', '"h5v-macros 0.1.0",'))
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('"h5v-macros 1.2.3",', path.read_text())

    def test_default_root_and_zero_version(self):
        result = self.run_stage("0.0.0", default_root=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(tomllib.loads((self.root / "Cargo.toml").read_text())["package"]["version"],
                         "0.0.0")

    def test_preserves_crlf(self):
        for name in FILES:
            path = self.root / name
            path.write_bytes(path.read_bytes().replace(b"\n", b"\r\n"))
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        for contents in self.snapshot().values():
            self.assertNotIn(b"\n", contents.replace(b"\r\n", b""))

    def test_invalid_versions(self):
        for version in ("", "v1.2.3", "1.2", "1.2.3.4", "01.2.3", "1.02.3", "1.2.03",
                        "-1.2.3", "1.2.3-rc.1", "1.2.3+build", "1.2.3\n", " 1.2.3", "١.2.3"):
            with self.subTest(version=version):
                self.assert_rejected(version)

    def test_missing_or_unexpected_structures(self):
        original = self.snapshot()
        variants = [
            ("Cargo.toml", MANIFEST.replace('name = "h5v"', 'name = "other"')),
            ("Cargo.toml", MANIFEST.replace('members = [".", "macros"]', 'members = ["."]')),
            ("Cargo.toml", MANIFEST.replace('members = [".", "macros"]', 'members = [1, 2]')),
            ("Cargo.toml", 'package = "unexpected"\n' + MANIFEST.replace('[package]', '[other]')),
            ("Cargo.toml", 'dependencies = "unexpected"\n' + MANIFEST.replace('[dependencies]', '[other]')),
            ("Cargo.toml", MANIFEST.replace('path = "./macros"', 'path = "../macros"')),
            ("Cargo.toml", MANIFEST.replace('version = "0.1.0", path', 'version = "0.2.0", path')),
            ("Cargo.toml", MANIFEST.replace('version = "0.1.0" # preserve this comment',
                                           'version.workspace = true')),
            ("macros/Cargo.toml", MACROS.replace('[package]', '[unexpected]')),
            ("Cargo.lock", LOCK.replace('version = "0.1.0"', 'version = "0.0.1"', 1)),
            ("Cargo.lock", LOCK.replace('name = "h5v-macros"', 'name = "missing"')),
            ("Cargo.lock", LOCK + '\n[[package]]\nname = "h5v-macros"\nversion = "0.1.0"\n'),
            ("Cargo.lock", LOCK.replace('"h5v-macros",', '"h5v-macros 0.2.0",')),
            ("Cargo.lock", LOCK.replace('"h5v-macros",', '"other",')),
            ("Cargo.lock", LOCK.replace('"h5v-macros",', '42,')),
            ("Cargo.lock", 'version = 4\npackage = "unexpected"\n'),
            ("Cargo.lock", LOCK + "invalid TOML"),
        ]
        for name, contents in variants:
            with self.subTest(name=name, contents=contents):
                for original_name, data in original.items():
                    (self.root / original_name).write_bytes(data)
                (self.root / name).write_text(contents)
                self.assert_rejected()

    def test_missing_file(self):
        (self.root / "Cargo.lock").unlink()
        before = (self.root / "Cargo.toml").read_bytes()
        result = self.run_stage()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Cargo.lock", result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(before, (self.root / "Cargo.toml").read_bytes())

    def test_real_repository_inputs(self):
        for name in FILES:
            shutil.copyfile(ROOT / name, self.root / name)
        before = [tomllib.loads((self.root / name).read_text()) for name in FILES]
        result = self.run_stage("2.4.6")
        self.assertEqual(result.returncode, 0, result.stderr)
        after = [tomllib.loads((self.root / name).read_text()) for name in FILES]
        self.assertEqual(after[0]["package"]["version"], "2.4.6")
        self.assertEqual(after[0]["dependencies"]["macros"]["version"], "2.4.6")
        self.assertEqual(after[1]["package"]["version"], "2.4.6")
        for old, new in zip(before[2]["package"], after[2]["package"]):
            if old["name"] in ("h5v", "h5v-macros"):
                self.assertEqual(new["version"], "2.4.6")
                old = dict(old, version="2.4.6")
            self.assertEqual(old, new)

    def test_cargo_accepts_frozen_lockfile_offline(self):
        (self.root / "Cargo.lock").write_text(LOCK)
        (self.root / "src").mkdir()
        (self.root / "src/main.rs").write_text("fn main() {}\n")
        (self.root / "macros/src").mkdir()
        (self.root / "macros/src/lib.rs").write_text("")
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        before = self.snapshot()
        result = subprocess.run(
            ["cargo", "metadata", "--locked", "--offline", "--format-version", "1"],
            cwd=self.root, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(before, self.snapshot())


class BuildVersionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory(prefix="h5v-build-version-")
        cls.addClassCleanup(cls.temporary.cleanup)
        cls.root = Path(cls.temporary.name)
        # Stub only native compilation: compile and run the actual build.rs with rustc,
        # without resolving crates or building HDF5/the application.
        stub = cls.root / "cc.rs"
        stub.write_text('''
pub struct Build;
impl Build {
    pub fn new() -> Self { Self }
    pub fn file(&mut self, _: impl AsRef<std::path::Path>) -> &mut Self { self }
    pub fn include(&mut self, _: impl AsRef<std::path::Path>) -> &mut Self { self }
    pub fn compile(&mut self, _: &str) {}
}
''')
        cls.binary = cls.root / ("build-script.exe" if os.name == "nt" else "build-script")
        library = cls.root / "libcc.rlib"
        for command in (
            ["rustc", "--crate-name", "cc", "--crate-type", "rlib", str(stub), "-o", str(library)],
            ["rustc", "--edition=2021", str(ROOT / "build.rs"), "--extern", f"cc={library}",
             "-o", str(cls.binary)],
        ):
            subprocess.run(command, check=True, capture_output=True, text=True)

    def run_build(self, version=None, manifest_dir=None):
        environment = dict(os.environ)
        environment.pop("H5V_RELEASE_VERSION", None)
        if manifest_dir is None:
            # An explicit missing gitdir also blocks discovery through parent directories.
            environment["GIT_DIR"] = str(self.root / ".git")
            environment.pop("GIT_WORK_TREE", None)
        environment.update(
            CARGO_MANIFEST_DIR=str(manifest_dir or self.root),
            CARGO_PKG_VERSION="0.1.0",
            DEP_HDF5_INCLUDE=".",
            DEP_ZSTD_INCLUDE=".",
        )
        if version is not None:
            environment["H5V_RELEASE_VERSION"] = version
        return subprocess.run([str(self.binary)], env=environment, capture_output=True, text=True)

    def assert_versions(self, result, full, short):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("cargo:rerun-if-env-changed=H5V_RELEASE_VERSION\n", result.stdout)
        self.assertIn(f"cargo:rustc-env=H5V_GIT_VERSION={full}\n", result.stdout)
        self.assertIn(f"cargo:rustc-env=H5V_GIT_VERSION_SHORT={short}\n", result.stdout)

    def test_semver_override(self):
        for version in ("0.0.0", "1.2.3", "12.34.56-rc.1+build.001", "1.2.3-alpha-beta"):
            with self.subTest(version=version):
                self.assert_versions(self.run_build(version), version, version)

    def test_invalid_override(self):
        for version in ("", "v1.2.3", "1.2", "01.2.3", "1.2.3-", "1.2.3+",
                        "1.2.3-01", "1.2.3-rc..1", "1.2.3+x+y", "1.2.3\n", "١.2.3"):
            with self.subTest(version=version):
                result = self.run_build(version)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("H5V_RELEASE_VERSION must be a SemVer", result.stderr)
                self.assertNotIn("cargo:rustc-env=H5V_GIT_VERSION=", result.stdout)

    def test_without_git_falls_back_to_package_version(self):
        self.assert_versions(self.run_build(), "0.1.0", "0.1.0")

    def test_development_git_behavior_and_override_precedence(self):
        # Read the existing checkout only; never manufacture commits or tags.
        descriptions = []
        for arguments in (
            ["describe", "--always", "--dirty=-modified", "--tags", "--abbrev=4"],
            ["describe", "--tags", "--abbrev=0"],
        ):
            result = subprocess.run(["git", *arguments], cwd=ROOT, capture_output=True, text=True)
            descriptions.append(result.stdout.strip() if result.returncode == 0 else "0.1.0")
        self.assert_versions(self.run_build(manifest_dir=ROOT), *descriptions)
        self.assert_versions(self.run_build("3.2.1", ROOT), "3.2.1", "3.2.1")


if __name__ == "__main__":
    unittest.main()
