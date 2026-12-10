#!/usr/bin/env python3
"""Offline publication tests. Every GitHub/registry/write boundary is mocked."""

import base64
from contextlib import ExitStack, contextmanager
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
BASE = "c" * 40
BASE_TAG = "v1.2.2"
VERSION = "1.2.3"


def manifest(schema=1, version=VERSION):
    values = {
        "schema": schema, "repository": REPO, "version": version, "tag": f"v{version}",
        "source_sha": SOURCE, "workflow_sha": SOURCE, "prepare_run_id": "123",
        "prepare_run_attempt": "2", "toolchain": "1.99.0", "files": {},
    }
    if schema == 2:
        values.update(base_tag=BASE_TAG, base_sha=BASE)
    return values


def candidate(root, schema=1, version=VERSION):
    root.mkdir()
    data = manifest(schema, version)
    for name in p.inventory(version, schema):
        if not name.endswith(".sha256"):
            (root / name).write_bytes(name.encode())
    for name in p.inventory(version, schema):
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
            "name": "Prepare release",
        }
        self.workflow = {"id": 42, "path": ".github/workflows/release.yml", "name": "Prepare release"}
        self.calls = []

    def trusted_api(self, repo, suffix, **kwargs):
        self.assertEqual(repo, REPO)
        self.calls.append((suffix, kwargs))
        if suffix in ("actions/runs/123", "actions/runs/123/attempts/2"):
            return copy.deepcopy(self.run)
        if suffix == "actions/workflows/42":
            return copy.deepcopy(self.workflow)
        if suffix == f"compare/{SOURCE}...{DISPATCH}":
            return {"status": "ahead"}
        raise AssertionError(f"unexpected API: {suffix}")

    def zip(self):
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as archive:
            for path in self.root.iterdir():
                archive.writestr(path.name, path.read_bytes())
        return stream.getvalue()

    def completion(self):
        return {"action": "completed", "repository": {"full_name": REPO},
                "workflow_run": copy.deepcopy(self.run), "workflow": copy.deepcopy(self.workflow)}

    def artifact(self, payload):
        return {"id": 77, "name": "release-candidate-123-2", "expired": False,
                "digest": f"sha256:{p.sha256(payload)}", "workflow_run": {
                    "id": 123, "head_sha": SOURCE, "head_branch": "main"}}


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
            ("path", ".github/workflows/evil.yml"), ("path", f"{p.PREPARE_PATH}@feature"),
            ("path", f"{p.PREPARE_PATH}@refs/tags/main"), ("head_sha", "c" * 40),
        ):
            with self.subTest(field=field):
                original = self.run[field]
                self.run[field] = value
                with patch.object(p, "api", side_effect=self.trusted_api), self.assertRaises(ValueError):
                    p.trusted_preparation(REPO, self.data, DISPATCH)
                self.run[field] = original

    def test_run_paths_accept_only_known_main_suffixes_without_weakening_api_workflow_path(self):
        for suffix in ("@main", "@refs/heads/main"):
            with self.subTest(suffix=suffix):
                self.run["path"] = p.PREPARE_PATH + suffix
                event = self.completion()
                identity, workflow_id = p.completion_identity(REPO, event)
                with patch.object(p, "api", side_effect=self.trusted_api):
                    p.trusted_run(REPO, "123", "2", DISPATCH, expected=identity, workflow_id=workflow_id)
                with patch.dict(self.workflow, path=self.run["path"]), \
                        patch.object(p, "api", side_effect=self.trusted_api), \
                        self.assertRaisesRegex(ValueError, "unexpected preparation workflow"):
                    p.trusted_preparation(REPO, self.data, DISPATCH)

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
        with patch.object(p, "api", side_effect=self.trusted_api), \
                patch.object(p, "pages", return_value=[self.artifact(payload)]), \
                patch.object(p.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, payload)) as run:
            result = p.load(REPO, "all", "123", "", self.work / "out", DISPATCH)
        self.assertEqual(result, self.data)
        run.assert_called_once()
        self.assertEqual(run.call_args.args[0],
                         ["gh", "api", "-H", "Accept: application/json", f"repos/{REPO}/actions/artifacts/77/zip"])
        self.assertTrue(all(not kwargs for _, kwargs in self.calls))

    def test_exact_manual_attempt_does_not_resolve_latest(self):
        payload = self.zip()
        with patch.object(p, "api", side_effect=self.trusted_api), \
                patch.object(p, "pages", return_value=[self.artifact(payload)]), \
                patch.object(p, "binary", return_value=payload):
            result = p.load(REPO, "github", "123", "", self.work / "out", DISPATCH,
                            prepare_run_attempt="2")
        self.assertEqual(result, self.data)
        self.assertEqual(self.calls[0][0], "actions/runs/123/attempts/2")
        self.assertNotIn(("actions/runs/123", {}), self.calls)

    def test_attempt_requires_run_id_and_positive_integer(self):
        with patch.object(p, "api") as api:
            for run_id, tag, attempt in (("", "v1.2.3", "2"), ("123", "", "0"),
                                         ("123", "", "-2"), ("123", "", "02"), ("123", "", "2.0")):
                with self.subTest(attempt=attempt), self.assertRaises(ValueError):
                    p.load(REPO, "all", run_id, tag, self.work / "out", DISPATCH,
                           prepare_run_attempt=attempt)
            api.assert_not_called()

    def test_auto_cli_load_uses_exact_attempt_trusted_sha_and_effective_destination(self):
        payload = self.zip()
        event, output = self.work / "event.json", self.work / "outputs"
        event.write_text(json.dumps(self.completion()))
        env = {"GITHUB_REF": "refs/heads/main", "GITHUB_EVENT_NAME": "workflow_run",
               "GITHUB_REPOSITORY": REPO, "GITHUB_SHA": DISPATCH,
               "GITHUB_EVENT_PATH": str(event), "GITHUB_OUTPUT": str(output)}
        with patch.dict(os.environ, env), \
                patch("sys.argv", ["publisher", "load", "--inputs", str(self.work / "out")]), \
                patch.object(p, "api", side_effect=self.trusted_api), \
                patch.object(p, "pages", return_value=[self.artifact(payload)]), \
                patch.object(p, "binary", return_value=payload) as download:
            p.main()
        self.assertNotIn(("actions/runs/123", {}), self.calls)
        self.assertEqual(self.calls[0][0], "actions/runs/123/attempts/2")
        self.assertIn((f"compare/{SOURCE}...{DISPATCH}", {}), self.calls)
        self.assertIn("destination=all\npromote=true\n", output.read_text())
        download.assert_called_once_with(REPO, "actions/artifacts/77/zip", accept="application/json")

    def test_ineligible_completion_rejected_before_api(self):
        for key, value in (("event", "push"), ("head_branch", "feature"), ("status", "requested"),
                           ("conclusion", "cancelled"), ("name", "prepare release"),
                           ("path", ".github/workflows/other.yml"), ("id", 0), ("run_attempt", True),
                           ("head_sha", "main"), ("head_repository", {"full_name": "Fork/h5v"})):
            event = self.completion()
            event["workflow_run"][key] = value
            with self.subTest(key=key), patch.object(p, "api") as api, self.assertRaises(ValueError):
                p.load(REPO, "all", "", "", self.work / "out", DISPATCH, completion=event)
            api.assert_not_called()
        for event in (dict(self.completion(), action="requested"),
                      dict(self.completion(), repository={"full_name": "Fork/h5v"}),
                      dict(self.completion(), workflow=dict(self.workflow, id=43))):
            with patch.object(p, "api") as api, self.assertRaises(ValueError):
                p.load(REPO, "all", "", "", self.work / "out", DISPATCH, completion=event)
            api.assert_not_called()

    def test_completion_mismatches_exact_api_run_attempt_sha_and_workflow_before_bytes(self):
        for key, value in (("id", 222), ("run_attempt", 3), ("head_sha", BASE), ("workflow_id", 43)):
            event = self.completion()
            event["workflow_run"][key] = value
            if key == "workflow_id":
                event["workflow"]["id"] = value
            with self.subTest(key=key), patch.object(p, "api", return_value=self.run), \
                    patch.object(p, "pages") as list_artifacts, patch.object(p, "binary") as download, \
                    self.assertRaises(ValueError):
                p.load(REPO, "all", "", "", self.work / "out", DISPATCH, completion=event)
            list_artifacts.assert_not_called()
            download.assert_not_called()

    def test_completion_rejects_candidate_with_other_declared_attempt(self):
        self.data["prepare_run_attempt"] = "3"
        (self.root / p.MANIFEST).write_text(json.dumps(self.data))
        payload = self.zip()
        with patch.object(p, "api", side_effect=self.trusted_api), \
                patch.object(p, "pages", return_value=[self.artifact(payload)]), \
                patch.object(p, "binary", return_value=payload), \
                self.assertRaisesRegex(ValueError, "candidate prepare_run_attempt mismatch"):
            p.load(REPO, "all", "", "", self.work / "out", DISPATCH, completion=self.completion())

    def test_schema_inventories_and_base_fields_are_exact(self):
        self.assertEqual(p.validate_files(self.root, REPO), self.data)
        root2 = self.work / "schema2"
        schema2 = candidate(root2, 2)
        self.assertEqual(p.validate_files(root2, REPO), schema2)
        for mutate in (
            lambda d: d.update(schema=True), lambda d: d.update(schema=3),
            lambda d: d.update(schema=1), lambda d: d.pop("base_sha"),
            lambda d: d.update(base_tag="v1.2.2-rc.1"), lambda d: d.update(base_tag=d["tag"]),
            lambda d: d.update(base_sha="main"), lambda d: d.update(base_sha=SOURCE),
            lambda d: d["files"].pop(p.CHANGELOG),
            lambda d: d["files"].update(extra="1" * 64),
        ):
            data = copy.deepcopy(schema2)
            mutate(data)
            with self.assertRaises(ValueError):
                p.validate_manifest(data, REPO)
        for legacy in (dict(self.data, base_tag=BASE_TAG),
                       dict(self.data, files=dict(self.data["files"], **{p.CHANGELOG: "a" * 64}))):
            with self.assertRaises(ValueError):
                p.validate_manifest(legacy, REPO)

    def test_expired_ambiguous_wrong_attempt_digest_artifact_rejected(self):
        payload = self.zip()
        artifact = self.artifact(payload)
        for records, error in (
            ([], "candidate artifact absent or ambiguous"),
            ([dict(artifact, expired=True)], "candidate artifact expired"),
            ([artifact, artifact], "candidate artifact absent or ambiguous"),
            ([dict(artifact, name="release-candidate-123-1")], "candidate artifact absent or ambiguous"),
            ([dict(artifact, workflow_run={"id": 999})], "artifact provenance mismatch"),
            ([dict(artifact, digest="sha256:" + "0" * 64)], "artifact download digest mismatch"),
        ):
            with self.subTest(records=records), patch.object(p, "api", side_effect=self.trusted_api), \
                    patch.object(p, "pages", return_value=records), \
                    patch.object(p, "binary", return_value=payload), \
                    self.assertRaisesRegex(ValueError, rf"\A{error}\Z"):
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
        for name, mode, duplicate in (("../escape", 0o100644, False), ("dir/file", 0o100644, False),
                                      ("link", 0o120777, False), ("dir/", 0o40755, False),
                                      ("duplicate", 0o100644, True)):
            with self.subTest(name=name):
                stream = io.BytesIO()
                with zipfile.ZipFile(stream, "w") as archive:
                    entry = zipfile.ZipInfo(name)
                    entry.external_attr = mode << 16
                    archive.writestr(entry, "data")
                    if duplicate:
                        with self.assertWarnsRegex(UserWarning, "Duplicate name"):
                            archive.writestr(name, "other data")
                with tempfile.TemporaryDirectory(dir=self.work) as directory, self.assertRaisesRegex(
                    ValueError, rf"\Aunsafe candidate zip member: {re.escape(name)}\Z"
                ):
                    p.extract_candidate_zip(stream.getvalue(), Path(directory) / "out")


class PromotionTests(Fixture):
    def assets(self):
        return {path.name: {"id": index, "name": path.name}
                for index, path in enumerate(self.root.iterdir(), 1)}

    @contextmanager
    def github_promotion(self, *, schema=2, draft=None, uploaded=(), tag_target=None, baseline=BASE_TAG,
                         base_sha=BASE, pending_refs=(), other_releases=(), comparison="ahead",
                         settings=(True, True), immutable=True, version=VERSION):
        if schema == 2:
            self.root = self.work / "schema2"
            self.data = candidate(self.root, 2, version)
        tag = self.data["tag"]
        claim = f"<!-- h5v-release-manifest-sha256: {p.sha256((self.root / p.MANIFEST).read_bytes())} -->"
        notes = (self.root / "release-notes.md").read_text()
        state = {"selected": None, "tag": tag_target, "writes": [], "claim": claim}
        if draft is not None:
            state["selected"] = {
                "id": 88, "tag_name": tag, "draft": True, "prerelease": False,
                "target_commitish": SOURCE, "body": claim if schema == 2 else notes, **draft,
            }
        assets = self.assets()
        remote = {name: (self.root / name).read_bytes() for name in uploaded}
        state["remote"] = remote
        starters = state["starters"] = {}
        checks = iter(settings)

        def asset_metadata(name):
            return dict(assets[name], state="starter" if name in starters else "uploaded",
                        size=starters[name] if name in starters else len(remote[name]))

        def api(repo, suffix, *, method="GET", payload=None, **kwargs):
            self.assertEqual(repo, REPO)
            if method != "GET":
                state["writes"].append((method, suffix, payload))
            if suffix == "immutable-releases":
                return {"enabled": next(checks)}
            if suffix == f"compare/{BASE}...{SOURCE}":
                return {"status": comparison}
            if (method, suffix) == ("POST", "releases"):
                self.assertIsNone(state["selected"])
                self.assertEqual(payload["body"], claim)
                self.assertEqual(payload["target_commitish"], SOURCE)
                self.assertTrue(payload["draft"])
                state["selected"] = {"id": 88, **payload}
                return dict(state["selected"])
            if (method, suffix) == ("POST", "git/refs"):
                self.assertIsNotNone(state["selected"], "must claim draft before creating tag")
                self.assertEqual(payload, {"ref": f"refs/tags/{tag}", "sha": SOURCE})
                state["tag"] = SOURCE
                return {}
            if (method, suffix) == ("PATCH", "releases/88"):
                self.assertEqual(payload, {"draft": False, "make_latest": "true", "body": notes})
                state["selected"].update(draft=False, immutable=immutable, body=payload["body"])
                return {}
            if (method, suffix) == ("GET", "releases/88"):
                return dict(state["selected"])
            if suffix.startswith("releases/assets/"):
                asset_id = int(suffix.rsplit("/", 1)[1])
                name = next(name for name, asset in assets.items() if asset["id"] == asset_id)
                if method == "GET":
                    return asset_metadata(name)
                if method == "DELETE":
                    self.assertTrue(state["selected"]["draft"])
                    self.assertTrue(p.empty_starter(asset_metadata(name)), "never delete an uploaded asset")
                    del starters[name]
                    del remote[name]
                    return {}
            raise AssertionError(f"unexpected {method} {suffix}")

        def pages(repo, suffix, key=None):
            if suffix == "releases":
                entries = [{"tag_name": baseline, "draft": False, "prerelease": False}, *other_releases]
                return entries + ([dict(state["selected"])] if state["selected"] else [])
            if suffix == "git/matching-refs/tags/v":
                tags = [baseline, *pending_refs] + ([tag] if state["tag"] else [])
                return [{"ref": f"refs/tags/{name}"} for name in tags]
            raise AssertionError(f"unexpected list {suffix}")

        def release(repo, name):
            self.assertEqual(name, tag)
            selected = state["selected"]
            return dict(selected) if selected is not None and not selected["draft"] else None

        def sha(repo, name):
            self.assertIn(name, (tag, baseline))
            return state["tag"] if name == tag else base_sha

        def download(repo, suffix):
            asset_id = int(suffix.rsplit("/", 1)[1])
            return next(remote[name] for name, asset in assets.items() if asset["id"] == asset_id)

        def upload(args, **kwargs):
            self.assertEqual(args[:4], ["gh", "release", "upload", tag])
            self.assertEqual(args[5:], ["--repo", REPO])
            path = Path(args[4])
            self.assertNotIn(path.name, remote, "must never overwrite an existing asset")
            self.assertTrue(state["selected"]["draft"])
            self.assertEqual(state["tag"], SOURCE)
            state["writes"].append(("upload", path.name, None))
            if state.get("upload_502") == path.name:
                del state["upload_502"]
                starters[path.name] = 0
                remote[path.name] = b""
                raise subprocess.CalledProcessError(1, args, stderr=b"HTTP 502")
            remote[path.name] = path.read_bytes()

        with ExitStack() as stack:
            for name, function in (
                ("api", api), ("pages", pages), ("release", release), ("tag_sha", sha),
                ("release_assets", lambda repo, release_id: {name: asset_metadata(name) for name in remote}),
                ("binary", download), ("command", upload),
            ):
                state[name] = stack.enter_context(patch.object(p, name, side_effect=function))
            yield state

    def test_published_legacy_verification_ignores_settings_edited_body_and_unrelated_asset(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        assets["unrelated-extra"] = {"id": 999}
        with patch.dict(os.environ, {"RELEASE_SETTINGS_READ_TOKEN": "", "RELEASE_PROMOTION_TOKEN": ""}), \
                patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages") as pages, \
                patch.object(p, "release", return_value={"id": 88, "draft": False, "prerelease": False,
                             "immutable": True, "body": "edited release description"}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                patch.object(p, "api") as api, patch.object(p, "command") as command:
            p.promote(REPO, self.root, self.data, published_only=True)
        api.assert_not_called()
        pages.assert_not_called()
        command.assert_not_called()

    def test_asset_conflict_stops_before_upload_or_publish(self):
        with self.github_promotion(draft={}, uploaded=("release-notes.md", p.CHANGELOG)) as gh:
            gh["remote"]["release-notes.md"] = b""  # finished, not a starter despite zero length
            gh["remote"][p.CHANGELOG] = b""
            gh["starters"][p.CHANGELOG] = 0
            with self.assertRaisesRegex(ValueError, "checksum conflict"):
                p.promote(REPO, self.root, self.data)
            self.assertEqual(gh["writes"], [])

    def test_upload_502_retry_removes_only_exact_empty_starter_then_uploads(self):
        expected = p.inventory(VERSION, 2) | {p.MANIFEST}
        name = "release-notes.md"
        with self.github_promotion(draft={}, tag_target=SOURCE, uploaded=expected - {name},
                                   settings=(True, True, True)) as gh:
            gh["upload_502"] = name
            with self.assertRaisesRegex(subprocess.CalledProcessError, "non-zero exit status"):
                p.promote(REPO, self.root, self.data)
            self.assertEqual(gh["writes"], [("upload", name, None)])
            self.assertEqual(gh["starters"], {name: 0})
            asset_id = self.assets()[name]["id"]
            gh["writes"].clear()
            p.promote(REPO, self.root, self.data)
            self.assertEqual([write[:2] for write in gh["writes"]],
                             [("DELETE", f"releases/assets/{asset_id}"), ("upload", name),
                              ("PATCH", "releases/88")])
            self.assertFalse(gh["starters"])
            self.assertEqual(gh["remote"][name], (self.root / name).read_bytes())

    def test_starter_cleanup_rejects_unknown_names_and_noninteger_or_nonzero_sizes(self):
        name = "release-notes.md"
        origin = self.work
        for index, size in enumerate((False, None, "0", 1)):
            self.work = origin / str(index)
            self.work.mkdir()
            with self.subTest(size=size), self.github_promotion(draft={}, uploaded=(name,)) as gh:
                gh["starters"][name] = size
                with self.assertRaisesRegex(ValueError, "unfinished release asset"):
                    p.promote(REPO, self.root, self.data)
                self.assertEqual(gh["writes"], [])
        self.work = origin
        with self.github_promotion(draft={}) as gh, \
                patch.object(p, "release_assets", return_value={"unknown": {"state": "starter", "size": 0}}), \
                self.assertRaisesRegex(ValueError, "unexpected release asset"):
            p.promote(REPO, self.root, self.data)
        self.assertEqual(gh["writes"], [])

    def test_starter_cleanup_rejects_changed_draft_claim_or_finished_asset(self):
        name = "release-notes.md"
        origin = self.work
        for index, error in enumerate(("conflicting release draft", "starter asset changed")):
            self.work = origin / str(index)
            self.work.mkdir()
            with self.subTest(error=error), self.github_promotion(draft={}, uploaded=(name,)) as gh:
                gh["starters"][name] = 0
                api = gh["api"].side_effect

                def changed(repo, endpoint, **kwargs):
                    response = api(repo, endpoint, **kwargs)
                    if index == 0 and endpoint == "releases/88":
                        response["body"] = "different claim"
                    if index == 1 and endpoint.startswith("releases/assets/"):
                        response["state"] = "uploaded"
                    return response

                gh["api"].side_effect = changed
                with self.assertRaisesRegex(ValueError, error):
                    p.promote(REPO, self.root, self.data)
                self.assertEqual(gh["writes"], [])

    def test_exact_draft_without_ref_retry_uploads_only_missing_then_publishes(self):
        prepared = (p.inventory(VERSION, 2) | {p.MANIFEST}) - {"release-notes.md"}
        with self.github_promotion(draft={}, uploaded=prepared) as gh:
            p.promote(REPO, self.root, self.data)
            self.assertEqual([write[:2] for write in gh["writes"]],
                             [("POST", "git/refs"), ("upload", "release-notes.md"), ("PATCH", "releases/88")])

    def test_new_promotion_claims_draft_before_creating_tag_and_verifies_exact_retry(self):
        with self.github_promotion() as gh:
            p.promote(REPO, self.root, self.data)
            self.assertEqual([write[:2] for write in gh["writes"][:2]],
                             [("POST", "releases"), ("POST", "git/refs")])
            self.assertEqual(gh["writes"][0][2]["body"], gh["claim"])
            self.assertEqual(gh["writes"][-1][:2], ("PATCH", "releases/88"))
            self.assertEqual(set(gh["remote"]), p.inventory(VERSION, 2) | {p.MANIFEST})
            gh["writes"].clear()
            p.promote(REPO, self.root, self.data)
            self.assertEqual(gh["writes"], [])

    def test_stale_higher_candidate_blocked_by_current_baseline(self):
        with self.github_promotion(baseline="v1.3.0", version="99.0.0") as gh:
            with self.assertRaisesRegex(ValueError, "differs from frozen base"):
                p.promote(REPO, self.root, self.data)
            self.assertEqual(gh["writes"], [])

    def test_changed_base_target_or_different_ancestry_stops_promotion(self):
        for case in ({"base_sha": DISPATCH}, {"comparison": "diverged"}):
            self.work = self.work / next(iter(case))
            self.work.mkdir()
            with self.github_promotion(**case) as gh, self.assertRaisesRegex(ValueError, "frozen base"):
                p.promote(REPO, self.root, self.data)
            self.assertEqual(gh["writes"], [])

    def test_orphan_matching_source_and_other_pending_candidates_block_promotion(self):
        cases = (
            ({"tag_target": SOURCE}, "orphan"),
            ({"pending_refs": ("v3.0.0",)}, "unpublished stable refs"),
            ({"other_releases": ({"tag_name": "v1.4.0", "draft": True, "prerelease": False},)},
             "unpublished stable refs"),
        )
        origin = self.work
        for index, (case, error) in enumerate(cases):
            self.work = origin / str(index)
            self.work.mkdir()
            with self.github_promotion(**case) as gh, self.assertRaisesRegex(ValueError, error):
                p.promote(REPO, self.root, self.data)
            self.assertEqual(gh["writes"], [])

    def test_conflicting_no_ref_draft_cannot_be_adopted_even_with_same_source(self):
        claim = f"<!-- h5v-release-manifest-sha256: {'0' * 64} -->"
        with self.github_promotion(draft={"body": claim}) as gh, \
                self.assertRaisesRegex(ValueError, "conflicting release draft manifest claim"):
            p.promote(REPO, self.root, self.data)
        self.assertEqual(gh["writes"], [])

    def test_legacy_cannot_start_new_promotion_and_draft_requires_exact_uploaded_manifest(self):
        for draft, uploaded, error in (
            (None, (), "new promotion from schema 1"),
            ({}, (), "original uploaded manifest"),
            ({}, (p.MANIFEST,), "manifest digest differs"),
        ):
            with self.subTest(draft=draft, uploaded=uploaded), \
                    self.github_promotion(schema=1, draft=draft, uploaded=uploaded,
                                          tag_target=SOURCE if draft is not None else None) as gh:
                if uploaded:
                    gh["remote"][p.MANIFEST] += b"\n"
                with self.assertRaisesRegex(ValueError, error):
                    p.promote(REPO, self.root, self.data)
                self.assertEqual(gh["writes"], [])

    def test_legacy_resume_authenticates_uploaded_manifest_and_finishes(self):
        present = (p.inventory(VERSION) | {p.MANIFEST}) - {"release-notes.md"}
        with self.github_promotion(schema=1, draft={"target_commitish": "main"},
                                   tag_target=SOURCE, uploaded=present) as gh:
            p.promote(REPO, self.root, self.data)
            self.assertEqual([write[:2] for write in gh["writes"]],
                             [("upload", "release-notes.md"), ("PATCH", "releases/88")])

    def test_paginated_refs_and_releases_follow_link_header_not_page_size_or_link_url(self):
        def response(data, link=b""):
            return subprocess.CompletedProcess(
                [], 0, b"HTTP/2.0 200 OK\n" + link + b"\n" + json.dumps(data).encode(), b"")

        for endpoint in ("releases", "git/matching-refs/tags/v"):
            first, second = [{"name": "first"}], [{"name": "more"}] * 100
            with self.subTest(endpoint=endpoint), patch.object(p.subprocess, "run", side_effect=[
                response(first, b'Link: <https://untrusted.invalid/path>; rel="next"\n'),
                response(second, b'link: <https://untrusted.invalid/prev>; rel="prev"\n'),
            ]) as run:
                self.assertEqual(p.pages(REPO, endpoint), first + second)
            self.assertEqual([call.args[0][-1] for call in run.call_args_list],
                             [f"repos/{REPO}/{endpoint}?per_page=100&page={page}" for page in (1, 2)])

    def test_release_tag_recovery_cannot_create_promotion(self):
        with self.github_promotion() as gh, self.assertRaisesRegex(ValueError, "requires an existing published"):
            p.promote(REPO, self.root, self.data, published_only=True)
        self.assertEqual(gh["writes"], [])

    def test_wrong_existing_tag_rejected_before_writes(self):
        with self.github_promotion(tag_target=BASE) as gh, self.assertRaisesRegex(ValueError, "different source"):
            p.promote(REPO, self.root, self.data)
        self.assertEqual(gh["writes"], [])

    def test_release_tag_recovery_is_read_only_and_does_not_need_artifact(self):
        assets = self.assets()
        contents = {asset["id"]: (self.root / name).read_bytes() for name, asset in assets.items()}
        assets["unrelated-extra"] = {"id": 999}
        with patch.object(p, "release", return_value={"id": 88, "draft": False, "prerelease": False, "immutable": True}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "binary", side_effect=lambda repo, url: contents[int(url.rsplit("/", 1)[1])]), \
                patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "api", side_effect=self.trusted_api):
            result = p.load(REPO, "crates", "", "v1.2.3", self.work / "recovered", DISPATCH)
            self.assertEqual(result, self.data)
        self.assertTrue(all(not kwargs for _, kwargs in self.calls))

    def test_schema_two_published_recovery_and_verification_reject_extra_asset(self):
        self.root = self.work / "schema2"
        self.data = candidate(self.root, 2)
        assets = dict(self.assets(), extra={"id": 999})
        selected = {"id": 88, "draft": False, "prerelease": False, "immutable": True}
        with patch.object(p, "release", return_value=selected), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "api", side_effect=self.trusted_api), \
                patch.object(p, "binary", return_value=(self.root / p.MANIFEST).read_bytes()) as binary:
            with self.assertRaisesRegex(ValueError, "durable release asset inventory mismatch"):
                p.load(REPO, "crates", "", self.data["tag"], self.work / "recovered", DISPATCH)
            with self.assertRaisesRegex(ValueError, "unexpected release asset inventory"):
                p.promote(REPO, self.root, self.data)
        binary.assert_called_once_with(REPO, f"releases/assets/{assets[p.MANIFEST]['id']}")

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
        changed = copy.deepcopy(self.data)
        changed["files"]["release-notes.md"] = p.sha256(b"modified")
        responses = [subprocess.CompletedProcess([], 0, payload)
                     for payload in (json.dumps(changed).encode(), original)]

        with patch.object(p, "release", return_value={"id": 88, "draft": False, "prerelease": False, "immutable": True}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p.subprocess, "run", side_effect=responses) as run, \
                patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[self.artifact(original)]), \
                patch.object(p, "api", side_effect=self.trusted_api), \
                self.assertRaisesRegex(ValueError, "differs from original"):
            p.load(REPO, "aur", "", "v1.2.3", self.work / "recovered", DISPATCH)
        self.assertEqual([call.args[0] for call in run.call_args_list], [
            ["gh", "api", "-H", "Accept: application/octet-stream", f"repos/{REPO}/releases/assets/{assets[p.MANIFEST]['id']}"],
            ["gh", "api", "-H", "Accept: application/json", f"repos/{REPO}/actions/artifacts/77/zip"],
        ])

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

    def test_promotion_token_is_limited_to_three_release_writes(self):
        result = subprocess.CompletedProcess([], 0, b"HTTP/2.0 200 OK\n\n{}", b"")
        release = {"draft": True, "target_commitish": SOURCE}
        ref = {"ref": f"refs/tags/v{VERSION}", "sha": SOURCE}
        final = {"draft": False}
        with patch.dict(os.environ, {"GH_TOKEN": "ordinary", p.PROMOTION_TOKEN: "scoped",
                                     p.SETTINGS_TOKEN: "settings"}), \
                patch.object(p.subprocess, "run", return_value=result) as run:
            for method, endpoint, payload in (("POST", "releases", release), ("POST", "git/refs", ref),
                                               ("PATCH", "releases/42", final)):
                p.api(REPO, endpoint, method=method, payload=payload, auth_env=p.PROMOTION_TOKEN)
            p.api(REPO, "git/refs", method="POST", payload=ref)
            p.api(REPO, "releases/42")
            p.api(REPO, "releases/assets/43", method="DELETE")
            p.command(["gh", "release", "upload"])
            for method, endpoint, payload in (
                ("GET", "releases/42", None),
                ("DELETE", "releases/assets/43", None),
                ("POST", "git/refs", dict(ref, ref="refs/heads/main")),
                ("POST", "git/refs", dict(ref, sha=int("1" * 40))),
                ("POST", "releases", dict(release, target_commitish="main")),
                ("PATCH", "releases/42", {"draft": True}),
                ("PATCH", "git/refs/heads/main", final),
            ):
                with self.subTest(method=method, endpoint=endpoint), \
                        self.assertRaisesRegex(ValueError, "promotion credential is restricted"):
                    p.api(REPO, endpoint, method=method, payload=payload, auth_env=p.PROMOTION_TOKEN)
        self.assertEqual([call.kwargs["env"]["GH_TOKEN"] for call in run.call_args_list],
                         ["scoped"] * 3 + ["ordinary"] * 4)
        for call in run.call_args_list:
            self.assertNotIn(p.PROMOTION_TOKEN, call.kwargs["env"])
            self.assertNotIn(p.SETTINGS_TOKEN, call.kwargs["env"])
            self.assertNotIn("scoped", call.args[0])

    def test_older_frozen_source_retries_exact_writes_with_scoped_token(self):
        self.assertNotEqual(SOURCE, DISPATCH)
        real_api = p.api
        origin = self.work
        for index, (blocked, status) in enumerate((("releases", 403), ("git/refs", 404))):
            self.work = origin / str(index)
            self.work.mkdir()
            with self.subTest(blocked=blocked), \
                    self.github_promotion(settings=(True, True, True)) as gh, \
                    patch.dict(os.environ, {"GH_TOKEN": "built-in", p.PROMOTION_TOKEN: ""}):
                mock_api = gh["api"].side_effect
                writes = []

                def api(repo, endpoint, **kwargs):
                    if endpoint == f"compare/{SOURCE}...{DISPATCH}":
                        return {"status": "ahead", "files": [{"filename": p.PREPARE_PATH}]}
                    if endpoint.startswith("actions/"):
                        return self.trusted_api(repo, endpoint, **kwargs)
                    if kwargs.get("auth_env") == p.PROMOTION_TOKEN:
                        return real_api(repo, endpoint, **kwargs)
                    return mock_api(repo, endpoint, **kwargs)

                def run(args, *, input, env, **kwargs):
                    endpoint = args[-3].removeprefix(f"repos/{REPO}/")
                    method = args[args.index("--method") + 1]
                    payload = json.loads(input)
                    token = env["GH_TOKEN"]
                    writes.append((endpoint, token, payload))
                    if endpoint == blocked and token == "built-in":
                        return subprocess.CompletedProcess(args, 1, f"HTTP/2.0 {status}\n\n{{}}".encode(), b"")
                    body = json.dumps(mock_api(REPO, endpoint, method=method, payload=payload)).encode()
                    return subprocess.CompletedProcess(args, 0, b"HTTP/2.0 200 OK\n\n" + body, b"")

                gh["api"].side_effect = api
                with patch.object(p.subprocess, "run", side_effect=run):
                    p.trusted_preparation(REPO, self.data, DISPATCH)
                    with self.assertRaisesRegex(ValueError, f"HTTP {status}.*configure RELEASE_PROMOTION_TOKEN"):
                        p.promote(REPO, self.root, self.data)
                    self.assertFalse(gh["tag"])
                    with patch.dict(os.environ, {p.PROMOTION_TOKEN: "scoped"}):
                        p.promote(REPO, self.root, self.data)
                compared = [(token, payload) for endpoint, token, payload in writes if endpoint == blocked]
                self.assertEqual([token for token, _ in compared], ["built-in", "scoped"])
                self.assertEqual(compared[0][1], compared[1][1])
                self.assertTrue(gh["selected"]["immutable"])
                self.assertEqual(gh["tag"], SOURCE)
                for endpoint, _, payload in writes:
                    if endpoint == "releases":
                        self.assertEqual(payload["target_commitish"], SOURCE)
                    if endpoint == "git/refs":
                        self.assertEqual(payload, {"ref": f"refs/tags/v{VERSION}", "sha": SOURCE})

    def test_settings_missing_token_and_http_errors_fail_before_any_write(self):
        with patch.dict(os.environ, {"RELEASE_SETTINGS_READ_TOKEN": ""}), \
                patch.object(p, "release", return_value=None), \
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
                    patch.object(p, "release", return_value=None), \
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
            with self.subTest(settings=settings), patch.object(p, "release", return_value=None), \
                    patch.object(p, "api", return_value=settings) as api, \
                    patch.object(p, "tag_sha") as tag, patch.object(p, "command") as command, \
                    self.assertRaisesRegex(ValueError, "must be enabled"):
                p.promote(REPO, self.root, self.data)
            api.assert_called_once_with(REPO, "immutable-releases", auth_env="RELEASE_SETTINGS_READ_TOKEN")
            tag.assert_not_called()
            command.assert_not_called()

    def test_settings_rechecked_immediately_before_draft_publication(self):
        prepared = p.inventory(VERSION, 2) | {p.MANIFEST}
        with self.github_promotion(draft={}, tag_target=SOURCE, uploaded=prepared, settings=(True, False)) as gh, \
                self.assertRaisesRegex(ValueError, "must be enabled"):
            p.promote(REPO, self.root, self.data)
        self.assertEqual([call.args[1] for call in gh["api"].call_args_list].count("immutable-releases"), 2)
        self.assertEqual(gh["writes"], [])

    def test_postpublication_fresh_get_must_report_immutable_true(self):
        prepared = p.inventory(VERSION, 2) | {p.MANIFEST}
        origin = self.work
        for index, field in enumerate((None, False, 1, "true")):
            self.work = origin / str(index)
            self.work.mkdir()
            with self.subTest(field=field), \
                    self.github_promotion(draft={}, tag_target=SOURCE, uploaded=prepared, immutable=field) as gh, \
                    self.assertRaisesRegex(ValueError, "immutable: true"):
                p.promote(REPO, self.root, self.data)
            self.assertEqual(gh["release"].call_count, 2)
            self.assertEqual([write[:2] for write in gh["writes"]], [("PATCH", "releases/88")])

    def test_published_immutable_release_missing_asset_never_attempts_upload(self):
        assets = self.assets()
        del assets["release-notes.md"]
        with patch.object(p, "tag_sha", return_value=SOURCE), \
                patch.object(p, "pages", return_value=[]), \
                patch.object(p, "release", return_value={
                    "id": 88, "draft": False, "prerelease": False, "immutable": True,
                    "body": (self.root / "release-notes.md").read_text()}), \
                patch.object(p, "release_assets", return_value=assets), \
                patch.object(p, "api", return_value={"enabled": True}) as api, \
                patch.object(p, "command") as command, patch.object(p, "binary") as binary, \
                self.assertRaisesRegex(ValueError, "incomplete release asset inventory"):
            p.promote(REPO, self.root, self.data)
        api.assert_not_called()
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
    def test_site_stages_only_verified_schema_two_changelog_and_preserves_legacy_checkout(self):
        checkout = self.work / "trusted"
        checkout.mkdir()
        changelog = checkout / p.CHANGELOG
        changelog.write_bytes(b"trusted legacy changelog")
        with patch.object(p, "latest_guard") as guard:
            p.stage_site_changelog(REPO, self.root, self.data, checkout)
            self.assertEqual(changelog.read_bytes(), b"trusted legacy changelog")
            guard.assert_called_once_with(REPO, self.data)

        root = self.work / "schema2"
        data = candidate(root, 2)
        frozen = (root / p.CHANGELOG).read_bytes()
        with patch.object(p, "latest_guard"):
            p.stage_site_changelog(REPO, root, data, checkout)
            self.assertEqual(changelog.read_bytes(), frozen)
            (root / p.CHANGELOG).write_bytes(b"tampered")
            with self.assertRaisesRegex(ValueError, "changelog checksum"):
                p.stage_site_changelog(REPO, root, data, checkout)
            self.assertEqual(changelog.read_bytes(), frozen)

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
        self.assertIn('workflow_run:\n    workflows: ["Prepare release"]\n    branches: [main]\n    types: [completed]', text)
        self.assertIn("prepare_run_attempt:\n", text)
        for gate in (
            "github.event.workflow_run.name == 'Prepare release'",
            "github.event.workflow_run.event == 'workflow_dispatch'",
            "github.event.workflow_run.head_branch == 'main'",
            "github.event.workflow_run.repository.full_name == github.repository",
            "github.event.workflow_run.head_repository.full_name == github.repository",
            "github.event.workflow_run.status == 'completed'",
            "github.event.workflow_run.conclusion == 'success'",
            "destination: ${{ steps.load.outputs.destination }}",
        ):
            self.assertIn(gate, jobs["load"])
        for name, job in jobs.items():
            checkouts = list(re.finditer(
                r"(?m)^      - uses: actions/checkout@([^\s#]+)[^\n]*\n"
                r"^        with:[ \t]*(?:#[^\n]*)?\n((?:^          [^\n]*\n)+)", job
            ))
            paths = [".", "trusted"] if name == "site" else ["trusted"]
            self.assertEqual(len(checkouts), len(paths), name)
            if name == "site":
                self.assertEqual(checkouts[0].start(), re.search(r"(?m)^      - ", job).start())
                self.assertRegex(checkouts[0][1], r"\A[0-9a-f]{40}\Z")
                self.assertEqual(checkouts[0][1], checkouts[1][1])
            for checkout, path in zip(checkouts, paths):
                for key, value in (("ref", "${{ github.sha }}"), ("persist-credentials", "false"), ("path", path)):
                    actual = re.findall(
                        rf"(?m)^          {key}:[ \t]*(.*?)(?:[ \t]+#[^\n]*)?[ \t]*$", checkout[2]
                    )
                    self.assertEqual(actual, [value], f"{name} checkout to {path}: {key}")
            self.assertNotIn("github.event.workflow_run.head_sha", job)
            if name != "github":
                self.assertNotIn("RELEASE_PROMOTION_TOKEN", job)
        for name in ("github", "crates", "manifests", "aur", "site"):
            job = jobs[name]
            self.assertIn(f"group: h5v-publication-{name}-", job)
            self.assertIn("cancel-in-progress: false", job)
            self.assertIn("queue: max", job)
            self.assertIn("environment: release", job)
        for name in ("crates", "manifests", "aur", "site"):
            job = jobs[name]
            needs = re.findall(r"(?ms)^    needs:([^\n]*)\n(.*?)(?=^    [\w-]+:|\Z)", job)
            self.assertEqual(len(needs), 1, name)
            flow, block = needs[0]
            lines = [
                line for raw in (flow, *block.splitlines())
                if (line := re.split(r"(?:^|[ \t]+)#", raw, maxsplit=1)[0].strip())
            ]
            if len(lines) == 1 and lines[0].startswith("[") and lines[0].endswith("]"):
                dependencies = lines[0][1:-1].rstrip().removesuffix(",").split(",")
            else:
                self.assertTrue(all(line.startswith("- ") for line in lines), name)
                dependencies = [line[2:] for line in lines]
            self.assertCountEqual([item.strip() for item in dependencies], ["load", "github"], name)
            self.assertIn("always()", job)
            self.assertIn("needs.github.result == 'skipped'", job)
            self.assertIn("needs.load.outputs.promote == 'false'", job)
            self.assertIn(f"needs.load.outputs.destination == '{name}'", job)
            self.assertIn("needs.load.outputs.destination == 'all'", job)
            self.assertNotIn("inputs.destination", job)
            self.assertNotIn("RELEASE_SETTINGS_READ_TOKEN", job)
        self.assertIn("RELEASE_SETTINGS_READ_TOKEN: ${{ secrets.RELEASE_SETTINGS_READ_TOKEN }}", jobs["github"])
        self.assertIn("RELEASE_PROMOTION_TOKEN: ${{ secrets.RELEASE_PROMOTION_TOKEN }}", jobs["github"])
        self.assertNotIn("RELEASE_SETTINGS_READ_TOKEN", jobs["load"])
        self.assertNotIn("administration:", text)
        self.assertNotIn("CARGO_TOKEN", jobs["site"])
        self.assertNotIn("contents: write", jobs["load"])
        self.assertNotIn("contents: write", jobs["crates"])
        self.assertIn("refs/heads/main", jobs["load"])
        self.assertLess(jobs["site"].index("publish_release.py site-inputs"), jobs["site"].index("check_site.sh"))
        deploy = re.search(
            r"(?ms)^        uses: JamesIves/github-pages-deploy-action@[^\n]+\n(.*?)(?=^      - |\Z)",
            jobs["site"],
        )
        self.assertIsNotNone(deploy, "site must deploy with the Pages action")
        self.assertRegex(deploy[1], r"(?m)^          folder: trusted/public$")
        self.assertRegex(
            jobs["site"][:deploy.start()],
            r'(?m)^          python3 trusted/scripts/publish_release\.py site \\\n'
            r'^            --inputs "\$RUNNER_TEMP/release-inputs" --public trusted/public$',
        )


if __name__ == "__main__":
    unittest.main()
