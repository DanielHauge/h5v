"""Offline candidate preparation tests: no commits, tags or remote writes."""

import argparse
import io
import json
from pathlib import Path
import shlex
import shutil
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
BASE_TAG = "v1.2.2"
BASE_SHA = "b" * 40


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
        (self.inputs / "CHANGELOG.md").write_text("candidate notes and full history\n")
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
            output_dir=output, source_sha=SHA, workflow_sha="c" * 40,
            base_tag=BASE_TAG, base_sha=BASE_SHA,
            run_id="123", run_attempt="2",
        )
        prepare.assemble(args)
        return output

    def test_complete_candidate_and_string_identity(self):
        output = self.assemble()
        manifest = prepare.validate_manifest(output)
        self.assertEqual(manifest["schema"], 2)
        self.assertEqual(manifest["files"].keys(), prepare.inventory(VERSION))
        self.assertEqual(manifest["base_tag"], BASE_TAG)
        self.assertEqual(manifest["base_sha"], BASE_SHA)
        self.assertEqual(manifest["files"]["CHANGELOG.md"], prepare.digest(output / "CHANGELOG.md"))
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
                version=VERSION, source_sha=SHA, base_tag=BASE_TAG, base_sha=BASE_SHA,
                input_dir=self.inputs, output_dir=self.root / "output",
            ))

    def test_missing_frozen_changelog_rejected(self):
        self.payload()
        (self.inputs / "CHANGELOG.md").unlink()
        with self.assertRaisesRegex(ValueError, "intermediate inventory"):
            prepare.assemble(argparse.Namespace(
                version=VERSION, source_sha=SHA, base_tag=BASE_TAG, base_sha=BASE_SHA,
                input_dir=self.inputs, output_dir=self.root / "output",
            ))

    def test_manifest_tamper_inventory_and_identity_rejected(self):
        output = self.assemble()
        path = output / "release-manifest.json"
        original = json.loads(path.read_text())
        changes = [
            ("schema", True), ("schema", 1), ("tag", "v9.9.9"), ("version", "01.2.3"),
            ("toolchain", "stable"), ("prepare_run_id", 123),
            ("source_sha", "short"), ("files", {"../escape": "a" * 64}),
            ("base_tag", "v1.2.1-rc.1"), ("base_tag", "v1.2.3"), ("base_tag", "v1.2.4"),
            ("base_sha", SHA), ("base_sha", "short"),
        ]
        for key, value in changes:
            with self.subTest(key=key):
                changed = dict(original, **{key: value})
                path.write_text(json.dumps(changed))
                with self.assertRaises((ValueError, TypeError)):
                    prepare.validate_manifest(output)
        path.write_text(json.dumps(original))
        for name in ("release-notes.md", "CHANGELOG.md"):
            with self.subTest(name=name):
                doc = output / name
                initial = doc.read_bytes()
                doc.write_text("tampered")
                with self.assertRaisesRegex(ValueError, "checksum"):
                    prepare.validate_manifest(output)
                doc.write_bytes(initial)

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
        calls = self.root / "calls"
        binary.write_text(
            '#!/bin/sh\n'
            f'printf "%s\\t%s\\n" "$0" "$*" >> {shlex.quote(str(calls))}\n'
            f'if [ "$1" = --version ]; then echo "h5v {VERSION}"; else echo help; fi\n'
        )
        binary.chmod(0o755)
        notices = self.root / "notices"
        notices.write_text("notices")
        args = argparse.Namespace(
            version=VERSION, target="x86_64-unknown-linux-gnu", binary=binary,
            notices=notices, output_dir=self.root / "assets",
        )
        prepare.binary_archive(args)
        stem = f"h5v-{args.target}-v{VERSION}"
        self.assertTrue(calls.is_file(), "the extracted binary did not run")
        invocations = [line.rsplit("\t", 1) for line in calls.read_text().splitlines()]
        self.assertEqual(
            [(Path(path).parts[-3:], argument) for path, argument in invocations],
            [(("extracted", stem, "h5v"), "--help"), (("extracted", stem, "h5v"), "--version")],
        )
        archive = args.output_dir / f"{stem}.tar.gz"
        prepare.verify_sidecar(archive)
        with tarfile.open(archive) as handle:
            member = handle.getmember(f"{stem}/h5v")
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

        def capture(command, **kwargs):
            operation = command[1]
            if operation == "archive":
                self.assertEqual(command[-1], SHA)
                return tar_bytes(source_files("0.1.0"))
            if operation == "show":
                return "123"
            self.fail(f"unexpected git read: {command}")

        def derive(repo, sha, repository, cliff, output):
            output.mkdir()
            self.assertEqual(sha, SHA)
            return dict(source_sha=sha, version=VERSION, base_tag=BASE_TAG, base_sha=BASE_SHA)

        args = argparse.Namespace(
            repo=repo, source_dir=self.root / "source", output_dir=self.root / "frozen",
            source_sha=SHA, repository="owner/repo", cliff=self.root / "git-cliff",
            github_output=self.root / "outputs",
        )
        with patch.object(prepare.subprocess, "check_output", side_effect=capture), \
             patch.object(prepare, "derive_release", side_effect=derive):
            prepare.export_source(args)
        self.assertFalse((args.source_dir / ".git").exists())
        prepare.source_contents(args.output_dir / "release-source.tar.gz", VERSION)
        self.assertEqual(dict(line.split("=", 1) for line in args.github_output.read_text().splitlines()), {
            "source_sha": SHA, "version": VERSION, "base_tag": BASE_TAG, "base_sha": BASE_SHA,
        })
        self.assertEqual(stat.S_IMODE((args.source_dir / "scripts/check.sh").stat().st_mode), 0o755)


class DerivationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.cliff = self.root / "git-cliff"
        self.output = self.root / "frozen"
        self.base = {"version": BASE_TAG, "commit_id": BASE_SHA, "commits": [{"id": BASE_SHA}]}
        self.release = {"version": None, "commit_id": SHA, "commits": [{"id": SHA}],
                        "previous": dict(self.base)}
        self.history = [self.release, self.base]
        self.next_tag = f"v{VERSION}"
        self.cliff_calls = []
        for target, value in [
            ("check_output", self.capture), ("run", self.run_git),
        ]:
            patcher = patch.object(prepare.subprocess, target, side_effect=value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def capture(self, command, **kwargs):
        if command[0] == "git":
            return {
                ("rev-parse", "HEAD^{commit}"): SHA,
                ("tag", "--merged", SHA): "v1.2.1\nv1.2.02\nv1.2.10-rc.1\nv1.10.0+build\n"
                                          "tool-v2.0.0\nv1.2.2\n",
                ("rev-parse", f"refs/tags/{BASE_TAG}^{{commit}}"): BASE_SHA,
            }[tuple(command[1:])]
        prefix = [
            str(self.cliff), "--config", str(self.root / "cliff.toml"), "--offline", "--no-exec",
            "--use-branch-tags", "--tag-pattern", prepare.STABLE_TAG.pattern,
        ]
        self.assertEqual(command[:len(prefix)], prefix)
        args = command[len(prefix):]
        self.cliff_calls.append(args)
        if args == ["--context", f"{BASE_SHA}..{SHA}"]:
            return json.dumps([self.release])
        if args == ["--context", SHA]:
            return json.dumps(self.history)
        self.assertEqual(args[0], "--from-context")
        context = json.loads(Path(args[1]).read_text())
        if args[2:] == ["--bump", "--context"]:
            self.assertEqual(context, self.history)
            context[0]["version"] = self.next_tag
            return json.dumps(context)
        self.assertEqual(context[0]["version"], self.next_tag)
        return "".join(f"## [{entry['version']}]\n" for entry in context)

    def run_git(self, command, **kwargs):
        self.assertEqual(command, ["git", "show-ref", "--verify", "--quiet",
                                   f"refs/tags/{self.next_tag}"])
        return subprocess.CompletedProcess(command, 1)

    def derive(self, published=BASE_TAG):
        with patch.object(prepare, "published_base", return_value=published):
            return prepare.derive_release(self.root, SHA, "owner/repo", self.cliff, self.output)

    def test_freezes_one_bumped_range_and_full_changelog(self):
        identity = self.derive()
        self.assertEqual(identity, dict(source_sha=SHA, version=VERSION, base_tag=BASE_TAG, base_sha=BASE_SHA))
        self.assertEqual(sum("--bump" in call for call in self.cliff_calls), 1)
        self.assertEqual((self.output / "release-notes.md").read_text(), f"## [{self.next_tag}]\n")
        self.assertEqual((self.output / "CHANGELOG.md").read_text(), f"## [{self.next_tag}]\n## [{BASE_TAG}]\n")

    def test_no_eligible_commits_rejected_before_history_or_bump(self):
        self.release["commits"] = []
        with self.assertRaisesRegex(ValueError, "no eligible Conventional Commits"):
            self.derive()
        self.assertEqual(len(self.cliff_calls), 1)
        self.assertFalse(self.output.exists())

    def test_unpublished_merged_tag_is_rejected_before_cliff(self):
        with self.assertRaisesRegex(ValueError, "finish promotion"):
            self.derive(published="v1.2.1")
        self.assertEqual(self.cliff_calls, [])

    def test_cliff_base_or_history_disagreement_is_rejected(self):
        self.release["previous"]["commit_id"] = "c" * 40
        with self.assertRaisesRegex(ValueError, "baseline does not match"):
            self.derive()
        self.release["previous"]["commit_id"] = BASE_SHA
        self.history[0] = dict(self.release, commits=[{"id": "c" * 40}])
        with self.assertRaisesRegex(ValueError, "full changelog does not match"):
            self.derive()

    def test_candidate_tag_must_advance(self):
        self.next_tag = BASE_TAG
        with self.assertRaisesRegex(ValueError, "version must advance"):
            self.derive()

    def test_published_base_uses_numeric_stable_order_not_api_order(self):
        def release(tag, *, draft=False, prerelease=False):
            return dict(tag_name=tag, draft=draft, prerelease=prerelease)

        pages = [[release("v1.2.3"), release("v9.0.0", draft=True), release("v2.0.0-rc.1")],
                 [release("v1.10.0"), release("v8.0.0", prerelease=True), release("v01.10.0")]]
        with patch.object(prepare.subprocess, "check_output", return_value=json.dumps(pages)) as command:
            self.assertEqual(prepare.published_base("owner/repo"), "v1.10.0")
        command.assert_called_once_with(
            ["gh", "api", "--method", "GET", "--paginate", "--slurp", "repos/owner/repo/releases?per_page=100"],
            text=True,
        )


class CliffFilterTests(unittest.TestCase):
    def test_exact_automated_updates_are_ineligible_in_real_cliff(self):
        repo = Path(__file__).resolve().parents[1]
        if not (repo / ".git").exists():
            self.skipTest("requires the repository checkout")
        cliff = shutil.which("git-cliff")
        if cliff is None or subprocess.check_output([cliff, "--version"], text=True).strip() != "git-cliff 2.14.2":
            self.skipTest("git-cliff 2.14.2 is not installed")

        command = [cliff, "--config", str(repo / "cliff.toml"), "--offline", "--no-exec",
                   "--use-branch-tags", "--tag-pattern", prepare.STABLE_TAG.pattern,
                   "--context", "HEAD..HEAD"]
        current = "chore: update package manifests for v0.16.1"
        legacy = "chore: update package manager manifests for v0.16.1"
        for commit, eligible in (
            (None, 0), (current, 0), (current + "\n", 0), (legacy, 0),
            (current + " (manual)", 1), (current + "\n\nManual body", 1),
        ):
            with self.subTest(commit=commit):
                extra = [] if commit is None else ["--with-commit", commit]
                [entry] = json.loads(subprocess.check_output(
                    [*command, *extra], cwd=repo, text=True,
                ))
                self.assertEqual(len(entry["commits"]), eligible)


if __name__ == "__main__":
    unittest.main()
