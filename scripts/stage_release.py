#!/usr/bin/env python3
"""Freeze Cargo release inputs in an explicitly selected disposable checkout.

Usage: python3 scripts/stage_release.py --version X.Y.Z [--root PATH]
Build the staged sources with H5V_RELEASE_VERSION=X.Y.Z (no leading "v").
This script does not run Cargo, touch Git, or create tags.
"""

import argparse
import copy
from pathlib import Path
import re
import sys
import tomllib


STABLE_VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
TABLE = re.compile(r"(?m)^[ \t]*\[[^\r\n]+\][ \t]*(?:#[^\r\n]*)?\r?$")
PACKAGE = re.compile(r"(?m)^\[\[package\]\][ \t]*(?:#[^\r\n]*)?\r?$")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def replace_version(text, version, context):
    pattern = r"""(?m)^([ \t]*version[ \t]*=[ \t]*)(["'])([^"'\r\n]*)\2([ \t]*(?:#[^\r\n]*)?\r?)$"""
    result, count = re.subn(
        pattern,
        lambda match: f"{match[1]}{match[2]}{version}{match[2]}{match[4]}",
        text,
    )
    require(count == 1, f"{context}: expected one explicit version assignment")
    return result


def update_table(text, header, update):
    headers = list(TABLE.finditer(text))
    matches = [
        index for index, match in enumerate(headers)
        if match.group().strip().split("#", 1)[0].strip() == header
    ]
    require(len(matches) == 1, f"expected exactly one {header} table")
    index = matches[0]
    start = headers[index].end()
    end = headers[index + 1].start() if index + 1 < len(headers) else len(text)
    return text[:start] + update(text[start:end]) + text[end:]


def stage(root, version):
    require(
        STABLE_VERSION.fullmatch(version) is not None,
        "version must be X.Y.Z with no v prefix, leading zeros, or prerelease suffix",
    )
    paths = [root / "Cargo.toml", root / "macros/Cargo.toml", root / "Cargo.lock"]
    texts = []
    for path in paths:
        with path.open(encoding="utf-8", newline="") as source:
            texts.append(source.read())
    documents = [tomllib.loads(text) for text in texts]
    manifest, macros, lock = documents
    for document, name in [(manifest, "h5v"), (macros, "h5v-macros")]:
        package = document.get("package", {})
        require(isinstance(package, dict) and package.get("name") == name,
                f"expected [package] name {name!r}")
        require(isinstance(package.get("version"), str), f"{name}: missing explicit version")
    workspace_table = manifest.get("workspace", {})
    require(isinstance(workspace_table, dict), "expected [workspace] table")
    members = workspace_table.get("members", [])
    require(isinstance(members, list) and all(isinstance(member, str) for member in members)
            and set(members) == {".", "macros"},
            "expected workspace members '.' and 'macros'")
    dependencies = manifest.get("dependencies", {})
    require(isinstance(dependencies, dict), "expected [dependencies] table")
    dependency = dependencies.get("macros", {})
    require(
        isinstance(dependency, dict)
        and dependency.get("package") == "h5v-macros"
        and dependency.get("path") == "./macros"
        and dependency.get("version") == macros["package"]["version"],
        "expected macros dependency with package h5v-macros, path ./macros, and matching version",
    )
    require(lock.get("version") in (3, 4), "expected Cargo.lock format 3 or 4")
    packages = lock.get("package", [])
    require(isinstance(packages, list) and all(
        isinstance(package, dict) and isinstance(package.get("name"), str)
        and isinstance(package.get("version"), str)
        and isinstance(package.get("dependencies", []), list)
        and all(isinstance(entry, str) for entry in package.get("dependencies", []))
        for package in packages
    ), "Cargo.lock: expected package tables with names, versions, and dependency arrays")
    workspace = {}
    for name, document in [("h5v", manifest), ("h5v-macros", macros)]:
        matches = [package for package in packages if package.get("name") == name]
        require(len(matches) == 1, f"Cargo.lock: expected exactly one {name} package")
        package = matches[0]
        require(
            package.get("version") == document["package"]["version"]
            and "source" not in package
            and "checksum" not in package,
            f"Cargo.lock: {name} must match the local manifest version",
        )
        workspace[name] = package["version"]
    macro_refs = [
        entry for entry in next(p for p in packages if p["name"] == "h5v").get("dependencies", [])
        if entry == "h5v-macros" or entry.startswith("h5v-macros ")
    ]
    require(
        macro_refs in (["h5v-macros"], [f"h5v-macros {workspace['h5v-macros']}"]),
        "Cargo.lock: expected one local h5v-macros dependency in h5v",
    )

    expected = copy.deepcopy(documents)
    expected[0]["package"]["version"] = version
    expected[0]["dependencies"]["macros"]["version"] = version
    expected[1]["package"]["version"] = version
    for package in expected[2]["package"]:
        if package["name"] in workspace:
            package["version"] = version
        for index, entry in enumerate(package.get("dependencies", [])):
            for name, old_version in workspace.items():
                if entry == f"{name} {old_version}":
                    package["dependencies"][index] = f"{name} {version}"

    staged = [
        update_table(texts[0], "[package]", lambda text: replace_version(text, version, "h5v")),
        update_table(texts[1], "[package]", lambda text: replace_version(text, version, "h5v-macros")),
    ]

    def update_dependency(text):
        pattern = r"(?m)^([ \t]*macros[ \t]*=[ \t]*\{[^\r\n]*\}[ \t]*(?:#[^\r\n]*)?\r?)$"
        lines = list(re.finditer(pattern, text))
        require(len(lines) == 1, "expected one inline macros dependency")
        match = lines[0]
        line, count = re.subn(
            r"""(\bversion[ \t]*=[ \t]*)(["'])[^"'\r\n]*\2""",
            lambda field: f"{field[1]}{field[2]}{version}{field[2]}",
            match.group(),
        )
        require(count == 1, "expected one macros dependency version")
        return text[:match.start()] + line + text[match.end():]

    staged[0] = update_table(staged[0], "[dependencies]", update_dependency)
    blocks = list(PACKAGE.finditer(texts[2]))
    require(len(blocks) == len(packages), "Cargo.lock: unexpected package table layout")
    locked = texts[2][:blocks[0].start()]
    for index, match in enumerate(blocks):
        end = blocks[index + 1].start() if index + 1 < len(blocks) else len(texts[2])
        block = texts[2][match.start():end]
        if packages[index]["name"] in workspace:
            block = replace_version(block, version, f"Cargo.lock {packages[index]['name']}")
        for name, old_version in workspace.items():
            block = re.sub(
                rf"""(["']){re.escape(name + ' ' + old_version)}\1""",
                lambda field: f"{field[1]}{name} {version}{field[1]}",
                block,
            )
        locked += block
    staged.append(locked)
    for path, text, document in zip(paths, staged, expected):
        require(tomllib.loads(text) == document, f"{path}: unexpected change while staging")
    # All validation precedes writes, including failures in later inputs.
    for path, text in zip(paths, staged):
        with path.open("w", encoding="utf-8", newline="") as output:
            output.write(text)
    print(f"Staged h5v and h5v-macros {version} in {root}")
    print(f"Build with H5V_RELEASE_VERSION={version}; no commit or tag was created.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="stable X.Y.Z, without a v prefix")
    parser.add_argument("--root", type=Path, default=Path.cwd(), help="disposable checkout (default: cwd)")
    args = parser.parse_args()
    try:
        stage(args.root.resolve(), args.version)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"stage_release: {error}\n")


if __name__ == "__main__":
    main()
