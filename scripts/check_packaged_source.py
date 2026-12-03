#!/usr/bin/env python3
"""Package both crates, install only their extracted sources, and run --help.

Cargo 1.99 packages and verifies the workspace together, overlaying unpublished
workspace dependencies. Then the extracted-source install smoke check exercises
the candidate macros through a local patch. No registry writes are performed.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root", type=Path, default=Path.cwd(),
        help="source workspace, including a gitless staged candidate (default: cwd)",
    )
    parser.add_argument(
        "--output-packages", type=Path,
        help="new directory for verified .crate files; written only after the install smoke passes",
    )
    args = parser.parse_args()
    repo = args.root.resolve()
    output = args.output_packages.resolve() if args.output_packages else None
    if not (repo / "Cargo.toml").is_file():
        parser.error(f"source workspace has no Cargo.toml: {repo}")
    if output is not None and output.exists():
        parser.error(f"refusing to overwrite existing output: {output}")
    # The install runs outside the checkout, where rust-toolchain.toml no longer
    # applies. Select the trusted helper's toolchain, not the staged source's.
    trusted_root = Path(__file__).resolve().parents[1]
    toolchain = subprocess.check_output(
        ["rustup", "show", "active-toolchain"], cwd=trusted_root, text=True
    ).split()[0]
    env = dict(os.environ, RUSTUP_TOOLCHAIN=toolchain)
    with tempfile.TemporaryDirectory(
        prefix="h5v-packaged-install-", dir=os.environ.get("RUNNER_TEMP")
    ) as temporary:
        work = Path(temporary)
        package_target = work / "target"
        subprocess.run(
            [
                "cargo",
                "package",
                "--workspace",
                "--locked",
                "--allow-dirty",
                "--target-dir",
                str(package_target),
            ],
            cwd=repo,
            check=True,
            env=env,
        )

        def unpack(name: str) -> Path:
            prefix = f"{name}-"
            matches = [
                path
                for path in (package_target / "package").glob(f"{name}-*.crate")
                if path.name[len(prefix) : len(prefix) + 1].isdigit()
            ]
            if len(matches) != 1:
                raise RuntimeError(
                    f"Expected exactly one packaged crate for {name}, found {len(matches)}"
                )
            crate = matches[0]
            with tarfile.open(crate) as archive:
                archive.extractall(work, filter="data")
            unpacked = work / crate.stem
            if not unpacked.is_dir():
                raise FileNotFoundError(f"Expected unpacked crate at {unpacked}")
            return unpacked

        macros = unpack("h5v-macros")
        h5v = unpack("h5v")
        config_dir = work / ".cargo"
        config_dir.mkdir()
        config_dir.joinpath("config.toml").write_text(
            "[patch.crates-io]\n"
            f"h5v-macros = {{ path = {json.dumps(macros.as_posix())} }}\n",
            encoding="utf-8",
        )
        install_root = work / "install-root"
        subprocess.run(
            [
                "cargo",
                "install",
                "--locked",
                "--path",
                str(h5v),
                "--root",
                str(install_root),
            ],
            cwd=work,
            check=True,
            env=env,
        )
        binary = install_root / "bin" / ("h5v.exe" if os.name == "nt" else "h5v")
        if not binary.is_file():
            raise FileNotFoundError(f"Expected installed binary at {binary}")
        subprocess.run([str(binary), "--help"], cwd=work, check=True, env=env)
        if output is not None:
            output.mkdir(parents=True)
            for crate in sorted((package_target / "package").glob("*.crate")):
                shutil.copy2(crate, output / crate.name)
            print(f"Verified packages saved to {output}")


if __name__ == "__main__":
    main()
