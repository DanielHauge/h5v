use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    println!("cargo:rerun-if-env-changed=H5V_RELEASE_VERSION");
    let release_version = match env::var("H5V_RELEASE_VERSION") {
        Ok(version) => {
            assert!(
                is_semver(&version),
                "H5V_RELEASE_VERSION must be a SemVer version without a v prefix"
            );
            Some(version)
        }
        Err(env::VarError::NotPresent) => None,
        Err(error) => panic!("invalid H5V_RELEASE_VERSION: {error}"),
    };
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR missing"));

    build_hdf5_zstd_filter(&manifest_dir);

    if let Some(version) = release_version {
        println!("cargo:rustc-env=H5V_GIT_VERSION={version}");
        println!("cargo:rustc-env=H5V_GIT_VERSION_SHORT={version}");
        return;
    }

    if let Some(git_dir) = resolve_git_dir(&manifest_dir) {
        emit_git_rerun_hints(&git_dir);
    }

    let fallback = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION missing");
    let full_version = git_describe(
        &manifest_dir,
        &[
            "describe",
            "--always",
            "--dirty=-modified",
            "--tags",
            "--abbrev=4",
        ],
    )
    .unwrap_or_else(|| fallback.clone());
    let short_version =
        git_describe(&manifest_dir, &["describe", "--tags", "--abbrev=0"]).unwrap_or(fallback);

    println!("cargo:rustc-env=H5V_GIT_VERSION={full_version}");
    println!("cargo:rustc-env=H5V_GIT_VERSION_SHORT={short_version}");
}

fn is_semver(version: &str) -> bool {
    let (version, build) = version
        .split_once('+')
        .map_or((version, None), |(version, build)| (version, Some(build)));
    let (core, prerelease) = version
        .split_once('-')
        .map_or((version, None), |(core, pre)| (core, Some(pre)));
    let numeric = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part.len() == 1 || !part.starts_with('0'))
    };
    let identifiers = |value: &str, allow_leading_zero: bool| {
        value.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && (allow_leading_zero
                    || !part.bytes().all(|byte| byte.is_ascii_digit())
                    || numeric(part))
        })
    };
    core.split('.').count() == 3
        && core.split('.').all(numeric)
        && prerelease.is_none_or(|value| identifiers(value, false))
        && build.is_none_or(|value| identifiers(value, true))
}

fn build_hdf5_zstd_filter(manifest_dir: &Path) {
    let source = manifest_dir.join("src/hdf5_zstd_filter.c");
    println!("cargo:rerun-if-changed={}", source.display());

    let hdf5_include = env::var("DEP_HDF5_INCLUDE").expect("DEP_HDF5_INCLUDE missing");
    let zstd_include = env::var("DEP_ZSTD_INCLUDE").expect("DEP_ZSTD_INCLUDE missing");
    let mut build = cc::Build::new();
    build.file(source).include(hdf5_include);
    for include in zstd_include.split(';').filter(|path| !path.is_empty()) {
        build.include(include);
    }
    build.compile("h5v_hdf5_zstd_filter");
}

fn git_describe(manifest_dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(manifest_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let version = String::from_utf8(output.stdout).ok()?;
    let version = version.trim();
    (!version.is_empty()).then(|| version.to_string())
}

fn resolve_git_dir(manifest_dir: &Path) -> Option<PathBuf> {
    let git_path = manifest_dir.join(".git");
    if git_path.is_dir() {
        return Some(git_path);
    }

    let gitdir = fs::read_to_string(git_path).ok()?;
    let gitdir = gitdir.trim().strip_prefix("gitdir: ")?;
    let gitdir = Path::new(gitdir);
    Some(if gitdir.is_absolute() {
        gitdir.to_path_buf()
    } else {
        manifest_dir.join(gitdir)
    })
}

fn emit_git_rerun_hints(git_dir: &Path) {
    for path in ["HEAD", "index", "packed-refs"] {
        println!("cargo:rerun-if-changed={}", git_dir.join(path).display());
    }

    let head_path = git_dir.join("HEAD");
    let Ok(head) = fs::read_to_string(head_path) else {
        return;
    };
    let Some(reference) = head.trim().strip_prefix("ref: ") else {
        return;
    };
    println!(
        "cargo:rerun-if-changed={}",
        git_dir.join(reference).display()
    );
}
