#!/usr/bin/env python3
"""Cargo 1.99 credential protocol: approve only frozen release upload bytes.

Standalone trusted code copied outside the source checkout. The approval file
is a validated release manifest, not configuration from the frozen sources.
Stdout is exclusively the Cargo protocol; never log requests or credentials.
"""

import json
import os
from pathlib import Path
import re
import sys


VERSION = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
DIGEST = r"[0-9a-f]{64}"
INDEXES = {
    "https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
}
DENIED = {"Err": {"kind": "other", "message": "release credential request rejected"}}
UNSUPPORTED = {"Err": {"kind": "operation-not-supported"}}


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError()
        result[key] = value
    return result


def approved_token(request):
    if not isinstance(request, dict) or type(request.get("v")) is not int or request["v"] != 1:
        return DENIED
    registry = request.get("registry")
    if (not isinstance(registry, dict)
            or registry.get("index-url") not in INDEXES
            or registry.get("name") not in (None, "crates-io")
            or request.get("args", []) != []):
        return DENIED
    kind = request.get("kind")
    if not isinstance(kind, str):
        return DENIED
    if kind != "get":
        return UNSUPPORTED if kind in ("login", "logout") else DENIED
    operation = request.get("operation")
    if not isinstance(operation, str):
        return DENIED
    if operation not in ("read", "publish"):
        return UNSUPPORTED
    approval = Path(os.environ["H5V_CARGO_APPROVAL"])
    if not approval.is_file() or approval.is_symlink():
        return DENIED
    manifest = json.loads(approval.read_bytes(), object_pairs_hook=unique_object)
    version = manifest.get("version")
    if (type(manifest.get("schema")) is not int or manifest["schema"] not in (1, 2)
            or manifest.get("toolchain") != "1.99.0"
            or not isinstance(version, str) or not re.fullmatch(VERSION, version)
            or manifest.get("tag") != f"v{version}"):
        return DENIED
    files = manifest.get("files")
    if not isinstance(files, dict):
        return DENIED
    for name in ("h5v-macros", "h5v"):
        checksum = files.get(f"{name}-{version}.crate")
        if not isinstance(checksum, str) or not re.fullmatch(DIGEST, checksum):
            return DENIED
    if operation == "publish":
        name = request.get("name")
        if (name not in ("h5v-macros", "h5v") or request.get("vers") != version
                or request.get("cksum") != files[f"{name}-{version}.crate"]):
            return DENIED
    token = os.environ.get("CARGO_TOKEN")
    if not token or "\n" in token or "\r" in token:
        return DENIED
    # Cargo first asks for read credentials. Never let that result bypass the
    # subsequent publish request carrying the checksum of the actual archive.
    return {"Ok": {"kind": "get", "token": token, "cache": "never",
                   "operation_independent": False}}


def emit(value):
    print(json.dumps(value, separators=(",", ":")), flush=True)


def main():
    emit({"v": [1]})
    if sys.argv[1:] != ["--cargo-plugin"]:
        emit(DENIED)
        return
    line = sys.stdin.buffer.readline(65537)
    if not line:
        return
    try:
        if len(line) > 65536 or not line.endswith(b"\n"):
            raise ValueError()
        request = json.loads(line, object_pairs_hook=unique_object)
        response = approved_token(request)
    except (ValueError, OSError, KeyError, TypeError, AttributeError):
        response = DENIED
    emit(response)


if __name__ == "__main__":
    main()
