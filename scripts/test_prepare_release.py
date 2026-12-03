"""Offline candidate preparation tests: no commits, tags or remote writes."""

import argparse
import io
import json
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import prepare_release as prepare


VERSION = "1.2.3"
SHA = "a" * 40


def tar_bytes(files):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w") as archive:
        for name, content in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(content)
            info.mode = 0o755 if name.endswith(".sh") else 0o644
            archive.addfile(info, io.BytesIO(content))
    return data.getvalue()


def source_files(version):
    return {
        "Cargo.toml": (
            '[workspace]\nmembers = [".", "macros"]\n[package]\nname = "h5v"\n'
            f'version = "{version}"\n[dependencies]\n'
            f'macros = {{ package = "h5v-macros", version = "{version}", path = "./macros" }}\n'
        ).encode(),
        "macros/Cargo.toml": (
            f'[package]\nname = "h5v-macros"\nversion = "{version}"\n'
        ).encode(),
        "Cargo.lock": (
            f'version = 4\n[[package]]\nname = "h5v"\nversion = "{version}"\n'
            'dependencies = ["h5v-macros"]\n'
            f'[[package]]\nname = "h5v-macros"\nversion = "{version}"\n'
        ).encode(),
        "scripts/check.sh": b"#!/bin/sh\nexit 0\n",
    }


class PreparationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.inputs = self.root / "inputs"
        self.inputs.mkdir()

    def payload(self):
        (self.inputs / "release-source.tar.gz").write_bytes(tar_bytes(source_files(VERSION)))
        (self.inputs / "release-notes.md").write_text("candidate notes\n")
        for name in ("h5v", "h5v-macros"):
            document = f'[package]\nname = "{name}"\nversion = "{VERSION}"\n'
            if name == "h5v":
                document += f'[dependencies.macros]\nversion = "{VERSION}"\n'
            (self.inputs / f"{name}-{VERSION}.crate").write_bytes(tar_bytes({
                f"{name}-{VERSION}/Cargo.toml": document.encode(),
            }))
        for target, (extension, binary_name) in prepare.TARGETS.items():
            stem = f"h5v-{target}-v{VERSION}"
            path = self.inputs / f"{stem}.{extension}"
            files = {f"{stem}/{binary_name}": b"binary", f"{stem}/THIRD_PARTY_NOTICES": b"notice"}
            if extension == "zip":
                with zipfile.ZipFile(path, "w") as archive:
                    for name, data in files.items():
                        archive.writestr(name, data)
            else:
                path.write_bytes(tar_bytes(files))
            prepare.sidecar(path)
        for name in prepare.binary_names(VERSION):
            path = self.inputs / name
            if not path.exists():
                path.write_bytes(b"installer fixture")
                prepare.sidecar(path)

    def assemble(self):
        self.payload()
        output = self.root / "candidate"
        args = argparse.Namespace(
            version=VERSION, repository="owner/repo", input_dir=self.inputs,
            output_dir=output, source_sha=SHA, workflow_sha="b" * 40,
            run_id="123", run_attempt="2",
        )
        prepare.assemble(args)
        return output

    def test_complete_candidate_and_string_identity(self):
        output = self.assemble()
        manifest = prepare.validate_manifest(output)
        self.assertEqual(manifest["files"].keys(), prepare.inventory(VERSION))
        self.assertEqual(manifest["prepare_run_id"], "123")
        self.assertEqual(manifest["prepare_run_attempt"], "2")
        self.assertEqual(manifest["toolchain"], "1.99.0")
        self.assertNotIn("release-manifest.json", manifest["files"])
        with tarfile.open(output / "package-manager-assets.tar.gz") as archive:
            self.assertIn("aur/.SRCINFO", archive.getnames())

    def test_missing_intermediate_rejected(self):
        self.payload()
        (self.inputs / prepare.binary_names(VERSION)[0]).unlink()
        with self.assertRaisesRegex(ValueError, "inventory"):
            prepare.assemble(argparse.Namespace(
                version=VERSION, input_dir=self.inputs, output_dir=self.root / "output"
            ))

    def test_manifest_tamper_inventory_and_identity_rejected(self):
        output = self.assemble()
        path = output / "release-manifest.json"
        original = json.loads(path.read_text())
        changes = [
            ("schema", True), ("tag", "v9.9.9"), ("version", "01.2.3"),
            ("toolchain", "stable"), ("prepare_run_id", 123),
            ("source_sha", "short"), ("files", {"../escape": "a" * 64}),
        ]
        for key, value in changes:
            with self.subTest(key=key):
                changed = dict(original, **{key: value})
                path.write_text(json.dumps(changed))
                with self.assertRaises((ValueError, TypeError)):
                    prepare.validate_manifest(output)
        path.write_text(json.dumps(original))
        (output / "release-notes.md").write_text("tampered")
        with self.assertRaisesRegex(ValueError, "checksum"):
            prepare.validate_manifest(output)

    def test_sidecar_checks_actual_bytes_and_filename(self):
        path = self.inputs / "asset"
        path.write_bytes(b"one")
        prepare.sidecar(path)
        prepare.verify_sidecar(path)
        path.write_bytes(b"two")
        with self.assertRaisesRegex(ValueError, "sidecar"):
            prepare.verify_sidecar(path)
        prepare.sidecar(path)
        path.with_name("asset.sha256").write_text(f"{prepare.digest(path)}  other\n")
        with self.assertRaises(ValueError):
            prepare.verify_sidecar(path)

    def test_unsafe_paths_and_links_rejected_before_extraction(self):
        for name in ("../escape", "/absolute", "a/../../escape", "a\\escape", "C:/escape"):
            with self.subTest(name=name):
                archive = self.root / "unsafe.tar"
                archive.write_bytes(tar_bytes({name: b"unsafe"}))
                with self.assertRaises(ValueError):
                    prepare.unpack(archive, self.root / "extracted")
                self.assertFalse((self.root / "extracted").exists())
        for kind in (tarfile.SYMTYPE, tarfile.LNKTYPE, tarfile.FIFOTYPE):
            archive = self.root / "link.tar"
            with tarfile.open(archive, "w") as handle:
                member = tarfile.TarInfo("link")
                member.type = kind
                member.linkname = "/outside"
                handle.addfile(member)
            with self.assertRaises(ValueError):
                prepare.unpack(archive, self.root / "extracted")

    def test_tar_modes_and_repeatable_identity(self):
        source = self.root / "source"
        source.mkdir()
        executable = source / "check.sh"
        executable.write_text("#!/bin/sh\n")
        executable.chmod(0o755)
        first, second = self.root / "one.tar.gz", self.root / "two.tar.gz"
        prepare.write_tar(source, first, mtime=123)
        prepare.write_tar(source, second, mtime=123)
        self.assertEqual(first.read_bytes(), second.read_bytes())
        destination = self.root / "unpacked"
        prepare.unpack(first, destination)
        self.assertEqual(stat.S_IMODE((destination / "check.sh").stat().st_mode), 0o755)

    def test_source_version_and_forbidden_paths_rejected(self):
        archive = self.root / "source.tar"
        archive.write_bytes(tar_bytes(source_files("9.9.9")))
        with self.assertRaisesRegex(ValueError, "version"):
            prepare.source_contents(archive, VERSION)
        for forbidden in (".git/config", "target/debug/app", ".env"):
            archive.write_bytes(tar_bytes(dict(source_files(VERSION), **{forbidden: b"secret"})))
            with self.assertRaisesRegex(ValueError, "forbidden"):
                prepare.source_contents(archive, VERSION)

    def test_inner_crate_version_mismatch_rejected_even_with_valid_digest(self):
        output = self.assemble()
        crate = output / f"h5v-macros-{VERSION}.crate"
        crate.write_bytes(tar_bytes({
            f"h5v-macros-{VERSION}/Cargo.toml":
                b'[package]\nname = "h5v-macros"\nversion = "9.9.9"\n',
        }))
        path = output / "release-manifest.json"
        manifest = json.loads(path.read_text())
        manifest["files"][crate.name] = prepare.digest(crate)
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(ValueError, "crate version"):
            prepare.validate_manifest(output)

    def test_binary_archive_runs_extracted_help_and_version(self):
        if sys.platform == "win32":
            self.skipTest("POSIX fixture; Windows native executable smoke is in the workflow")
        binary = self.root / "fake-h5v"
        binary.write_text(
            '#!/bin/sh\nif [ "$1" = --version ]; then echo "h5v 1.2.3"; else echo help; fi\n'
        )
        binary.chmod(0o755)
        notices = self.root / "notices"
        notices.write_text("notices")
        args = argparse.Namespace(
            version=VERSION, target="x86_64-unknown-linux-gnu", binary=binary,
            notices=notices, output_dir=self.root / "assets",
        )
        prepare.binary_archive(args)
        archive = args.output_dir / f"h5v-{args.target}-v{VERSION}.tar.gz"
        prepare.verify_sidecar(archive)
        with tarfile.open(archive) as handle:
            member = handle.getmember(f"h5v-{args.target}-v{VERSION}/h5v")
            self.assertEqual(member.mode, 0o755)

    def test_glibc_gate(self):
        with patch.object(prepare.subprocess, "check_output", return_value="GLIBC_2.17 GLIBC_2.35"):
            prepare.check_glibc(Path("binary"))
        with patch.object(prepare.subprocess, "check_output", return_value="GLIBC_2.36"):
            with self.assertRaises(ValueError):
                prepare.check_glibc(Path("binary"))

    def test_export_stages_captured_tree_without_tag_or_commit(self):
        repo = self.root / "repo"
        repo.mkdir()
        real_run = subprocess.run
        def capture(command, **kwargs):
            operation = command[1]
            if operation == "rev-parse":
                return SHA
            if operation == "archive":
                return tar_bytes(source_files("0.1.0"))
            if operation == "show":
                return "123"
            if operation == "tag":
                return "v0.9.0\n"
            if operation == "log":
                return "- example (abc)\n"
            self.fail(f"unexpected git read: {command}")
        def run(command, **kwargs):
            if command[0] == "git":
                self.assertEqual(command[1:4], ["show-ref", "--verify", "--quiet"])
                return subprocess.CompletedProcess(command, 1)
            return real_run(command, **kwargs)
        args = argparse.Namespace(
            repo=repo, source_dir=self.root / "source", output_dir=self.root / "frozen",
            source_sha=SHA, version=VERSION,
        )
        with patch.object(prepare.subprocess, "check_output", side_effect=capture), \
             patch.object(prepare.subprocess, "run", side_effect=run):
            prepare.export_source(args)
        self.assertFalse((args.source_dir / ".git").exists())
        prepare.source_contents(args.output_dir / "release-source.tar.gz", VERSION)
        self.assertIn(SHA, (args.output_dir / "release-notes.md").read_text())
        self.assertEqual(stat.S_IMODE((args.source_dir / "scripts/check.sh").stat().st_mode), 0o755)


if __name__ == "__main__":
    unittest.main()
