#!/usr/bin/env python3
"""Offline publication tests. Every GitHub/registry/write boundary is mocked."""

import base64
import copy
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import MagicMock, patch
import urllib.error
import zipfile

import publish_release as p


REPO = "Owner/h5v"
SOURCE = "a" * 40
DISPATCH = "b" * 40
VERSION = "1.2.3"


def manifest():
    return {
        "schema": 1, "repository": REPO, "version": VERSION, "tag": f"v{VERSION}",
        "source_sha": SOURCE, "workflow_sha": SOURCE, "prepare_run_id": "123",
        "prepare_run_attempt": "2", "toolchain": "1.99.0", "files": {},
    }


def candidate(root):
    root.mkdir()
    data = manifest()
    for name in p.inventory(VERSION):
        if not name.endswith(".sha256"):
            (root / name).write_bytes(name.encode())
    for name in p.inventory(VERSION):
        if name.endswith(".sha256"):
            asset = name.removesuffix(".sha256")
            (root / name).write_text(f"{p.sha256((root / asset).read_bytes())}  {asset}\n")
    data["files"] = {path.name: p.sha256(path.read_bytes()) for path in root.iterdir()}
    (root / p.MANIFEST).write_text(json.dumps(data))
    return data


def tar(path, files):
    with tarfile.open(path, "w:gz") as archive:
        for name, content in files.items():
            member = tarfile.TarInfo(name)
            member.size = len(content)
            archive.addfile(member, io.BytesIO(content))


class Fixture(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="h5v-publisher-test-")
        self.addCleanup(self.temporary.cleanup)
        self.work = Path(self.temporary.name)
        self.root = self.work / "inputs"
        self.data = candidate(self.root)
        self.run = {
            "id": 123, "run_attempt": 2, "repository": {"full_name": REPO},
            "head_repository": {"full_name": REPO}, "head_sha": SOURCE,
            "head_branch": "main", "event": "workflow_dispatch", "status": "completed",
            "conclusion": "success", "workflow_id": 42, "path": ".github/workflows/release.yml",
        }
        self.calls = []

    def trusted_api(self, repo, suffix, **kwargs):
        self.assertEqual(repo, REPO)
        self.calls.append((suffix, kwargs))
        if suffix.startswith("actions/runs/123"):
            return copy.deepcopy(self.run)
        if suffix == "actions/workflows/42":
            return {"path": ".github/workflows/release.yml"}
        if suffix == f"compare/{SOURCE}...{DISPATCH}":
            return {"status": "ahead"}
        raise AssertionError(f"unexpected API: {suffix}")

    def zip(self):
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as archive:
            for path in self.root.iterdir():
                archive.writestr(path.name, path.read_bytes())
        return stream.getvalue()


class IdentityTests(Fixture):
    def test_trusted_identity(self):
        with patch.object(p, "api", side_effect=self.trusted_api):
            p.trusted_preparation(REPO, self.data, DISPATCH)
        self.assertTrue(all(not kwargs for _, kwargs in self.calls))

    def test_wrong_run_ref_event_workflow_attempt_source_or_repo(self):
        for field, value in (
            ("id", 999), ("run_attempt", 3), ("head_branch", "feature"),
            ("event", "push"), ("status", "in_progress"), ("conclusion", "failure"),
            ("repository", {"full_name": "Other/repo"}),
            ("head_repository", {"full_name": "Fork/h5v"}),
            ("path", ".github/workflows/evil.yml"), ("head_sha", "c" * 40),
        ):
            with self.subTest(field=field):
                original = self.run[field]
                self.run[field] = value
                with patch.object(p, "api", side_effect=self.trusted_api), self.assertRaises(ValueError):
                    p.trusted_preparation(REPO, self.data, DISPATCH)
                self.run[field] = original

    def test_non_ancestor_rejected(self):
        def api(repo, suffix, **kwargs):
            return {"status": "diverged"} if suffix.startswith("compare/") else self.trusted_api(repo, suffix)
        with patch.object(p, "api", side_effect=api), self.assertRaises(ValueError):
            p.trusted_preparation(REPO, self.data, DISPATCH)

    def test_manifest_rejects_unsafe_missing_wrong_provenance(self):
        for mutate in (
            lambda d: d["files"].pop("release-source.tar.gz"),
            lambda d: d["files"].update({"../escape": "a" * 64}),
            lambda d: d.update(repository="Other/repo"),
            lambda d: d.update(tag="v9.9.9"),
            lambda d: d.update(version="1.2.3-rc1"),
            lambda d: d.update(prepare_run_attempt=2),
            lambda d: d.update(toolchain="stable"),
            lambda d: d.update(source_sha="main"),
        ):
            data = copy.deepcopy(self.data)
            mutate(data)
            with self.assertRaises(ValueError):
                p.validate_manifest(data, REPO)

    def test_missing_tampered_and_extra_file_rejected(self):
        target = self.root / "release-notes.md"
        original = target.read_bytes()
        target.write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "checksum"):
            p.validate_files(self.root, REPO)
        target.unlink()
        with self.assertRaisesRegex(ValueError, "inventory"):
            p.validate_files(self.root, REPO)
        target.write_bytes(original)
        (self.root / "extra").write_text("no")
        with self.assertRaisesRegex(ValueError, "inventory"):
            p.validate_files(self.root, REPO)

    def test_duplicate_json_keys_rejected(self):
        with self.assertRaisesRegex(ValueError, "duplicate"):
            p.decode('{"schema":1,"schema":1}')

    def test_load_selection_rejected_before_api(self):
        with patch.object(p, "api") as api:
            for args in (("", ""), ("123", "v1.2.3")):
                with self.assertRaises(ValueError):
                    p.load(REPO, "all", *args, self.work / "out", DISPATCH)
            with self.assertRaises(ValueError):
                p.load(REPO, "crates", "123", "", self.work / "out", DISPATCH)
            api.assert_not_called()

    def test_initial_load_exact_immutable_artifact_and_digest(self):
        payload = self.zip()
        artifact = {"id": 77, "name": "release-candidate-123-2", "expired": False,
                    "digest": f"sha256:{p.sha256(payload)}", "workflow_run": {
                        "id": 123, "head_sha": SOURCE, "head_branch": "main"}}
        with patch.object(p, "api", side_effect=self.trusted_api), \
                patch.object(p, "pages", return_value=[artifact]), \
                patch.object(p, "binary", return_value=payload) as download:
            result = p.load(REPO, "all", "123", "", self.work / "out", DISPATCH)
            self.assertEqual(result, self.data)
            download.assert_called_once_with(REPO, "actions/artifacts/77/zip")
        self.assertTrue(all(not kwargs for _, kwargs in self.calls))

    def test_expired_ambiguous_wrong_attempt_digest_artifact_rejected(self):
        artifact = {"id": 77, "name": "release-candidate-123-2", "expired": False,
                    "digest": f"sha256:{p.sha256(self.zip())}", "workflow_run": {
                        "id": 123, "head_sha": SOURCE, "head_branch": "main"}}
        for records in (
            [], [dict(artifact, expired=True)], [artifact, artifact],
            [dict(artifact, name="release-candidate-123-1")],
            [dict(artifact, workflow_run={"id": 999})],
            [dict(artifact, digest="sha256:" + "0" * 64)],
        ):
            with patch.object(p, "api", side_effect=self.trusted_api), \
                    patch.object(p, "pages", return_value=records), \
                    patch.object(p, "binary", return_value=self.zip()), self.assertRaises(ValueError):
                p.load(REPO, "all", "123", "", self.work / "out", DISPATCH)

    def test_wrong_dispatch_ref_rejected(self):
        with patch.dict(os.environ, {"GITHUB_REF": "refs/tags/v1.2.3",
                                     "GITHUB_EVENT_NAME": "workflow_dispatch"}), \
                patch("sys.argv", ["publisher", "load", "--inputs", str(self.work / "out")]), \
                patch("sys.stderr", new_callable=io.StringIO), \
                patch.object(p, "api") as api, self.assertRaises(SystemExit):
            p.main()
        api.assert_not_called()


class ArchiveTests(Fixture):
    def test_tar_traversal_symlink_hardlink_and_git_rejected(self):
        for name, kind in (("../escape", tarfile.REGTYPE), ("/escape", tarfile.REGTYPE),
                           ("safe", tarfile.SYMTYPE), ("safe", tarfile.LNKTYPE),
                           (".git/config", tarfile.REGTYPE)):
            with self.subTest(name=name, kind=kind):
                path = self.work / "unsafe.tar.gz"
                with tarfile.open(path, "w:gz") as archive:
                    member = tarfile.TarInfo(name)
                    member.type = kind
                    member.linkname = "../escape"
                    archive.addfile(member)
                with tempfile.TemporaryDirectory(dir=self.work) as directory, self.assertRaises(ValueError):
                    p.safe_extract(path, Path(directory) / "out")

    def test_zip_traversal_directory_duplicate_and_symlink_rejected(self):
        for name, mode in (("../escape", 0o100644), ("dir/file", 0o100644),
                           ("link", 0o120777), ("dir/", 0o40755)):
            stream = io.BytesIO()
            with zipfile.ZipFile(stream, "w") as archive:
                entry = zipfile.ZipInfo(name)
                entry.external_attr = mode << 16
                archive.writestr(entry, "data")
            with tempfile.TemporaryDirectory(dir=self.work) as directory, self.assertRaises(ValueError):
                p.extract_candidate_zip(stream.getvalue(), Path(directory) / "out")


class PromotionTests(Fixture):
    def assets(self):
        return {path.name: {"id": index, "name": path.name}
                for index, path in enumerate(self.root.iterdir(), 1)}

    def test_idempotent_published_release_no_writes(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        with patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "release", return_value={"id": 88, "draft": False, "prerelease": False, "immutable": True}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                patch.object(p, "api", return_value={"enabled": True}) as api, patch.object(p, "command") as command:
            p.promote(REPO, self.root, self.data)
        api.assert_called_once_with(REPO, "immutable-releases", auth_env="RELEASE_SETTINGS_READ_TOKEN")
        command.assert_not_called()

    def test_asset_conflict_stops_before_upload_or_publish(self):
        with patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "release", return_value={"id": 88, "draft": True, "prerelease": False}), \
                patch.object(p, "release_assets", return_value={"release-notes.md": {"id": 1}}), \
                patch.object(p, "binary", return_value=b"changed"), \
                patch.object(p, "api", return_value={"enabled": True}) as api, patch.object(p, "command") as command, \
                self.assertRaisesRegex(ValueError, "conflict"):
            p.promote(REPO, self.root, self.data)
        api.assert_called_once_with(REPO, "immutable-releases", auth_env="RELEASE_SETTINGS_READ_TOKEN")
        command.assert_not_called()

    def test_draft_retry_uploads_only_missing_then_publishes(self):
        assets = self.assets()
        absent = assets.pop("release-notes.md")
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}

        def upload(args, **kwargs):
            self.assertEqual(args[:4], ["gh", "release", "upload", self.data["tag"]])
            self.assertNotIn("--clobber", args)
            self.assertEqual(Path(args[4]).name, "release-notes.md")
            assets["release-notes.md"] = absent
            contents[absent["id"]] = (self.root / "release-notes.md").read_bytes()

        with patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "release", side_effect=[
                    {"id": 88, "draft": True, "prerelease": False},
                    {"id": 88, "draft": False, "prerelease": False, "immutable": True},
                ]), \
                patch.object(p, "release_assets", side_effect=lambda *args: dict(assets)), \
                patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                patch.object(p, "api", return_value={"enabled": True}) as api, patch.object(p, "command", side_effect=upload) as command:
            p.promote(REPO, self.root, self.data)
        self.assertEqual(command.call_count, 1)
        self.assertEqual(api.call_count, 3)
        self.assertEqual(api.call_args_list[0].args, (REPO, "immutable-releases"))
        self.assertEqual(api.call_args_list[1].args, (REPO, "immutable-releases"))
        self.assertEqual(api.call_args_list[2].args, (REPO, "releases/88"))
        self.assertEqual(api.call_args_list[2].kwargs,
                         {"method": "PATCH", "payload": {"draft": False, "make_latest": "true"}})

    def test_wrong_existing_tag_rejected_before_writes(self):
        with patch.object(p, "tag_sha", return_value="c" * 40), \
                patch.object(p, "api", return_value={"enabled": True}) as api, \
                self.assertRaisesRegex(ValueError, "different source"):
            p.promote(REPO, self.root, self.data)
        api.assert_called_once_with(REPO, "immutable-releases", auth_env="RELEASE_SETTINGS_READ_TOKEN")

    def test_release_tag_recovery_is_read_only_and_does_not_need_artifact(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        with patch.object(p, "release", return_value={"id": 88, "draft": False, "prerelease": False, "immutable": True}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "api", side_effect=self.trusted_api):
            result = p.load(REPO, "crates", "", "v1.2.3", self.work / "recovered", DISPATCH)
            self.assertEqual(result, self.data)
        self.assertTrue(all(not kwargs for _, kwargs in self.calls))

    def test_latest_and_metadata_downgrade_guards(self):
        newer = {"draft": False, "prerelease": False, "tag_name": "v1.3.0"}
        with patch.object(p, "pages", return_value=[newer]), self.assertRaisesRegex(ValueError, "downgrade"):
            p.latest_guard(REPO, self.data)
        p.replacement_allowed("1.2.3", "1.2.3", True)
        for old, equal in (("2.0.0", False), ("1.2.3", False)):
            with self.assertRaises(ValueError):
                p.replacement_allowed(old, "1.2.3", equal)
        with self.assertRaises(ValueError):
            p.pkgbuild_version("pkgver=$(malicious-command)")

    def test_annotated_tag_is_peeled_and_missing_tag_is_not_assumed_on_error(self):
        def api(repo, suffix, **kwargs):
            if suffix.startswith("git/ref/"):
                return {"object": {"type": "tag", "sha": "c" * 40}}
            return {"object": {"type": "commit", "sha": SOURCE}}
        with patch.object(p, "api", side_effect=api):
            self.assertEqual(p.tag_sha(REPO, "v1.2.3"), SOURCE)

    def test_durable_manifest_compared_with_live_original_artifact(self):
        assets = self.assets()
        original = self.zip()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        artifact = {"id": 77, "name": "release-candidate-123-2", "expired": False,
                    "digest": f"sha256:{p.sha256(original)}", "workflow_run": {
                        "id": 123, "head_sha": SOURCE, "head_branch": "main"}}
        changed = copy.deepcopy(self.data)
        changed["files"]["release-notes.md"] = p.sha256(b"modified")
        contents[assets[p.MANIFEST]["id"]] = json.dumps(changed).encode()

        def download(repo, suffix):
            return original if suffix.startswith("actions/") else contents[int(suffix.rsplit("/", 1)[1])]

        with patch.object(p, "release", return_value={"id": 88, "draft": False, "prerelease": False, "immutable": True}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "binary", side_effect=download), \
                patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[artifact]), \
                patch.object(p, "api", side_effect=self.trusted_api), \
                self.assertRaisesRegex(ValueError, "differs from original"):
            p.load(REPO, "aur", "", "v1.2.3", self.work / "recovered", DISPATCH)

    def test_expired_artifact_does_not_block_durable_recovery(self):
        artifact = {"id": 77, "name": "release-candidate-123-2", "expired": True,
                    "workflow_run": {"id": 123, "head_sha": SOURCE, "head_branch": "main"}}
        with patch.object(p, "pages", return_value=[artifact]):
            self.assertIsNone(p.candidate_artifact(REPO, "123", "2", SOURCE, durable=True))
            with self.assertRaisesRegex(ValueError, "expired"):
                p.candidate_artifact(REPO, "123", "2", SOURCE)

    def test_settings_token_only_authenticates_exact_read_endpoint(self):
        result = subprocess.CompletedProcess(
            [], 0, b'HTTP/2.0 200 OK\n\n{"enabled":true,"enforced_by_owner":false}', b"")
        with patch.dict(os.environ, {"GH_TOKEN": "ordinary-write-token",
                                     "RELEASE_SETTINGS_READ_TOKEN": "settings-read-token"}), \
                patch.object(p.subprocess, "run", return_value=result) as run:
            p.require_immutable_settings(REPO)
            p.api(REPO, "git/refs", method="POST", payload={"ref": "test", "sha": SOURCE})
            with self.assertRaises(ValueError):
                p.api(REPO, "git/refs", method="POST", auth_env="RELEASE_SETTINGS_READ_TOKEN")
        self.assertEqual(run.call_count, 2)
        settings, ordinary = run.call_args_list
        self.assertEqual(settings.kwargs["env"]["GH_TOKEN"], "settings-read-token")
        self.assertEqual(ordinary.kwargs["env"]["GH_TOKEN"], "ordinary-write-token")
        self.assertEqual(settings.args[0][settings.args[0].index("--method") + 1], "GET")
        self.assertEqual(settings.args[0][-1], f"repos/{REPO}/immutable-releases")
        for call in run.call_args_list:
            self.assertNotIn("RELEASE_SETTINGS_READ_TOKEN", call.kwargs["env"])
            self.assertNotIn("settings-read-token", str(call.args))

    def test_settings_missing_token_and_http_errors_fail_before_any_write(self):
        with patch.dict(os.environ, {"RELEASE_SETTINGS_READ_TOKEN": ""}), \
                patch.object(p.subprocess, "run") as run, \
                patch.object(p, "tag_sha") as tag, patch.object(p, "command") as command, \
                self.assertRaisesRegex(ValueError, "TOKEN is required"):
            p.promote(REPO, self.root, self.data)
        run.assert_not_called()
        tag.assert_not_called()
        command.assert_not_called()
        for status in (201, 204, 403, 404, 500):
            result = subprocess.CompletedProcess(
                [], 0 if status < 300 else 1,
                f'HTTP/2.0 {status} Response\n\n{{"enabled":true}}'.encode(),
                b"settings-read-token must not enter error logs")
            with self.subTest(status=status), \
                    patch.dict(os.environ, {"RELEASE_SETTINGS_READ_TOKEN": "settings-read-token"}), \
                    patch.object(p.subprocess, "run", return_value=result) as run, \
                    patch.object(p, "tag_sha") as tag, patch.object(p, "command") as command, \
                    self.assertRaisesRegex(ValueError, "requires HTTP 200") as raised:
                p.promote(REPO, self.root, self.data)
            self.assertNotIn("settings-read-token", str(raised.exception))
            self.assertEqual(run.call_count, 1)
            tag.assert_not_called()
            command.assert_not_called()

    def test_settings_enabled_requires_actual_boolean_true(self):
        for settings in ({}, {"enabled": None}, {"enabled": False}, {"enabled": 1},
                         {"enabled": "true"}, {"enabled": []}):
            with self.subTest(settings=settings), patch.object(p, "api", return_value=settings) as api, \
                    patch.object(p, "tag_sha") as tag, patch.object(p, "command") as command, \
                    self.assertRaisesRegex(ValueError, "must be enabled"):
                p.promote(REPO, self.root, self.data)
            api.assert_called_once_with(REPO, "immutable-releases", auth_env="RELEASE_SETTINGS_READ_TOKEN")
            tag.assert_not_called()
            command.assert_not_called()

    def test_settings_rechecked_immediately_before_draft_publication(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        with patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "release", return_value={"id": 88, "draft": True, "prerelease": False}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                patch.object(p, "api", side_effect=[{"enabled": True}, {"enabled": False}]) as api, \
                patch.object(p, "command") as command, self.assertRaisesRegex(ValueError, "must be enabled"):
            p.promote(REPO, self.root, self.data)
        self.assertEqual(api.call_count, 2)
        self.assertTrue(all(call.args == (REPO, "immutable-releases") for call in api.call_args_list))
        command.assert_not_called()

    def test_postpublication_fresh_get_must_report_immutable_true(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        for field in ({}, {"immutable": None}, {"immutable": False},
                      {"immutable": 1}, {"immutable": "true"}):
            published = {"id": 88, "draft": False, "prerelease": False, **field}
            with self.subTest(field=field), patch.object(p, "tag_sha", return_value=SOURCE), \
                    patch.object(p, "pages", return_value=[]), \
                    patch.object(p, "release", side_effect=[
                        {"id": 88, "draft": True, "prerelease": False}, published,
                    ]) as get_release, patch.object(p, "release_assets", return_value=assets), \
                    patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                    patch.object(p, "api", return_value={"enabled": True}) as api, \
                    patch.object(p, "command") as command, \
                    self.assertRaisesRegex(ValueError, "immutable: true"):
                p.promote(REPO, self.root, self.data)
            self.assertEqual(get_release.call_count, 2)
            self.assertEqual(api.call_args_list[-1].args, (REPO, "releases/88"))
            self.assertEqual(api.call_args_list[-1].kwargs["method"], "PATCH")
            command.assert_not_called()

    def test_published_immutable_release_missing_asset_never_attempts_upload(self):
        assets = self.assets()
        del assets["release-notes.md"]
        with patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "release", return_value={
                    "id": 88, "draft": False, "prerelease": False, "immutable": True}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "api", return_value={"enabled": True}) as api, \
                patch.object(p, "command") as command, patch.object(p, "binary") as binary, \
                self.assertRaisesRegex(ValueError, "cannot upload locked assets"):
            p.promote(REPO, self.root, self.data)
        api.assert_called_once_with(REPO, "immutable-releases", auth_env="RELEASE_SETTINGS_READ_TOKEN")
        command.assert_not_called()
        binary.assert_not_called()

    def test_consistently_tampered_manifest_and_assets_rejected_without_native_immutability(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        changed = copy.deepcopy(self.data)
        forged = b"consistently replaced release notes"
        changed["files"]["release-notes.md"] = p.sha256(forged)
        contents[assets[p.MANIFEST]["id"]] = json.dumps(changed).encode()
        contents[assets["release-notes.md"]["id"]] = forged
        expired = {"id": 77, "name": "release-candidate-123-2", "expired": True,
                   "workflow_run": {"id": 123, "head_sha": SOURCE, "head_branch": "main"}}
        for records in ([], [expired]):
            for field in ({}, {"immutable": None}, {"immutable": False},
                          {"immutable": 1}, {"immutable": "true"}):
                selected = {"id": 88, "draft": False, "prerelease": False, **field}
                with self.subTest(expired=bool(records), field=field), \
                        patch.object(p, "release", return_value=selected), \
                        patch.object(p, "release_assets", return_value=assets), \
                        patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]) as download, \
                        patch.object(p, "pages", return_value=records), \
                        patch.object(p, "api", side_effect=self.trusted_api), \
                        self.assertRaisesRegex(ValueError, "immutable: true"):
                    p.load(REPO, "crates", "", "v1.2.3", self.work / "forged-output", DISPATCH)
                download.assert_not_called()

    def test_native_immutable_recovery_after_expiry_needs_no_settings_token(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        expired = {"id": 77, "name": "release-candidate-123-2", "expired": True,
                   "workflow_run": {"id": 123, "head_sha": SOURCE, "head_branch": "main"}}
        for index, records in enumerate(([], [expired])):
            with patch.dict(os.environ, {"RELEASE_SETTINGS_READ_TOKEN": ""}), \
                    patch.object(p, "release", return_value={
                        "id": 88, "draft": False, "prerelease": False, "immutable": True}), \
                    patch.object(p, "release_assets", return_value=assets), \
                    patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                    patch.object(p, "tag_sha", return_value=SOURCE), \
                    patch.object(p, "pages", return_value=records), \
                    patch.object(p, "api", side_effect=self.trusted_api):
                result = p.load(REPO, "crates", "", "v1.2.3", self.work / f"immutable-{index}", DISPATCH)
            self.assertEqual(result, self.data)
        self.assertIn(("actions/runs/123/attempts/2", {}), self.calls)
        self.assertTrue(all(suffix != "immutable-releases" for suffix, _ in self.calls))

    def test_independent_mutable_destinations_check_fresh_release_immutability(self):
        listed = {"tag_name": "v1.2.3", "draft": False, "prerelease": False, "immutable": True}
        # Enumeration can be stale; each destination must GET the selected
        # release again before consuming its durable inputs or deploying.
        for invoke in (
            lambda: p.publish_manifests(REPO, self.root, self.data, self.work),
            lambda: p.publish_aur(REPO, self.root, self.data, self.work),
            lambda: p.check_site(REPO, self.data, self.work),
        ):
            with patch.object(p, "pages", return_value=[listed]), \
                    patch.object(p, "release", return_value={
                        "draft": False, "prerelease": False, "immutable": False}) as fresh, \
                    patch.object(p, "command") as command, \
                    self.assertRaisesRegex(ValueError, "immutable: true"):
                invoke()
            fresh.assert_called_once_with(REPO, "v1.2.3")
            command.assert_not_called()


class RegistryTests(unittest.TestCase):
    def test_only_404_means_absent(self):
        for status in (404, 401, 403, 429, 500, 503):
            error = urllib.error.HTTPError("https://crates.io", status, "failure", {}, io.BytesIO())
            try:
                with self.subTest(status=status), patch.object(p.urllib.request, "urlopen", side_effect=error):
                    if status == 404:
                        self.assertIsNone(p.registry_checksum("h5v", VERSION))
                    else:
                        with self.assertRaises(urllib.error.HTTPError):
                            p.registry_checksum("h5v", VERSION)
            finally:
                error.close()
        with patch.object(p.urllib.request, "urlopen", side_effect=urllib.error.URLError("offline")), \
                self.assertRaises(urllib.error.URLError):
            p.registry_checksum("h5v", VERSION)

    def test_exact_checksum_skips_and_mismatch_stops(self):
        with patch.object(p, "registry_checksum", return_value="a" * 64):
            self.assertTrue(p.registry_matches("h5v", VERSION, "a" * 64))
            with self.assertRaisesRegex(ValueError, "checksum conflict"):
                p.registry_matches("h5v", VERSION, "b" * 64)

    def test_registry_success_http_mock(self):
        response = MagicMock()
        response.__enter__.return_value.read.return_value = json.dumps({
            "version": {"checksum": "a" * 64}}).encode()
        with patch.object(p.urllib.request, "urlopen", return_value=response):
            self.assertEqual(p.registry_checksum("h5v", VERSION), "a" * 64)

    def test_gh_explicit_status_and_errors(self):
        for status in (404, 403, 500):
            result = subprocess.CompletedProcess([], 1, f"HTTP/2.0 {status} Error\n\n{{}}".encode(), b"error")
            with patch.object(p.subprocess, "run", return_value=result):
                if status == 404:
                    self.assertIsNone(p.api(REPO, "test", missing=True))
                else:
                    with self.assertRaises(ValueError):
                        p.api(REPO, "test", missing=True)


class CratePublicationTests(Fixture):
    def setUp(self):
        super().setUp()
        tar(self.root / "release-source.tar.gz", {
            "Cargo.toml": f'[package]\nname="h5v"\nversion="{VERSION}"\n'.encode(),
            "macros/Cargo.toml": f'[package]\nname="h5v-macros"\nversion="{VERSION}"\n'.encode(),
        })
        self.package_bytes = {"h5v-macros": b"macro crate", "h5v": b"main crate"}
        for crate, raw in self.package_bytes.items():
            self.data["files"][f"{crate}-{VERSION}.crate"] = p.sha256(raw)
        self.registry = {}
        self.commands = []
        self.fail_main = False
        self.normalize_main = False
        self.change_actual_upload = False

    def cargo(self, args, *, cwd=None, env=None):
        self.commands.append(args)
        self.assertEqual(env["H5V_RELEASE_VERSION"], VERSION)
        self.assertEqual(env["RUSTUP_TOOLCHAIN"], "1.99.0")
        self.assertNotIn("GH_TOKEN", env)
        self.assertNotIn("RELEASE_SETTINGS_READ_TOKEN", env)
        self.assertNotIn("CARGO_REGISTRY_TOKEN", env)
        self.assertNotIn("CARGO_REGISTRIES_CRATES_IO_TOKEN", env)
        target = Path(env["CARGO_TARGET_DIR"]) / "package"
        if args[1] == "package":
            self.assertNotIn("CARGO_TOKEN", env)
            if "--workspace" in args:
                target.mkdir(parents=True)
                for crate, raw in self.package_bytes.items():
                    (target / f"{crate}-{VERSION}.crate").write_bytes(raw)
            else:
                self.assertIn("--no-verify", args)
                self.assertIn("--locked", args)
                crate = args[args.index("-p") + 1]
                normalized = Path(args[args.index("--target-dir") + 1])
                self.assertFalse(normalized.is_relative_to(Path(cwd)))
                target = normalized / "package"
                target.mkdir(parents=True)
                raw = self.package_bytes[crate]
                if self.normalize_main and crate == "h5v":
                    raw = b"changed lockfile"
                (target / f"{crate}-{VERSION}.crate").write_bytes(raw)
        else:
            crate = args[args.index("-p") + 1]
            self.assertNotIn("--dry-run", args)
            self.assertNotIn("--token", args)
            self.assertEqual(args[-2:], ["--registry", "crates-io"])
            self.assertEqual(env["CARGO_TOKEN"], "fake-token")
            provider = Path(env["CARGO_REGISTRY_CREDENTIAL_PROVIDER"])
            self.assertEqual(provider.stat().st_mode & 0o777, 0o755)
            self.assertEqual(provider.read_bytes(),
                             Path(p.__file__).with_name("cargo_release_credential.py").read_bytes())
            self.assertEqual(p.decode(Path(env["H5V_CARGO_APPROVAL"]).read_bytes()), self.data)
            # Actual publish regenerates in tmp-crate, not the workspace
            # package path. Ask the real trusted provider to approve these bytes.
            actual = target / "tmp-crate" / f"{crate}-{VERSION}.crate"
            actual.parent.mkdir(parents=True, exist_ok=True)
            raw = self.package_bytes[crate]
            if self.change_actual_upload and crate == "h5v":
                raw = b"actual upload drift after normalized comparison"
            actual.write_bytes(raw)
            request = {"v": 1, "registry": {
                "index-url": "sparse+https://index.crates.io/", "name": "crates-io"},
                "kind": "get", "operation": "publish", "name": crate,
                "vers": VERSION, "cksum": p.sha256(raw)}
            response = subprocess.run([str(provider), "--cargo-plugin"], env=env,
                                      input=json.dumps(request).encode() + b"\n",
                                      capture_output=True, check=True)
            protocol = [p.decode(line) for line in response.stdout.splitlines()]
            self.assertEqual(protocol[0], {"v": [1]})
            if "Err" in protocol[1]:
                raise subprocess.CalledProcessError(1, args)
            if crate == "h5v" and self.fail_main:
                raise subprocess.CalledProcessError(1, args)
            self.registry[crate] = p.sha256(raw)
        return b""

    def invoke(self, name, checksum=None):
        work = self.work / name
        work.mkdir()
        with patch.object(p, "latest_guard") as latest, \
                patch.object(p, "release", return_value={"draft": False, "prerelease": False, "immutable": True}), \
                patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "command", side_effect=self.cargo), \
                patch.object(p, "registry_checksum", side_effect=checksum or (
                    lambda crate, version: self.registry.get(crate))), \
                patch.object(p.time, "sleep"), patch.dict(os.environ, {
                    "CARGO_TOKEN": "fake-token", "CARGO_REGISTRY_TOKEN": "must-strip",
                    "CARGO_REGISTRIES_CRATES_IO_TOKEN": "must-strip",
                    "RELEASE_SETTINGS_READ_TOKEN": "must-strip-admin-read"}):
            p.publish_crates(REPO, self.root, self.data, work)
            latest.assert_not_called()

    def published(self):
        return [args[args.index("-p") + 1] for args in self.commands
                if args[1] == "publish" and "--dry-run" not in args]

    def test_macros_first_partial_failure_then_retry_only_main(self):
        self.fail_main = True
        with self.assertRaises(subprocess.CalledProcessError):
            self.invoke("first")
        self.assertEqual(self.published(), ["h5v-macros", "h5v"])
        self.commands.clear()
        self.fail_main = False
        self.invoke("retry")
        self.assertEqual(self.published(), ["h5v"])
        self.assertEqual(self.commands[0][1], "package")

    def test_both_present_no_registry_writes_but_both_rebuilt(self):
        self.registry = {crate: self.data["files"][f"{crate}-{VERSION}.crate"] for crate in self.package_bytes}
        self.invoke("skip")
        self.assertEqual(len(self.commands), 1)
        self.assertEqual(self.commands[0][1], "package")

    def test_rebuild_mismatch_prevents_any_publish(self):
        self.data["files"][f"h5v-{VERSION}.crate"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "repackaging checksum conflict"):
            self.invoke("mismatch")
        self.assertEqual(self.published(), [])

    def test_post_macros_lock_normalization_conflict_exposed_before_main_upload(self):
        self.normalize_main = True
        with self.assertRaisesRegex(ValueError, "repackaging checksum conflict"):
            self.invoke("normalization")
        self.assertEqual(self.published(), ["h5v-macros"])

    def test_registry_conflict_before_any_upload(self):
        self.registry["h5v"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "registry checksum conflict"):
            self.invoke("registry-conflict")
        self.assertEqual(self.published(), [])

    def test_actual_upload_drift_is_denied_even_after_normalized_package_matches(self):
        self.change_actual_upload = True
        with self.assertRaises(subprocess.CalledProcessError):
            self.invoke("actual-drift")
        self.assertIn("h5v-macros", self.registry)
        self.assertNotIn("h5v", self.registry)

    def test_old_published_stable_crates_can_recover_without_latest_restriction(self):
        # No latest endpoint or release enumeration is needed for immutable
        # crate identities, even if newer GitHub releases already exist.
        with patch.object(p, "pages", return_value=[
            {"tag_name": "v2.0.0", "draft": False, "prerelease": False}
        ]) as releases:
            self.invoke("old-stable")
        releases.assert_not_called()
        self.assertEqual(self.published(), ["h5v-macros", "h5v"])

    def test_crate_recovery_rejects_draft_and_changed_source_tag(self):
        for selected, source in (({"draft": True, "prerelease": False, "immutable": True}, SOURCE),
                                 ({"draft": False, "prerelease": True, "immutable": True}, SOURCE),
                                 ({"draft": False, "prerelease": False, "immutable": True}, "c" * 40)):
            with patch.object(p, "release", return_value=selected), \
                    patch.object(p, "tag_sha", return_value=source), \
                    patch.object(p, "command") as command, self.assertRaises(ValueError):
                p.publish_crates(REPO, self.root, self.data, self.work)
            command.assert_not_called()

    def test_crate_recovery_requires_fresh_boolean_immutability(self):
        for field in ({}, {"immutable": None}, {"immutable": False},
                      {"immutable": 1}, {"immutable": "true"}):
            selected = {"draft": False, "prerelease": False, **field}
            with patch.object(p, "release", return_value=selected), \
                    patch.object(p, "command") as command, \
                    self.assertRaisesRegex(ValueError, "immutable: true"):
                p.publish_crates(REPO, self.root, self.data, self.work)
            command.assert_not_called()

    def test_failed_upload_does_not_swallow_registry_conflict_or_api_error(self):
        self.fail_main = True
        for code in (None, 403, 500):
            self.registry.clear()
            self.commands.clear()
            error = urllib.error.HTTPError("https://crates.io", code, "failed", {}, io.BytesIO()) if code else None

            def checksum(crate, version):
                if crate == "h5v" and "h5v" in self.published():
                    if error:
                        raise error
                    return "0" * 64
                return self.registry.get(crate)

            try:
                with self.subTest(status=code):
                    if code:
                        with self.assertRaises(urllib.error.HTTPError):
                            self.invoke(f"failed-api-{code}", checksum)
                    else:
                        with self.assertRaisesRegex(ValueError, "registry checksum conflict"):
                            self.invoke("failed-conflict", checksum)
            finally:
                if error:
                    error.close()


class MetadataTests(Fixture):
    def setUp(self):
        super().setUp()
        self.bundle = self.work / "prepared"
        for directory in ("homebrew", "scoop", "aur", "winget"):
            (self.bundle / directory).mkdir(parents=True)
        (self.bundle / "homebrew/h5v.rb").write_text('version "1.2.3"\n')
        (self.bundle / "scoop/h5v.json").write_text('{"version":"1.2.3"}\n')
        (self.bundle / "aur/PKGBUILD").write_text("pkgver=1.2.3\n")
        (self.bundle / "aur/.SRCINFO").write_text("pkgver = 1.2.3\n")
        self.writes = []

    def manifest_api(self, repo, suffix, *, method="GET", payload=None, missing=False):
        if method != "GET":
            self.writes.append((suffix, method, payload))
            return {"sha": "e" * 40}
        if suffix == "git/ref/heads/main":
            return {"object": {"sha": "c" * 40}}
        if suffix.startswith("git/commits/"):
            return {"tree": {"sha": "d" * 40}}
        if suffix.startswith("contents/"):
            content = ('version "1.2.2"\n' if "Formula" in suffix else '{"version":"1.2.2"}').encode()
            return {"content": base64.b64encode(content).decode()}
        raise AssertionError(suffix)

    def test_manifest_update_only_two_paths_parented_to_current_main_no_force(self):
        with patch.object(p, "latest_guard"), patch.object(p, "package_bundle", return_value=self.bundle), \
                patch.object(p, "api", side_effect=self.manifest_api):
            p.publish_manifests(REPO, self.root, self.data, self.work)
        tree = next(payload for suffix, _, payload in self.writes if suffix == "git/trees")
        self.assertEqual({entry["path"] for entry in tree["tree"]}, {"Formula/h5v.rb", "bucket/h5v.json"})
        self.assertEqual(tree["base_tree"], "d" * 40)
        commit = next(payload for suffix, _, payload in self.writes if suffix == "git/commits")
        self.assertEqual(commit["parents"], ["c" * 40])
        self.assertEqual(self.writes[-1], ("git/refs/heads/main", "PATCH",
                                         {"sha": "e" * 40, "force": False}))

    def test_equal_manifests_no_writes(self):
        def api(repo, suffix, **kwargs):
            if suffix.startswith("contents/"):
                source = "homebrew/h5v.rb" if "Formula" in suffix else "scoop/h5v.json"
                return {"content": base64.b64encode((self.bundle / source).read_bytes()).decode()}
            return self.manifest_api(repo, suffix, **kwargs)
        with patch.object(p, "latest_guard"), patch.object(p, "package_bundle", return_value=self.bundle), \
                patch.object(p, "api", side_effect=api):
            p.publish_manifests(REPO, self.root, self.data, self.work)
        self.assertEqual(self.writes, [])

    def test_newer_manifests_prevent_rollback(self):
        def api(repo, suffix, **kwargs):
            if suffix.startswith("contents/"):
                return {"content": base64.b64encode(b'version "2.0.0"\n').decode()}
            return self.manifest_api(repo, suffix, **kwargs)
        with patch.object(p, "latest_guard"), patch.object(p, "package_bundle", return_value=self.bundle), \
                patch.object(p, "api", side_effect=api), self.assertRaisesRegex(ValueError, "downgrade"):
            p.publish_manifests(REPO, self.root, self.data, self.work)
        self.assertEqual(self.writes, [])

    def test_aur_strict_host_pin_frozen_srcinfo_and_no_sourcing(self):
        calls = []

        def git(args, **kwargs):
            calls.append(args)
            ssh = kwargs["env"]["GIT_SSH_COMMAND"]
            self.assertIn("StrictHostKeyChecking=yes", ssh)
            self.assertIn("UserKnownHostsFile=", ssh)
            if args[1] == "clone":
                checkout = Path(args[-1])
                checkout.mkdir()
                (checkout / "PKGBUILD").write_text("pkgver=1.2.2\n")
            return b""

        with patch.object(p, "latest_guard"), patch.object(p, "package_bundle", return_value=self.bundle), \
                patch.object(p, "command", side_effect=git), \
                patch.dict(os.environ, {"AUR_SSH_PRIVATE_KEY": "fake-key",
                                        "AUR_KNOWN_HOSTS": "aur.archlinux.org ssh-ed25519 fake-pin"}):
            p.publish_aur(REPO, self.root, self.data, self.work)
        self.assertEqual((self.work / "aur/.SRCINFO").read_bytes(),
                         (self.bundle / "aur/.SRCINFO").read_bytes())
        self.assertEqual(calls[-1], ["git", "push", "origin", "HEAD"])
        self.assertTrue(all(args[0] == "git" for args in calls))
        self.assertEqual((self.work / "aur-key").stat().st_mode & 0o777, 0o600)

    def test_aur_missing_host_pin_fails_before_clone(self):
        with patch.object(p, "latest_guard"), patch.object(p, "package_bundle", return_value=self.bundle), \
                patch.object(p, "command") as command, \
                patch.dict(os.environ, {"AUR_SSH_PRIVATE_KEY": "fake-key", "AUR_KNOWN_HOSTS": ""}), \
                self.assertRaisesRegex(ValueError, "pinned"):
            p.publish_aur(REPO, self.root, self.data, self.work)
        command.assert_not_called()


class SiteAndWorkflowTests(Fixture):
    def test_generated_download_section_selected_tag_only(self):
        public = self.work / "public"
        (public / "artifacts").mkdir(parents=True)
        urls = [f"https://github.com/{REPO}/releases/download/v{VERSION}/{name}"
                for name in p.inventory(VERSION) if name.startswith("h5v")
                and name.endswith((".tar.gz", ".zip", ".msi", ".deb"))]
        html = '<a href="https://github.com/Owner/h5v/releases/tag/v0.1.0">history</a>'
        html += '<table class="artifacts-table">' + "".join(f'<a href="{url}">download</a>' for url in urls) + "</table>"
        path = public / "artifacts/index.html"
        path.write_text(html)
        (public / "index.html").write_text(
            '<div class="artifacts" data-tag="v1.2.3">' +
            "".join(f'<a href="{url}">download</a>' for url in urls) + "</div>")
        with patch.object(p, "latest_guard"), patch.object(p, "api", return_value={"tag_name": "v1.2.3"}):
            p.check_site(REPO, self.data, public)
            path.write_text(html.replace("/download/v1.2.3/", "/download/v1.2.2/", 1))
            with self.assertRaisesRegex(ValueError, "downloads"):
                p.check_site(REPO, self.data, public)
            path.write_text(html)
            (public / "index.html").write_text(
                (public / "index.html").read_text().replace('data-tag="v1.2.3"', 'data-tag="v1.2.2"'))
            with self.assertRaisesRegex(ValueError, "home installation"):
                p.check_site(REPO, self.data, public)

    def test_independent_graph_current_trusted_checkout_and_destination_locks(self):
        text = (Path(__file__).resolve().parents[1] / ".github/workflows/publish.yml").read_text()
        jobs = dict(re.findall(r"(?ms)^  ([a-z]+):\n(.*?)(?=^  [a-z]+:\n|\Z)", text))
        self.assertEqual(set(jobs), {"load", "github", "crates", "manifests", "aur", "site"})
        for name in ("crates", "manifests", "aur", "site"):
            job = jobs[name]
            self.assertIn("needs: [load, github]", job)
            self.assertIn("always()", job)
            self.assertIn("needs.github.result == 'skipped'", job)
            self.assertIn("needs.load.outputs.promote == 'false'", job)
            self.assertIn(f"group: h5v-publication-{name}-", job)
            self.assertIn("cancel-in-progress: false", job)
            self.assertIn("ref: ${{ github.sha }}", job)
            self.assertIn("persist-credentials: false", job)
            self.assertNotIn("RELEASE_SETTINGS_READ_TOKEN", job)
        self.assertIn("RELEASE_SETTINGS_READ_TOKEN: ${{ secrets.RELEASE_SETTINGS_READ_TOKEN }}", jobs["github"])
        self.assertNotIn("RELEASE_SETTINGS_READ_TOKEN", jobs["load"])
        self.assertNotIn("administration:", text)
        self.assertNotIn("CARGO_TOKEN", jobs["site"])
        self.assertNotIn("contents: write", jobs["load"])
        self.assertNotIn("contents: write", jobs["crates"])
        self.assertIn("refs/heads/main", jobs["load"])


if __name__ == "__main__":
    unittest.main()
