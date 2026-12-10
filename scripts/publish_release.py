#!/usr/bin/env python3
"""Trusted-current-main publisher; frozen archives are data, never helper code.

Publication subcommands are for approved Actions jobs, not local validation.
Recovery never rebuilds application binaries or changes a tag.
GitHub/API errors other than an explicit 404 fail closed.
To reliably promote an older frozen SHA, configure RELEASE_PROMOTION_TOKEN as a
fine-grained PAT for this repository with Contents: write and Workflows: write.
"""

import argparse
import base64
import hashlib
from html.parser import HTMLParser
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
import zipfile


VERSION = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
SHA = r"[0-9a-f]{40}"
DIGEST = r"[0-9a-f]{64}"
TOOLCHAIN = "1.99.0"
MANIFEST = "release-manifest.json"
CHANGELOG = "CHANGELOG.md"
PREPARE_NAME = "Prepare release"
PREPARE_PATH = ".github/workflows/release.yml"
POSITIVE = r"[1-9][0-9]*"
SETTINGS_TOKEN = "RELEASE_SETTINGS_READ_TOKEN"
PROMOTION_TOKEN = "RELEASE_PROMOTION_TOKEN"
DESTINATIONS = ("all", "github", "crates", "manifests", "aur", "site")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"duplicate JSON key: {key}")
        result[key] = value
    return result


def decode(data):
    return json.loads(data, object_pairs_hook=unique_object)


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def command(args, *, cwd=None, env=None):
    env = dict(os.environ if env is None else env)
    for key in (SETTINGS_TOKEN, PROMOTION_TOKEN):
        env.pop(key, None)
    return subprocess.run(args, cwd=cwd, env=env, check=True, capture_output=True).stdout


def api(repo, suffix, *, method="GET", payload=None, missing=False, auth_env=None, pagination=False):
    """Use gh's authenticated API, retaining HTTP status even on gh exit 1."""
    env = {key: value for key, value in os.environ.items()
           if key not in (SETTINGS_TOKEN, PROMOTION_TOKEN)}
    if auth_env == SETTINGS_TOKEN:
        require(suffix == "immutable-releases" and method == "GET" and payload is None and not missing,
                 "settings credential is restricted to the immutable-releases GET")
        token = os.environ.get(auth_env)
        require(token and token.strip(), "RELEASE_SETTINGS_READ_TOKEN is required for promotion")
        env["GH_TOKEN"] = token
    elif auth_env == PROMOTION_TOKEN:
        require(not missing and not pagination and isinstance(payload, dict) and (
            (method == "POST" and suffix == "releases" and payload.get("draft") is True
             and isinstance(payload.get("target_commitish"), str)
             and re.fullmatch(SHA, payload["target_commitish"]))
            or (method == "POST" and suffix == "git/refs"
                and isinstance(payload.get("sha"), str) and re.fullmatch(SHA, payload["sha"])
                and isinstance(payload.get("ref"), str) and re.fullmatch(f"refs/tags/v{VERSION}", payload["ref"]))
            or (method == "PATCH" and re.fullmatch(f"releases/{POSITIVE}", suffix)
                and payload.get("draft") is False)
        ), "promotion credential is restricted to exact-SHA draft creation, tag creation, and final publication")
        token = os.environ.get(auth_env, "").strip()
        if token:
            env["GH_TOKEN"] = token
    else:
        require(auth_env is None, "unknown GitHub API credential")
    args = ["gh", "api", "--include", "--method", method,
            "-H", "Accept: application/vnd.github+json",
            "-H", "X-GitHub-Api-Version: 2022-11-28", f"repos/{repo}/{suffix}"]
    if payload is not None:
        args += ["--input", "-"]
    result = subprocess.run(
        args, input=json.dumps(payload).encode() if payload is not None else None,
        capture_output=True, env=env,
    )
    raw = result.stdout.replace(b"\r\n", b"\n")
    header, separator, body = raw.partition(b"\n\n")
    match = re.match(rb"HTTP/\S+ (\d{3})", header)
    require(separator and match, f"unparseable gh API response: {suffix}")
    status = int(match[1])
    if auth_env == SETTINGS_TOKEN:
        require(result.returncode == 0 and status == 200,
                f"immutable release settings GET requires HTTP 200; received HTTP {status}")
    if auth_env == PROMOTION_TOKEN and (result.returncode != 0 or not 200 <= status < 300):
        hint = ""
        if status in (403, 404):
            hint = ("; check repository rules and RELEASE_PROMOTION_TOKEN permissions"
                    if token else "; check repository rules and token permissions. If GITHUB_TOKEN cannot publish "
                    "the exact frozen SHA, configure RELEASE_PROMOTION_TOKEN (repository-scoped "
                    "Contents: write and Workflows: write)")
        raise ValueError(f"GitHub promotion API {suffix}: HTTP {status}{hint}")
    if status == 404 and missing:
        return None
    require(result.returncode == 0 and 200 <= status < 300,
            f"GitHub API {suffix}: HTTP {status}: {result.stderr.decode(errors='replace')}")
    data = decode(body) if body.strip() else {}
    if pagination:
        # Increment our own fixed repository API URL; never follow header URLs.
        link = re.search(rb"^link:[ \t]*(.*)$", header, re.IGNORECASE | re.MULTILINE)
        return data, bool(link and re.search(rb';\s*rel="next"[ \t]*(?:[,;]|$)', link[1]))
    return data


def require_immutable_settings(repo):
    settings = api(repo, "immutable-releases", auth_env=SETTINGS_TOKEN)
    require(isinstance(settings, dict) and settings.get("enabled") is True,
            "native immutable releases must be enabled before promotion")


def pages(repo, suffix, key=None):
    result = []
    for page in range(1, 1001):
        separator = "&" if "?" in suffix else "?"
        data, more = api(repo, f"{suffix}{separator}per_page=100&page={page}", pagination=True)
        entries = data[key] if key else data
        require(isinstance(entries, list), "invalid paginated response")
        result.extend(entries)
        if not more:
            return result
    raise ValueError("pagination limit exceeded")


def binary(repo, suffix, *, accept="application/octet-stream"):
    return command(["gh", "api", "-H", f"Accept: {accept}",
                    f"repos/{repo}/{suffix}"])


def inventory(version, schema=1):
    binaries = {
        f"h5v-x86_64-unknown-linux-gnu-v{version}.tar.gz",
        f"h5v-aarch64-apple-darwin-v{version}.tar.gz",
        f"h5v-x86_64-pc-windows-msvc-v{version}.zip",
        f"h5v-x86_64-pc-windows-msvc-v{version}.msi",
        f"h5v_{version}_amd64.deb",
    }
    files = binaries | {f"{name}.sha256" for name in binaries} | {
        "release-source.tar.gz", "release-notes.md", "package-manager-assets.tar.gz",
        f"h5v-{version}.crate", f"h5v-macros-{version}.crate",
    }
    return files | {CHANGELOG} if schema == 2 else files


def validate_manifest(data, repo):
    require(isinstance(data, dict) and type(data.get("schema")) is int
            and data["schema"] in (1, 2), "unsupported manifest schema")
    fields = {
        "schema", "repository", "version", "tag", "source_sha", "workflow_sha",
        "prepare_run_id", "prepare_run_attempt", "toolchain", "files",
    }
    if data["schema"] == 2:
        fields |= {"base_tag", "base_sha"}
    require(set(data) == fields, "manifest fields mismatch")
    require(data.get("repository") == repo, "manifest repository mismatch")
    version = data.get("version", "")
    require(isinstance(version, str) and re.fullmatch(VERSION, version),
            "expected stable version")
    require(data.get("tag") == f"v{version}", "manifest tag mismatch")
    if data["schema"] == 2:
        base = data["base_tag"]
        require(isinstance(base, str) and re.fullmatch(f"v{VERSION}", base),
                "invalid stable base tag")
        require(version_tuple(base[1:]) < version_tuple(version), "version must advance frozen base")
    for key in ("source_sha", "workflow_sha") + (("base_sha",) if data["schema"] == 2 else ()):
        require(isinstance(data.get(key), str) and re.fullmatch(SHA, data[key]),
                f"invalid {key}")
    if data["schema"] == 2:
        require(data["base_sha"] != data["source_sha"], "source must advance the frozen base commit")
    for key in ("prepare_run_id", "prepare_run_attempt"):
        require(isinstance(data.get(key), str) and re.fullmatch(POSITIVE, data[key]),
                f"invalid {key}")
    require(data.get("toolchain") == TOOLCHAIN, "toolchain mismatch")
    files = data.get("files")
    require(isinstance(files, dict) and set(files) == inventory(version, data["schema"]),
            "unsafe or incomplete manifest inventory")
    require(all(isinstance(value, str) and re.fullmatch(DIGEST, value)
                for value in files.values()), "invalid file digest")
    return data


def validate_files(root, repo):
    require(root.is_dir() and not root.is_symlink(), "invalid input directory")
    require(all(path.is_file() and not path.is_symlink() for path in root.iterdir()),
            "candidate must contain flat regular files only")
    data = validate_manifest(decode((root / MANIFEST).read_bytes()), repo)
    require({path.name for path in root.iterdir()} == set(data["files"]) | {MANIFEST},
            "candidate directory inventory mismatch")
    for name, digest in data["files"].items():
        require(sha256((root / name).read_bytes()) == digest, f"checksum mismatch: {name}")
        if name.endswith(".sha256"):
            asset = name.removesuffix(".sha256")
            require((root / name).read_text().strip() == f"{data['files'][asset]}  {asset}",
                    f"invalid checksum sidecar: {name}")
    return data


def preparation_identity(repo, run):
    require(run.get("repository", {}).get("full_name") == repo
            and (run.get("head_repository") or {}).get("full_name") == repo,
             "preparation repository mismatch")
    require(run.get("event") == "workflow_dispatch" and run.get("head_branch") == "main"
            and run.get("status") == "completed" and run.get("conclusion") == "success",
            "preparation must be a successful manual run on main")
    require(run.get("path") in (PREPARE_PATH, f"{PREPARE_PATH}@main", f"{PREPARE_PATH}@refs/heads/main")
            and run.get("name") == PREPARE_NAME
            and type(run.get("workflow_id")) is int and run["workflow_id"] > 0,
             "unexpected preparation workflow")
    require(all(type(run.get(key)) is int and run[key] > 0 for key in ("id", "run_attempt")),
            "invalid preparation run/attempt")
    source = run.get("head_sha")
    require(isinstance(source, str) and re.fullmatch(SHA, source), "invalid preparation SHA")
    return {"prepare_run_id": str(run["id"]), "prepare_run_attempt": str(run["run_attempt"]),
            "workflow_sha": source, "source_sha": source}


def completion_identity(repo, event):
    require(event.get("action") == "completed" and event.get("repository", {}).get("full_name") == repo,
            "unexpected workflow_run completion event")
    run, workflow = event["workflow_run"], event["workflow"]
    identity = preparation_identity(repo, run)
    require(workflow.get("id") == run["workflow_id"] and workflow.get("path") == PREPARE_PATH
            and workflow.get("name") == PREPARE_NAME, "unexpected completion workflow")
    return identity, run["workflow_id"]


def trusted_run(repo, run_id, attempt, dispatch_sha, expected=None, workflow_id=None):
    require(re.fullmatch(POSITIVE, run_id) and re.fullmatch(POSITIVE, attempt),
            "invalid preparation run ID or attempt")
    run = api(repo, f"actions/runs/{run_id}/attempts/{attempt}")
    identity = preparation_identity(repo, run)
    require(identity["prepare_run_id"] == run_id and identity["prepare_run_attempt"] == attempt,
            "preparation run/attempt mismatch")
    if expected is not None:
        require(all(expected[key] == value for key, value in identity.items()),
                "source/workflow SHA differs from the exact preparation attempt")
    require(workflow_id is None or run["workflow_id"] == workflow_id, "completion workflow ID mismatch")
    workflow = api(repo, f"actions/workflows/{run['workflow_id']}")
    require(workflow.get("id") == run["workflow_id"] and workflow.get("path") == PREPARE_PATH
            and workflow.get("name") == PREPARE_NAME, "unexpected preparation workflow")
    comparison = api(repo, f"compare/{identity['workflow_sha']}...{dispatch_sha}")
    require(comparison.get("status") in ("ahead", "identical"),
             "preparation SHA is not an ancestor of trusted dispatch main")
    return identity


def trusted_preparation(repo, data, dispatch_sha):
    trusted_run(repo, data["prepare_run_id"], data["prepare_run_attempt"], dispatch_sha, expected=data)


def candidate_artifact(repo, run_id, attempt, source_sha, *, durable=False):
    name = f"release-candidate-{run_id}-{attempt}"
    matches = [entry for entry in pages(repo, f"actions/runs/{run_id}/artifacts", "artifacts")
               if entry["name"] == name]
    if not matches and durable:
        return None
    require(len(matches) == 1, "candidate artifact absent or ambiguous")
    artifact = matches[0]
    require(type(artifact.get("id")) is int and artifact["id"] > 0,
            "invalid candidate artifact ID")
    provenance = artifact.get("workflow_run", {})
    require(str(provenance.get("id")) == run_id
            and provenance.get("head_sha") == source_sha
            and provenance.get("head_branch") == "main", "artifact provenance mismatch")
    if artifact.get("expired"):
        require(durable, "candidate artifact expired")
        return None
    return artifact


def artifact_payload(repo, artifact):
    payload = binary(repo, f"actions/artifacts/{artifact['id']}/zip", accept="application/json")
    if artifact.get("digest") is not None:
        require(artifact["digest"] == f"sha256:{sha256(payload)}",
                "artifact download digest mismatch")
    return payload


def safe_extract(archive, destination):
    """No links/devices/traversal/duplicates; preserve executable source modes."""
    destination.mkdir(parents=True, exist_ok=False)
    with tarfile.open(archive, "r:gz") as bundle:
        members = bundle.getmembers()
        seen = set()
        for member in members:
            path = PurePosixPath(member.name)
            require(not path.is_absolute() and ".." not in path.parts
                    and "\\" not in member.name and "\0" not in member.name and ":" not in member.name
                    and all(part != ".git" for part in path.parts),
                    f"unsafe tar path: {member.name}")
            require(path.parts and (member.isdir() or member.isfile()),
                    f"unsafe tar member: {member.name}")
            require(str(path) not in seen, f"duplicate tar member: {member.name}")
            seen.add(str(path))
        bundle.extractall(destination, members=members, filter="data")


def extract_candidate_zip(payload, destination):
    destination.mkdir(parents=True, exist_ok=False)
    with zipfile.ZipFile(io.BytesIO(payload)) as archive:
        seen = set()
        for entry in archive.infolist():
            name = entry.filename
            require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", name)
                    and name not in seen and not entry.is_dir()
                    and (entry.external_attr >> 16) & 0o170000 in (0, 0o100000),
                    f"unsafe candidate zip member: {name}")
            seen.add(name)
            (destination / name).write_bytes(archive.read(entry))


def release(repo, tag):
    return api(repo, f"releases/tags/{tag}", missing=True)


def require_published_immutable(selected):
    require(isinstance(selected, dict) and selected.get("draft") is False
            and selected.get("prerelease") is False and selected.get("immutable") is True,
            "recovery requires a published stable release with immutable: true")


def published_guard(repo, data):
    selected = release(repo, data["tag"])
    require_published_immutable(selected)
    require(tag_sha(repo, data["tag"]) == data["source_sha"], "published tag changed")
    return selected


def release_assets(repo, release_id):
    assets = pages(repo, f"releases/{release_id}/assets")
    names = [asset["name"] for asset in assets]
    require(len(names) == len(set(names)), "ambiguous release asset names")
    return {asset["name"]: asset for asset in assets}


def tag_sha(repo, tag):
    ref = api(repo, f"git/ref/tags/{tag}", missing=True)
    if ref is None:
        return None
    obj = ref["object"]
    for _ in range(10):
        if obj["type"] == "commit":
            require(re.fullmatch(SHA, obj["sha"]), "invalid tag commit")
            return obj["sha"]
        require(obj["type"] == "tag", "tag does not point to commit")
        obj = api(repo, f"git/tags/{obj['sha']}")["object"]
    raise ValueError("tag nesting exceeded")


def load(repo, destination, prepare_run_id, release_tag, output, dispatch_sha, *,
         prepare_run_attempt="", completion=None):
    if completion is not None:
        require(destination == "all" and not (prepare_run_id or prepare_run_attempt or release_tag),
                "automatic publication has no selectors and uses destination all")
        identity, workflow_id = completion_identity(repo, completion)
        prepare_run_id, prepare_run_attempt = identity["prepare_run_id"], identity["prepare_run_attempt"]
    else:
        identity, workflow_id = None, None
        require(not prepare_run_attempt or prepare_run_id, "prepare_run_attempt requires prepare_run_id")
    require(bool(prepare_run_id) != bool(release_tag),
             "select exactly one prepare_run_id or release_tag")
    if prepare_run_id:
        require(destination in ("all", "github"),
                "destination-only recovery requires release_tag")
        require(re.fullmatch(POSITIVE, prepare_run_id), "invalid preparation run ID")
        attempt = prepare_run_attempt or str(api(repo, f"actions/runs/{prepare_run_id}")["run_attempt"])
        # Authenticate the run before downloading any candidate bytes.
        identity = trusted_run(repo, prepare_run_id, attempt, dispatch_sha,
                               expected=identity, workflow_id=workflow_id)
        artifact = candidate_artifact(repo, prepare_run_id, attempt, identity["source_sha"])
        payload = artifact_payload(repo, artifact)
        extract_candidate_zip(payload, output)
        data = validate_files(output, repo)
        for key, value in identity.items():
            require(data[key] == value, f"candidate {key} mismatch")
    else:
        require(re.fullmatch(f"v{VERSION}", release_tag), "invalid release_tag")
        selected = release(repo, release_tag)
        require_published_immutable(selected)
        assets = release_assets(repo, selected["id"])
        require(MANIFEST in assets, "release has no durable manifest")
        raw = binary(repo, f"releases/assets/{assets[MANIFEST]['id']}")
        data = validate_manifest(decode(raw), repo)
        require(data["tag"] == release_tag, "durable manifest tag mismatch")
        trusted_preparation(repo, data, dispatch_sha)
        require(tag_sha(repo, release_tag) == data["source_sha"], "release tag source mismatch")
        required = set(data["files"]) | {MANIFEST}
        require(required <= assets.keys() and (data["schema"] == 1 or required == assets.keys()),
                "durable release asset inventory mismatch")
        # While the immutable Actions artifact exists, bind durable manifest
        # bytes back to it too. Expiration/deletion of the artifact is expected;
        # native release immutability plus successful original run identity
        # authenticate durable bytes after the Actions artifact expires.
        artifact = candidate_artifact(repo, data["prepare_run_id"], data["prepare_run_attempt"],
                                      data["source_sha"], durable=True)
        if artifact is not None:
            with zipfile.ZipFile(io.BytesIO(artifact_payload(repo, artifact))) as archive:
                names = archive.namelist()
                require(len(names) == len(set(names)) and set(names) == set(data["files"]) | {MANIFEST},
                        "original candidate inventory mismatch")
                require(archive.read(MANIFEST) == raw, "durable manifest differs from original candidate")
        output.mkdir(parents=True, exist_ok=False)
        (output / MANIFEST).write_bytes(raw)
        for name in data["files"]:
            (output / name).write_bytes(binary(repo, f"releases/assets/{assets[name]['id']}"))
        validate_files(output, repo)
    return data


def highest_published(entries):
    releases = [item for item in entries
                if item["draft"] is False and item["prerelease"] is False
                and re.fullmatch(f"v{VERSION}", item["tag_name"])]
    require(releases, "no published stable release")
    return max(releases, key=lambda item: version_tuple(item["tag_name"][1:]))


def latest_guard(repo, data):
    selected = highest_published(pages(repo, "releases"))
    require(selected["tag_name"] == data["tag"], "refusing downgrade/non-latest stable release")
    published_guard(repo, data)


def version_tuple(version):
    require(isinstance(version, str) and re.fullmatch(VERSION, version), "invalid stable version")
    return tuple(map(int, version.split(".")))


def check_promotion_base(repo, data, entries, draft):
    baseline = highest_published(entries)["tag_name"]
    require(version_tuple(baseline[1:]) < version_tuple(data["version"]),
            "refusing GitHub release downgrade")
    if data["schema"] == 2:
        require(baseline == data["base_tag"] and tag_sha(repo, baseline) == data["base_sha"],
                "highest published stable release differs from frozen base")
        comparison = api(repo, f"compare/{data['base_sha']}...{data['source_sha']}")
        require(comparison.get("status") == "ahead",
                "candidate source must descend from the frozen base")

    def ahead(tag):
        return re.fullmatch(f"v{VERSION}", tag) and version_tuple(tag[1:]) > version_tuple(baseline[1:])

    refs = {item["ref"].removeprefix("refs/tags/")
            for item in pages(repo, "git/matching-refs/tags/v")}
    pending = {tag for tag in refs if ahead(tag)}
    pending |= {item["tag_name"] for item in entries if ahead(item["tag_name"])}
    if draft is not None:
        pending.discard(data["tag"])
    require(not pending, f"unpublished stable refs or releases must be resolved: {', '.join(sorted(pending))}")


def verify_assets(repo, assets, expected, *, complete, allow_unrelated=False):
    require(allow_unrelated or assets.keys() <= expected.keys(), "unexpected release asset inventory")
    if complete:
        require(expected.keys() <= assets.keys(), "incomplete release asset inventory")
    for name in expected:
        if name not in assets:
            continue
        asset = assets[name]
        require(asset.get("state") != "starter", f"unfinished release asset: {name}")
        require(sha256(binary(repo, f"releases/assets/{asset['id']}")) == expected[name],
                f"release asset checksum conflict: {name}")


def empty_starter(asset):
    return asset.get("state") == "starter" and type(asset.get("size")) is int and asset["size"] == 0


def verify_draft(selected, data, claim):
    require(selected.get("tag_name") == data["tag"] and selected.get("draft") is True
            and selected.get("prerelease") is False and selected.get("immutable") is not True,
            "incompatible release draft")
    require(type(selected.get("id")) is int and selected["id"] > 0, "invalid release draft ID")
    if data["schema"] == 2:
        require(selected.get("body") == claim and selected.get("target_commitish") == data["source_sha"],
                "conflicting release draft manifest claim or target")


def promote(repo, root, data, *, published_only=False):
    tag = data["tag"]
    expected = dict(data["files"], **{MANIFEST: sha256((root / MANIFEST).read_bytes())})
    tagged = release(repo, tag)
    if tagged is not None and tagged.get("draft") is not True:
        require_published_immutable(tagged)
        require(tag_sha(repo, tag) == data["source_sha"], "published tag source mismatch")
        verify_assets(repo, release_assets(repo, tagged["id"]), expected, complete=True,
                      allow_unrelated=data["schema"] == 1)
        return
    require(not published_only, "release-tag recovery requires an existing published immutable release")
    require_immutable_settings(repo)
    notes = (root / "release-notes.md").read_text()
    claim = f"<!-- h5v-release-manifest-sha256: {expected[MANIFEST]} -->"

    # The tag lookup can miss a draft before its tag ref exists. List all
    # releases as an authenticated writer so these claims cannot be bypassed.
    entries = pages(repo, "releases")
    matches = [item for item in entries if item["tag_name"] == tag]
    require(len(matches) <= 1, "ambiguous release draft")
    selected = matches[0] if matches else None
    require(tagged is None or (selected is not None and tagged["id"] == selected["id"]),
            "release draft lookup disagrees with release list")
    existing = tag_sha(repo, tag)
    require(existing in (None, data["source_sha"]), "existing tag points to different source")
    require(existing is None or selected is not None, "orphan release tag has no matching draft claim")
    check_promotion_base(repo, data, entries, selected)

    if selected is None:
        require(data["schema"] == 2, "cannot start a new promotion from schema 1")
        # A digest tied to these exact manifest bytes is the first durable
        # write. In particular, a same-source tag is not evidence of ownership.
        selected = api(repo, "releases", method="POST", auth_env=PROMOTION_TOKEN, payload={
            "tag_name": tag, "target_commitish": data["source_sha"],
            "name": f"Release {tag}", "draft": True, "prerelease": False, "body": claim,
        })
    verify_draft(selected, data, claim)
    assets = release_assets(repo, selected["id"])
    starters = {name: asset for name, asset in assets.items() if name in expected and empty_starter(asset)}
    uploaded = {name: asset for name, asset in assets.items() if name not in starters}
    if data["schema"] == 1:
        require(existing == data["source_sha"], "legacy draft requires its original source tag")
        require(MANIFEST in uploaded, "legacy draft requires its original uploaded manifest")
        require(sha256(binary(repo, f"releases/assets/{uploaded[MANIFEST]['id']}")) == expected[MANIFEST],
                "legacy draft manifest digest differs from original candidate")
    verify_assets(repo, uploaded, expected, complete=False)
    # An upload 502 can leave an empty placeholder. Never remove a
    # finished asset, or anything outside the currently claimed draft.
    for name, asset in starters.items():
        current = api(repo, f"releases/{selected['id']}")
        verify_draft(current, data, claim)
        require(current["id"] == selected["id"], "release draft identity changed")
        asset_id = asset.get("id")
        require(type(asset_id) is int and asset_id > 0, "invalid starter asset ID")
        endpoint = f"releases/assets/{asset_id}"
        current_asset = api(repo, endpoint)
        require(current_asset.get("id") == asset_id and current_asset.get("name") == name
                and empty_starter(current_asset), f"release starter asset changed: {name}")
        api(repo, endpoint, method="DELETE")

    if existing is None:
        api(repo, "git/refs", method="POST",
            payload={"ref": f"refs/tags/{tag}", "sha": data["source_sha"]}, auth_env=PROMOTION_TOKEN)
    require(tag_sha(repo, tag) == data["source_sha"], "tag source mismatch")
    for name in expected:
        if name not in uploaded:
            command(["gh", "release", "upload", tag, str(root / name), "--repo", repo])
    verify_assets(repo, release_assets(repo, selected["id"]), expected, complete=True)
    require(tag_sha(repo, tag) == data["source_sha"], "tag changed during promotion")
    # Disallow a stale/latest race before replacing the temporary claim.
    entries = pages(repo, "releases")
    matches = [item for item in entries if item["tag_name"] == tag]
    require(len(matches) == 1 and matches[0]["id"] == selected["id"], "release draft identity changed")
    verify_draft(matches[0], data, claim)
    check_promotion_base(repo, data, entries, selected)
    require_immutable_settings(repo)
    api(repo, f"releases/{selected['id']}", method="PATCH",
        payload={"draft": False, "make_latest": "true", "body": notes}, auth_env=PROMOTION_TOKEN)
    published = published_guard(repo, data)
    require(published["id"] == selected["id"] and published.get("body") == notes,
            "published release identity or notes changed")


def registry_checksum(crate, version):
    request = urllib.request.Request(
        f"https://crates.io/api/v1/crates/{crate}/{version}",
        headers={"User-Agent": "h5v-trusted-release-publisher/1"},
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            data = decode(response.read())
    except urllib.error.HTTPError as error:
        if error.code == 404:
            error.close()
            return None
        error.close()
        raise
    checksum = data.get("version", {}).get("checksum")
    require(isinstance(checksum, str) and re.fullmatch(DIGEST, checksum),
            "registry returned invalid checksum")
    return checksum


def registry_matches(crate, version, expected):
    checksum = registry_checksum(crate, version)
    require(checksum is None or checksum == expected, f"registry checksum conflict: {crate}")
    return checksum is not None


def wait_registry(crate, version, expected):
    for attempt in range(12):
        if registry_matches(crate, version, expected):
            return
        if attempt != 11:
            time.sleep(5)
    raise ValueError(f"registry visibility timeout: {crate}; retry this release, not a new version")


def publish_crates(repo, root, data, work):
    published_guard(repo, data)
    source = work / "source"
    safe_extract(root / "release-source.tar.gz", source)
    require(not any(parent.joinpath(".git").exists() for parent in (source, *source.parents)),
            "publication source must be outside any Git checkout")
    version = data["version"]
    for path, name in ((source / "Cargo.toml", "h5v"), (source / "macros/Cargo.toml", "h5v-macros")):
        package = tomllib.loads(path.read_text())["package"]
        require(package["name"] == name and package["version"] == version, "source version mismatch")
    target = work / "target"
    env = {key: value for key, value in os.environ.items()
           if key not in (
               "CARGO_TOKEN", "CARGO_REGISTRY_TOKEN", "CARGO_REGISTRIES_CRATES_IO_TOKEN",
               "CARGO_REGISTRY_CREDENTIAL_PROVIDER", "CARGO_REGISTRIES_CRATES_IO_CREDENTIAL_PROVIDER",
                "H5V_CARGO_APPROVAL", "GH_TOKEN", "GITHUB_TOKEN", SETTINGS_TOKEN, PROMOTION_TOKEN,
           )}
    env.update(H5V_RELEASE_VERSION=version, RUSTUP_TOOLCHAIN=TOOLCHAIN,
               CARGO_TARGET_DIR=str(target))
    # Must reproduce BOTH archives before inspecting registry or making any write.
    command(["cargo", "package", "--workspace", "--allow-dirty", "--locked"], cwd=source, env=env)

    def compare(crate, directory):
        name = f"{crate}-{version}.crate"
        require(sha256((directory / "package" / name).read_bytes()) == data["files"][name],
                f"Cargo repackaging checksum conflict: {name}")
        return data["files"][name]

    expected = {crate: compare(crate, target) for crate in ("h5v-macros", "h5v")}
    present = {crate: registry_matches(crate, version, digest) for crate, digest in expected.items()}
    # Only trusted current-main code and validated approval data are copied
    # here. Neither is loaded from the application source archive.
    provider = work / "cargo-release-credential"
    require(provider.is_absolute() and not any(char.isspace() for char in str(provider)),
            "credential-provider executable path must be absolute without whitespace")
    shutil.copyfile(Path(__file__).with_name("cargo_release_credential.py"), provider)
    provider.chmod(0o755)
    approval = work / "approved-release.json"
    approval.write_text(json.dumps(data))
    approval.chmod(0o600)
    for crate in ("h5v-macros", "h5v"):
        if present[crate]:
            continue
        # This is a fresh, per-package normalized archive, AFTER macros is
        # visible. publish --dry-run writes elsewhere and requests no credentials;
        # it cannot prove the actual subsequent upload's identity.
        normalized = work / f"normalized-{crate}"
        command(["cargo", "package", "-p", crate, "--locked", "--allow-dirty",
                 "--no-verify", "--target-dir", str(normalized)], cwd=source, env=env)
        compare(crate, normalized)
        args = ["cargo", "publish", "-p", crate, "--allow-dirty", "--locked",
                "--registry", "crates-io"]
        # crates-io uses [registry].credential-provider, not the
        # registries.crates-io setting. This singleton overrides global providers;
        # there is no cargo:token fallback or --token bypass.
        publish_env = dict(
            env, CARGO_TOKEN=os.environ["CARGO_TOKEN"],
            H5V_CARGO_APPROVAL=str(approval),
            CARGO_REGISTRY_CREDENTIAL_PROVIDER=str(provider),
        )
        try:
            command(args, cwd=source, env=publish_env)
        except subprocess.CalledProcessError:
            # A lost upload response is recoverable only after an exact GET
            # match. Preserve command failures while absent, and propagate API
            # errors/checksum conflicts rather than mistaking them for absence.
            if not registry_matches(crate, version, expected[crate]):
                raise
        wait_registry(crate, version, expected[crate])


def assignment(text, pattern, label):
    values = re.findall(pattern, text, re.MULTILINE)
    require(len(values) == 1, f"ambiguous/missing {label}")
    version_tuple(values[0])
    return values[0]


def formula_version(text):
    return assignment(text, rf'^\s*version "({VERSION})"\s*$', "formula version")


def pkgbuild_version(text):
    # Never execute/source PKGBUILD, including for version inspection.
    return assignment(text, rf"^pkgver=({VERSION})$", "PKGBUILD version")


def package_bundle(root, data, destination):
    safe_extract(root / "package-manager-assets.tar.gz", destination)
    required = {"homebrew/h5v.rb", "scoop/h5v.json", "aur/PKGBUILD", "aur/.SRCINFO"}
    files = {str(path.relative_to(destination)) for path in destination.rglob("*") if path.is_file()}
    require(required <= files and any(name.startswith("winget/") for name in files),
            "incomplete package-manager bundle")
    require(all(PurePosixPath(name).parts[0] in ("homebrew", "scoop", "winget", "aur")
                for name in files), "unexpected package-manager bundle path")
    version = data["version"]
    require(formula_version((destination / "homebrew/h5v.rb").read_text()) == version
            and decode((destination / "scoop/h5v.json").read_bytes())["version"] == version
            and pkgbuild_version((destination / "aur/PKGBUILD").read_text()) == version
            and assignment((destination / "aur/.SRCINFO").read_text(),
                           rf"^\s*pkgver = ({VERSION})\s*$", ".SRCINFO version") == version,
            "package-manager bundle version mismatch")
    return destination


def replacement_allowed(old_version, new_version, equal):
    require(version_tuple(old_version) <= version_tuple(new_version), "refusing metadata downgrade")
    require(old_version != new_version or equal, "same-version metadata differs; explicit repair required")


def publish_manifests(repo, root, data, work):
    latest_guard(repo, data)
    bundle = package_bundle(root, data, work / "bundle")
    head = api(repo, "git/ref/heads/main")["object"]["sha"]
    tree = api(repo, f"git/commits/{head}")["tree"]["sha"]
    updates = []
    for source, target, parse in (
        ("homebrew/h5v.rb", "Formula/h5v.rb", lambda raw: formula_version(raw.decode())),
        ("scoop/h5v.json", "bucket/h5v.json", lambda raw: decode(raw)["version"]),
    ):
        new = (bundle / source).read_bytes()
        old = api(repo, f"contents/{target}?ref={head}", missing=True)
        if old is not None:
            raw = base64.b64decode(old["content"])
            replacement_allowed(parse(raw), data["version"], raw == new)
            if raw == new:
                continue
        updates.append({"path": target, "mode": "100644", "type": "blob",
                        "sha": api(repo, "git/blobs", method="POST", payload={
                            "content": base64.b64encode(new).decode(), "encoding": "base64"})["sha"]})
    if not updates:
        return
    new_tree = api(repo, "git/trees", method="POST", payload={"base_tree": tree, "tree": updates})["sha"]
    commit = api(repo, "git/commits", method="POST", payload={
        "message": f"chore: update package manifests for {data['tag']}",
        "tree": new_tree, "parents": [head],
    })["sha"]
    latest_guard(repo, data)
    # A concurrently advanced main is not an ancestor of this sibling commit:
    # non-force update rejects it; fresh dispatch safely retries from latest main.
    api(repo, "git/refs/heads/main", method="PATCH", payload={"sha": commit, "force": False})


def publish_aur(repo, root, data, work):
    latest_guard(repo, data)
    bundle = package_bundle(root, data, work / "bundle")
    key, hosts = os.environ["AUR_SSH_PRIVATE_KEY"], os.environ["AUR_KNOWN_HOSTS"]
    require(key.strip() and hosts.strip(), "AUR key and independently pinned known_hosts required")
    key_path, host_path = work / "aur-key", work / "known_hosts"
    key_path.write_text(key + "\n")
    key_path.chmod(0o600)
    host_path.write_text(hosts + "\n")
    env = dict(os.environ, GIT_SSH_COMMAND=(
        f"ssh -i {shlex.quote(str(key_path))} -o IdentitiesOnly=yes "
        f"-o StrictHostKeyChecking=yes -o UserKnownHostsFile={shlex.quote(str(host_path))}"
    ))
    checkout = work / "aur"
    command(["git", "clone", "ssh://aur@aur.archlinux.org/h5v-bin.git", str(checkout)], env=env)
    old = (checkout / "PKGBUILD").read_text() if (checkout / "PKGBUILD").exists() else None
    equal = all((checkout / name).is_file() and (checkout / name).read_bytes() ==
                (bundle / "aur" / name).read_bytes() for name in ("PKGBUILD", ".SRCINFO"))
    if old is not None:
        replacement_allowed(pkgbuild_version(old), data["version"], equal)
    if equal:
        return
    for name in ("PKGBUILD", ".SRCINFO"):
        shutil.copyfile(bundle / "aur" / name, checkout / name)
    command(["git", "add", "--", "PKGBUILD", ".SRCINFO"], cwd=checkout, env=env)
    command(["git", "-c", "user.name=github-actions[bot]",
             "-c", "user.email=github-actions[bot]@users.noreply.github.com",
             "commit", "-m", f"Update h5v-bin to {data['tag']}"], cwd=checkout, env=env)
    latest_guard(repo, data)
    command(["git", "push", "origin", "HEAD"], cwd=checkout, env=env)


class DownloadLinks(HTMLParser):
    def __init__(self):
        super().__init__()
        self.in_table = False
        self.tables = 0
        self.links = []
        self.install_depth = 0
        self.install_tags = []
        self.install_links = []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == "div":
            if self.install_depth:
                self.install_depth += 1
            elif "artifacts" in attrs.get("class", "").split():
                self.install_depth = 1
                self.install_tags.append(attrs.get("data-tag"))
        if tag == "table" and "artifacts-table" in attrs.get("class", "").split():
            self.in_table = True
            self.tables += 1
        if self.in_table and tag == "a":
            self.links.append(attrs.get("href", ""))
        if self.install_depth and tag == "a":
            link = attrs.get("href", "")
            if "/releases/download/" in link or "/releases/tag/" in link:
                self.install_links.append(link)

    def handle_endtag(self, tag):
        if tag == "table":
            self.in_table = False
        if tag == "div" and self.install_depth:
            self.install_depth -= 1


def stage_site_changelog(repo, root, data, checkout):
    latest_guard(repo, data)
    # Legacy immutable releases did not freeze a changelog. Preserve the
    # historical trusted-checkout behavior for those releases only.
    if data["schema"] == 2:
        changelog = (root / CHANGELOG).read_bytes()
        require(sha256(changelog) == data["files"][CHANGELOG], "frozen changelog checksum mismatch")
        target = checkout / CHANGELOG
        require(not target.is_symlink(), "trusted checkout changelog path is a symlink")
        target.write_bytes(changelog)


def check_site(repo, data, public):
    # Postpromotion integration gate: Oranda's real generated downloads table,
    # not all historical changelog/doc links. Prepromotion can only check structure.
    latest_guard(repo, data)
    selected = api(repo, "releases/latest")
    require(selected["tag_name"] == data["tag"],
            "GitHub/Oranda latest selection differs from selected release")
    parser = DownloadLinks()
    parser.feed((public / "artifacts/index.html").read_text())
    expected = {f"https://github.com/{repo}/releases/download/{data['tag']}/{name}"
                for name in inventory(data["version"])
                if name.endswith((".tar.gz", ".zip", ".msi", ".deb"))
                and name.startswith("h5v")}
    require(parser.tables == 1 and set(parser.links) == expected,
            "generated current downloads do not exactly reference selected release")
    home = DownloadLinks()
    home.feed((public / "index.html").read_text())
    allowed = expected | {f"https://github.com/{repo}/releases/tag/{data['tag']}"}
    require(home.install_tags == [data["tag"]]
            and expected <= set(home.install_links) <= allowed,
            "generated home installation version/links differ from selected release")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("load", "github", "crates", "manifests", "aur", "site-inputs", "site"))
    parser.add_argument("--inputs", type=Path, required=True)
    parser.add_argument("--prepare-run-id", default="")
    parser.add_argument("--prepare-run-attempt", default="")
    parser.add_argument("--release-tag", default="")
    parser.add_argument("--destination", choices=DESTINATIONS, default="all")
    parser.add_argument("--public", type=Path, default=Path("public"))
    args = parser.parse_args()
    try:
        event = os.environ.get("GITHUB_EVENT_NAME")
        require(os.environ.get("GITHUB_REF") == "refs/heads/main"
                and event in ("workflow_dispatch", "workflow_run"),
                "publisher requires a trusted main dispatch or completion event on refs/heads/main")
        repo, dispatch_sha = os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"]
        require(re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo)
                and re.fullmatch(SHA, dispatch_sha), "invalid dispatch identity")
        root = args.inputs.absolute()
        completion = (decode(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
                      if event == "workflow_run" else None)
        require(event != "workflow_run" or isinstance(completion, dict), "invalid completion event payload")
        if args.command == "load":
            data = load(repo, args.destination, args.prepare_run_id, args.release_tag, root, dispatch_sha,
                        prepare_run_attempt=args.prepare_run_attempt, completion=completion)
            if os.environ.get("GITHUB_OUTPUT"):
                with open(os.environ["GITHUB_OUTPUT"], "a") as output:
                    for key in ("version", "tag", "source_sha", "workflow_sha", "prepare_run_id",
                                "prepare_run_attempt"):
                        output.write(f"{key}={data[key]}\n")
                    output.write(f"destination={args.destination}\n")
                    output.write(f"promote={'true' if args.destination in ('all', 'github') else 'false'}\n")
        else:
            identity, workflow_id = completion_identity(repo, completion) if completion is not None else (None, None)
            data = validate_files(root, repo)
            if identity is not None:
                require(all(data[key] == value for key, value in identity.items()),
                        "validated inputs differ from exact completion attempt")
            trusted_run(repo, data["prepare_run_id"], data["prepare_run_attempt"], dispatch_sha,
                        expected=data, workflow_id=workflow_id)
            if args.command == "github":
                require(not args.release_tag or (completion is None and args.release_tag == data["tag"]),
                        "release-tag recovery selector mismatch")
                promote(repo, root, data, published_only=bool(args.release_tag))
            elif args.command == "site-inputs":
                stage_site_changelog(repo, root, data, Path(__file__).resolve().parents[1])
            elif args.command == "site":
                check_site(repo, data, args.public)
            else:
                # RUNNER_TEMP is outside the trusted checkout. Never stage
                # publication sources under the checked-out repository.
                with tempfile.TemporaryDirectory(prefix="h5v-publish-", dir=os.environ.get("RUNNER_TEMP")) as directory:
                    work = Path(directory).resolve()
                    {"crates": publish_crates, "manifests": publish_manifests,
                     "aur": publish_aur}[args.command](repo, root, data, work)
    except (ValueError, OSError, KeyError, TypeError, AttributeError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"publish_release: {error}\n")


if __name__ == "__main__":
    main()
