#!/usr/bin/env python3
"""Read-only release preparation: freeze source, package binaries, assemble candidate."""

import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile


TOOLCHAIN = "1.99.0"
TARGETS = {
    "x86_64-unknown-linux-gnu": ("tar.gz", "h5v"),
    "aarch64-apple-darwin": ("tar.gz", "h5v"),
    "x86_64-pc-windows-msvc": ("zip", "h5v.exe"),
}
VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
STABLE_TAG = re.compile(f"^v{VERSION.pattern}$")
SHA = re.compile(r"[0-9a-f]{40}")
REPOSITORY = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def version_ok(version):
    require(isinstance(version, str) and VERSION.fullmatch(version), "expected stable X.Y.Z")


def version_tuple(version):
    version_ok(version)
    return tuple(map(int, version.split(".")))


def base_ok(version, base_tag, base_sha, source_sha):
    require(isinstance(base_tag, str) and STABLE_TAG.fullmatch(base_tag), "expected stable base tag")
    require(isinstance(base_sha, str) and SHA.fullmatch(base_sha), "expected full base commit SHA")
    require(base_sha != source_sha, "source must advance the base commit")
    require(version_tuple(version) > version_tuple(base_tag[1:]), "version must advance the stable base")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sidecar(path):
    path.with_name(path.name + ".sha256").write_text(
        f"{digest(path)}  {path.name}\n", encoding="utf-8"
    )


def verify_sidecar(path):
    expected = f"{digest(path)}  {path.name}"
    require(
        path.with_name(path.name + ".sha256").read_text(encoding="utf-8").strip() == expected,
        f"checksum sidecar mismatch: {path.name}",
    )


def safe_name(name):
    path = PurePosixPath(name)
    require(
        name and "\\" not in name and not path.is_absolute()
        and all(part not in ("", ".", "..") for part in name.rstrip("/").split("/"))
        and ":" not in name,
        f"unsafe archive path: {name}",
    )
    return path


def tar_members(archive):
    members = archive.getmembers()
    seen = set()
    for member in members:
        safe_name(member.name)
        require(member.name not in seen, f"duplicate archive member: {member.name}")
        seen.add(member.name)
        require(member.isfile() or member.isdir(), f"unsupported archive member: {member.name}")
    return members


def unpack(archive_path, destination):
    require(not destination.exists(), f"destination already exists: {destination}")
    with tarfile.open(archive_path) as archive:
        members = tar_members(archive)
        destination.mkdir(parents=True)
        # Links and special files were rejected above; retain executable bits.
        archive.extractall(destination, members=members, filter="data")


def write_tar(root, output, *, mtime=0):
    with output.open("wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w") as archive:
                for path in sorted(root.rglob("*")):
                    require(not path.is_symlink(), f"source contains symlink: {path}")
                    require(path.is_dir() or path.is_file(), f"unsupported source file: {path}")
                    name = path.relative_to(root).as_posix()
                    safe_name(name)
                    info = archive.gettarinfo(str(path), arcname=name)
                    info.uid = info.gid = 0
                    info.uname = info.gname = ""
                    info.mtime = mtime
                    if path.is_file():
                        with path.open("rb") as data:
                            archive.addfile(info, data)
                    else:
                        archive.addfile(info)


def source_contents(archive_path, version):
    with tarfile.open(archive_path) as archive:
        members = tar_members(archive)
        for member in members:
            parts = PurePosixPath(member.name).parts
            require(
                not any(part in (".git", "target", ".env", "id_rsa", "id_ed25519") for part in parts),
                f"forbidden source member: {member.name}",
            )
        def document(name):
            data = archive.extractfile(name)
            require(data is not None, f"missing source file: {name}")
            return tomllib.loads(data.read().decode())
        manifest = document("Cargo.toml")
        macros = document("macros/Cargo.toml")
        lock = document("Cargo.lock")
        require(manifest["package"]["name"] == "h5v", "wrong source package")
        require(macros["package"]["name"] == "h5v-macros", "wrong macros package")
        require(
            manifest["package"]["version"] == macros["package"]["version"] == version
            and manifest["dependencies"]["macros"]["version"] == version,
            "source version mismatch",
        )
        for name in ("h5v", "h5v-macros"):
            matches = [p for p in lock["package"] if p["name"] == name and "source" not in p]
            require(len(matches) == 1 and matches[0]["version"] == version, "lock version mismatch")


def git_read(repo, *args):
    return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()


def published_base(repository):
    require(REPOSITORY.fullmatch(repository), "bad repository")
    pages = json.loads(subprocess.check_output(
        ["gh", "api", "--method", "GET", "--paginate", "--slurp",
         f"repos/{repository}/releases?per_page=100"],
        text=True,
    ))
    tags = [release["tag_name"] for page in pages for release in page
            if release["draft"] is False and release["prerelease"] is False
            and STABLE_TAG.fullmatch(release["tag_name"])]
    require(tags, "no published stable GitHub release to use as the baseline")
    return max(tags, key=lambda tag: version_tuple(tag[1:]))


def derive_release(repo, source_sha, repository, cliff, output):
    require(SHA.fullmatch(source_sha), "expected full source commit SHA")
    require(git_read(repo, "rev-parse", "HEAD^{commit}") == source_sha,
            "checked-out commit does not match the exact source SHA")
    tags = [tag for tag in git_read(repo, "tag", "--merged", source_sha).splitlines()
            if STABLE_TAG.fullmatch(tag)]
    require(tags, "no merged stable vX.Y.Z tag to use as the baseline")
    base_tag = max(tags, key=lambda tag: version_tuple(tag[1:]))
    base_sha = git_read(repo, "rev-parse", f"refs/tags/{base_tag}^{{commit}}")
    require(SHA.fullmatch(base_sha), f"could not peel {base_tag} to a commit")
    published = published_base(repository)
    require(base_tag == published,
            f"highest merged stable tag {base_tag} is not the latest published stable release "
            f"({published}); finish promotion or dispatch from current main")

    def run_cliff(*args):
        return subprocess.check_output(
            [str(cliff), "--config", str(repo / "cliff.toml"), "--offline", "--no-exec",
             "--use-branch-tags", "--tag-pattern", STABLE_TAG.pattern, *args],
            cwd=repo, text=True,
        )

    # An explicit range (without --unreleased, which selects its own range)
    # tells Cliff exactly which commits are eligible for the next release.
    ranged = json.loads(run_cliff("--context", f"{base_sha}..{source_sha}"))
    require(len(ranged) == 1 and ranged[0]["version"] is None,
            f"git-cliff did not isolate the unreleased range after {base_tag}")
    release = ranged[0]
    require(release["commits"], f"no eligible Conventional Commits after {base_tag}")
    previous = release["previous"] or {}
    require(previous.get("version") == base_tag and previous.get("commit_id") == base_sha,
            f"git-cliff baseline does not match {base_tag} at {base_sha}")
    require(release["commit_id"] == source_sha, "git-cliff source SHA mismatch")
    history = json.loads(run_cliff("--context", source_sha))
    require(len(history) >= 2 and history[0]["version"] is None
            and (history[1]["version"], history[1]["commit_id"]) == (base_tag, base_sha)
            and [commit["id"] for commit in history[0]["commits"]]
                == [commit["id"] for commit in release["commits"]],
            f"git-cliff full changelog does not match the verified range after {base_tag}")

    with tempfile.TemporaryDirectory() as temporary:
        context = Path(temporary) / "context.json"
        context.write_text(json.dumps([release, *history[1:]]), encoding="utf-8")
        bumped = json.loads(run_cliff("--from-context", str(context), "--bump", "--context"))
        tag = bumped[0]["version"]
        require(isinstance(tag, str) and STABLE_TAG.fullmatch(tag),
                "git-cliff did not produce a stable vX.Y.Z tag")
        version = tag[1:]
        base_ok(version, base_tag, base_sha, source_sha)
        existing = subprocess.run(["git", "show-ref", "--verify", "--quiet", f"refs/tags/{tag}"],
                                  cwd=repo)
        require(existing.returncode == 1, f"candidate tag {tag} already exists or tag lookup failed")

        context.write_text(json.dumps(bumped), encoding="utf-8")
        changelog = run_cliff("--from-context", str(context))
        context.write_text(json.dumps(bumped[:1]), encoding="utf-8")
        notes = run_cliff("--from-context", str(context), "--strip", "all")
    require(changelog.strip() and notes.strip(), "git-cliff generated empty release Markdown")
    output.mkdir(parents=True, exist_ok=False)
    (output / "CHANGELOG.md").write_text(changelog, encoding="utf-8")
    (output / "release-notes.md").write_text(notes, encoding="utf-8")
    return dict(source_sha=source_sha, version=version, base_tag=base_tag, base_sha=base_sha)


def export_source(args):
    repo = args.repo.resolve()
    source = args.source_dir.resolve()
    output = args.output_dir.resolve()
    require(not source.is_relative_to(repo), "source directory must be outside the repository")
    require(
        not any((parent / ".git").exists() for parent in source.parents),
        "source directory must not have a Git repository ancestor",
    )
    require(not output.is_relative_to(source), "outputs must be outside frozen source")
    require(not source.exists(), "source destination already exists")
    identity = derive_release(repo, args.source_sha, args.repository, args.cliff.resolve(), output)
    version = identity["version"]
    raw = subprocess.check_output(["git", "archive", "--format=tar", args.source_sha], cwd=repo)
    with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
        members = tar_members(archive)
        source.mkdir(parents=True)
        archive.extractall(source, members=members, filter="data")
    subprocess.run(
        [sys.executable, str(Path(__file__).with_name("stage_release.py")),
         "--root", str(source), "--version", version],
        check=True,
    )
    epoch = int(git_read(repo, "show", "-s", "--format=%ct", args.source_sha))
    write_tar(source, output / "release-source.tar.gz", mtime=epoch)
    if args.github_output is not None:
        with args.github_output.open("a", encoding="utf-8") as handle:
            for name, value in identity.items():
                print(f"{name}={value}", file=handle)


def smoke(binary, version):
    subprocess.run([str(binary.resolve()), "--help"], check=True)
    output = subprocess.check_output([str(binary.resolve()), "--version"], text=True).strip()
    require(output.split()[-1:] == [version], f"binary version mismatch: {output}")


def binary_archive(args):
    version_ok(args.version)
    extension, binary_name = TARGETS[args.target]
    stem = f"h5v-{args.target}-v{args.version}"
    output = args.output_dir.resolve()
    output.mkdir(parents=True, exist_ok=True)
    archive_path = output / f"{stem}.{extension}"
    require(not archive_path.exists(), "binary archive already exists")
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        directory = root / stem
        directory.mkdir()
        shutil.copyfile(args.binary, directory / binary_name)
        (directory / binary_name).chmod(0o755)
        shutil.copyfile(args.notices, directory / "THIRD_PARTY_NOTICES")
        (directory / "THIRD_PARTY_NOTICES").chmod(0o644)
        if extension == "zip":
            with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
                for path in sorted(directory.iterdir()):
                    archive.write(path, arcname=f"{stem}/{path.name}")
            extracted = root / "extracted"
            with zipfile.ZipFile(archive_path) as archive:
                archive.extractall(extracted)
        else:
            write_tar(root, archive_path)
            extracted = root / "extracted"
            unpack(archive_path, extracted)
        smoke(extracted / stem / binary_name, args.version)
    sidecar(archive_path)


def check_glibc(binary):
    output = subprocess.check_output(["objdump", "-T", str(binary)], text=True)
    versions = {tuple(map(int, match)) for match in re.findall(r"GLIBC_(\d+)\.(\d+)", output)}
    require(versions and max(versions) <= (2, 35), "missing or excessive GLIBC symbol versions")
    print(f"Maximum required GLIBC: {max(versions)}")


def binary_names(version):
    names = [
        f"h5v-{target}-v{version}.{extension}"
        for target, (extension, _) in TARGETS.items()
    ]
    return names + [f"h5v-x86_64-pc-windows-msvc-v{version}.msi", f"h5v_{version}_amd64.deb"]


def inventory(version):
    binaries = binary_names(version)
    return {
        "release-source.tar.gz", "release-notes.md", "CHANGELOG.md", "package-manager-assets.tar.gz",
        f"h5v-{version}.crate", f"h5v-macros-{version}.crate",
        *binaries, *(name + ".sha256" for name in binaries),
    }


def validate_payload(directory, version):
    source_contents(directory / "release-source.tar.gz", version)
    for name in ("h5v", "h5v-macros"):
        with tarfile.open(directory / f"{name}-{version}.crate") as archive:
            tar_members(archive)
            document = tomllib.loads(archive.extractfile(f"{name}-{version}/Cargo.toml").read().decode())
            require(document["package"]["name"] == name, "crate package identity mismatch")
            require(document["package"]["version"] == version, "crate version mismatch")
            if name == "h5v":
                require(document["dependencies"]["macros"]["version"] == version, "crate macros mismatch")
    for name in binary_names(version):
        verify_sidecar(directory / name)
    for target, (extension, binary_name) in TARGETS.items():
        stem = f"h5v-{target}-v{version}"
        expected = {f"{stem}/{binary_name}", f"{stem}/THIRD_PARTY_NOTICES"}
        path = directory / f"{stem}.{extension}"
        if extension == "zip":
            with zipfile.ZipFile(path) as archive:
                files = set()
                seen = set()
                for member in archive.infolist():
                    safe_name(member.filename)
                    require(member.filename not in seen, "duplicate binary zip member")
                    seen.add(member.filename)
                    require(not stat.S_ISLNK(member.external_attr >> 16), "zip contains symlink")
                    if not member.is_dir():
                        files.add(member.filename)
                require(files == expected, "binary zip inventory mismatch")
        else:
            with tarfile.open(path) as archive:
                files = {m.name for m in tar_members(archive) if m.isfile()}
                require(files == expected, "binary tar inventory mismatch")
    with tarfile.open(directory / "package-manager-assets.tar.gz") as archive:
        files = {m.name for m in tar_members(archive) if m.isfile()}
        winget = f"winget/manifests/d/DanielHauge/h5v/{version}/DanielHauge.h5v"
        require(files == {
            "homebrew/h5v.rb", "scoop/h5v.json", "aur/PKGBUILD", "aur/.SRCINFO",
            winget + ".yaml", winget + ".installer.yaml", winget + ".locale.en-US.yaml",
        }, "package-manager inventory mismatch")
        scoop = json.load(archive.extractfile("scoop/h5v.json"))
        require(scoop["version"] == version, "package-manager version mismatch")


def validate_manifest(directory):
    manifest = json.loads((directory / "release-manifest.json").read_text(encoding="utf-8"))
    require(set(manifest) == {
        "schema", "repository", "version", "tag", "source_sha", "workflow_sha",
        "base_tag", "base_sha", "prepare_run_id", "prepare_run_attempt", "toolchain", "files",
    }, "manifest fields mismatch")
    require(type(manifest["schema"]) is int and manifest["schema"] == 2, "unsupported schema")
    version = manifest["version"]
    version_ok(version)
    require(manifest["tag"] == f"v{version}", "manifest tag/version mismatch")
    require(manifest["toolchain"] == TOOLCHAIN, "toolchain mismatch")
    require(REPOSITORY.fullmatch(manifest["repository"]), "bad repository")
    for key in ("source_sha", "workflow_sha"):
        require(SHA.fullmatch(manifest[key]), f"bad {key}")
    base_ok(version, manifest["base_tag"], manifest["base_sha"], manifest["source_sha"])
    for key in ("prepare_run_id", "prepare_run_attempt"):
        require(isinstance(manifest[key], str) and re.fullmatch(r"[1-9][0-9]*", manifest[key]), f"bad {key}")
    files = manifest["files"]
    require(isinstance(files, dict) and set(files) == inventory(version), "manifest inventory mismatch")
    require(
        {p.name for p in directory.iterdir()} == set(files) | {"release-manifest.json"},
        "candidate directory inventory mismatch",
    )
    for name, checksum in files.items():
        require(safe_name(name).name == name, "manifest filename must be flat")
        path = directory / name
        require(path.is_file() and not path.is_symlink(), f"missing regular file: {name}")
        require(re.fullmatch(r"[0-9a-f]{64}", checksum), f"bad digest: {name}")
        require(digest(path) == checksum, f"manifest checksum mismatch: {name}")
    validate_payload(directory, version)
    return manifest


def assemble(args):
    base_ok(args.version, args.base_tag, args.base_sha, args.source_sha)
    source = args.input_dir.resolve()
    output = args.output_dir.resolve()
    required = inventory(args.version) - {"package-manager-assets.tar.gz"}
    require({p.name for p in source.iterdir()} == required, "incomplete or unexpected intermediate inventory")
    require(not output.exists(), "candidate output already exists")
    output.mkdir(parents=True)
    for name in sorted(required):
        require((source / name).is_file() and not (source / name).is_symlink(), "non-file input")
        shutil.copyfile(source / name, output / name)
    with tempfile.TemporaryDirectory() as temporary:
        assets = Path(temporary) / "assets"
        subprocess.run(
            [sys.executable, str(Path(__file__).with_name("generate_package_manager_assets.py")),
             "--version", args.version, "--repo", args.repository,
             "--asset-dir", str(output), "--output-dir", str(assets)],
            check=True,
        )
        write_tar(assets, output / "package-manager-assets.tar.gz")
    manifest = {
        "schema": 2, "repository": args.repository, "version": args.version,
        "tag": f"v{args.version}", "source_sha": args.source_sha,
        "base_tag": args.base_tag, "base_sha": args.base_sha,
        "workflow_sha": args.workflow_sha, "prepare_run_id": args.run_id,
        "prepare_run_attempt": args.run_attempt, "toolchain": TOOLCHAIN,
        "files": {name: digest(output / name) for name in sorted(inventory(args.version))},
    }
    (output / "release-manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    validate_manifest(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    export = commands.add_parser("export")
    export.add_argument("--repo", type=Path, default=Path.cwd())
    export.add_argument("--source-sha", required=True)
    export.add_argument("--repository", required=True)
    export.add_argument("--cliff", type=Path, required=True)
    export.add_argument("--github-output", type=Path)
    export.add_argument("--source-dir", type=Path, required=True)
    export.add_argument("--output-dir", type=Path, required=True)
    extract = commands.add_parser("unpack")
    extract.add_argument("--archive", type=Path, required=True)
    extract.add_argument("--destination", type=Path, required=True)
    binary = commands.add_parser("binary")
    binary.add_argument("--binary", type=Path, required=True)
    binary.add_argument("--notices", type=Path, required=True)
    binary.add_argument("--target", choices=TARGETS, required=True)
    binary.add_argument("--version", required=True)
    binary.add_argument("--output-dir", type=Path, required=True)
    glibc = commands.add_parser("glibc")
    glibc.add_argument("--binary", type=Path, required=True)
    checksum = commands.add_parser("checksum")
    checksum.add_argument("path", type=Path)
    assembly = commands.add_parser("assemble")
    assembly.add_argument("--input-dir", type=Path, required=True)
    assembly.add_argument("--output-dir", type=Path, required=True)
    for flag in ("version", "repository", "source-sha", "workflow-sha", "base-tag", "base-sha",
                 "run-id", "run-attempt"):
        assembly.add_argument("--" + flag, required=True)
    validation = commands.add_parser("validate")
    validation.add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "export":
            export_source(args)
        elif args.command == "unpack":
            unpack(args.archive, args.destination)
        elif args.command == "binary":
            binary_archive(args)
        elif args.command == "glibc":
            check_glibc(args.binary)
        elif args.command == "checksum":
            sidecar(args.path)
        elif args.command == "assemble":
            assemble(args)
        else:
            validate_manifest(args.directory)
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError, zipfile.BadZipFile,
            subprocess.CalledProcessError) as error:
        parser.exit(1, f"prepare_release: {error}\n")


if __name__ == "__main__":
    main()
