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


def require(condition, message):
    if not condition:
        raise ValueError(message)


def version_ok(version):
    require(isinstance(version, str) and VERSION.fullmatch(version), "expected stable X.Y.Z")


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


def export_source(args):
    version_ok(args.version)
    repo = args.repo.resolve()
    source = args.source_dir.resolve()
    output = args.output_dir.resolve()
    require(not source.is_relative_to(repo), "source directory must be outside the repository")
    require(
        not any((parent / ".git").exists() for parent in source.parents),
        "source directory must not have a Git repository ancestor",
    )
    require(not output.is_relative_to(source), "outputs must be outside frozen source")
    require(re.fullmatch(r"[0-9a-f]{40}", args.source_sha), "expected full source commit SHA")
    actual = subprocess.check_output(
        ["git", "rev-parse", args.source_sha + "^{commit}"], cwd=repo, text=True
    ).strip()
    require(actual == args.source_sha, "source identity mismatch")
    existing = subprocess.run(
        ["git", "show-ref", "--verify", "--quiet", f"refs/tags/v{args.version}"], cwd=repo
    )
    require(existing.returncode == 1, "tag already exists or tag lookup failed")
    raw = subprocess.check_output(["git", "archive", "--format=tar", args.source_sha], cwd=repo)
    require(not source.exists(), "source destination already exists")
    with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
        members = tar_members(archive)
        source.mkdir(parents=True)
        archive.extractall(source, members=members, filter="data")
    subprocess.run(
        [sys.executable, str(Path(__file__).with_name("stage_release.py")),
         "--root", str(source), "--version", args.version],
        check=True,
    )
    output.mkdir(parents=True, exist_ok=False)
    epoch = int(subprocess.check_output(
        ["git", "show", "-s", "--format=%ct", args.source_sha], cwd=repo, text=True
    ))
    write_tar(source, output / "release-source.tar.gz", mtime=epoch)
    source_contents(output / "release-source.tar.gz", args.version)
    tags = subprocess.check_output(
        ["git", "tag", "--merged", args.source_sha, "--sort=-version:refname"], cwd=repo, text=True
    ).splitlines()
    previous = next((tag for tag in tags if tag.startswith("v") and VERSION.fullmatch(tag[1:])), None)
    revision = f"{previous}..{args.source_sha}" if previous else args.source_sha
    notes = subprocess.check_output(
        ["git", "log", "--format=- %s (%h)", revision], cwd=repo, text=True
    )
    (output / "release-notes.md").write_text(
        f"# h5v {args.version}\n\nSource: `{args.source_sha}`\n\n{notes}", encoding="utf-8"
    )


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
        "release-source.tar.gz", "release-notes.md", "package-manager-assets.tar.gz",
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
        "prepare_run_id", "prepare_run_attempt", "toolchain", "files",
    }, "manifest fields mismatch")
    require(type(manifest["schema"]) is int and manifest["schema"] == 1, "unsupported schema")
    version = manifest["version"]
    version_ok(version)
    require(manifest["tag"] == f"v{version}", "manifest tag/version mismatch")
    require(manifest["toolchain"] == TOOLCHAIN, "toolchain mismatch")
    require(re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", manifest["repository"]), "bad repository")
    for key in ("source_sha", "workflow_sha"):
        require(re.fullmatch(r"[0-9a-f]{40}", manifest[key]), f"bad {key}")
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
    version_ok(args.version)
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
        "schema": 1, "repository": args.repository, "version": args.version,
        "tag": f"v{args.version}", "source_sha": args.source_sha,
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
    export.add_argument("--version", required=True)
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
    for flag in ("version", "repository", "source-sha", "workflow-sha", "run-id", "run-attempt"):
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
