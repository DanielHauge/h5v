#!/usr/bin/env sh

set -eu

REPO="${H5V_REPO:-DanielHauge/h5v}"
INSTALL_DIR="${H5V_INSTALL_DIR-}"
VERSION=""
DRY_RUN=0
NO_MODIFY_PATH=0

usage() {
    cat <<'EOF'
Install h5v from GitHub Releases.

Usage:
  install.sh [--version VERSION] [--repo OWNER/REPO] [--install-dir PATH] [--dry-run] [--no-modify-path]

Environment:
  H5V_REPO         Override the GitHub repository (default: DanielHauge/h5v)
  H5V_INSTALL_DIR  Override the install directory (default: /usr/local/bin when
                   writable and already on PATH, otherwise ~/.local/bin on Unix or
                    %LOCALAPPDATA%\Programs\h5v\bin on Windows shells)

Unix PATH setup requires interactive consent (bash/zsh only).
Windows shells register the native Windows User PATH by default.
--no-modify-path disables persistent PATH changes and all setup prompts.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
    --version)
        VERSION="${2:?missing value for --version}"
        shift 2
        ;;
    --repo)
        REPO="${2:?missing value for --repo}"
        shift 2
        ;;
    --install-dir)
        INSTALL_DIR="${2:?missing value for --install-dir}"
        shift 2
        ;;
    --dry-run)
        DRY_RUN=1
        shift
        ;;
    --no-modify-path)
        NO_MODIFY_PATH=1
        shift
        ;;
    -h | --help)
        usage
        exit 0
        ;;
    *)
        echo "Unknown argument: $1" >&2
        usage >&2
        exit 1
        ;;
    esac
done

require_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Missing required command: $1" >&2
        exit 1
    fi
}

normalize_version() {
    case "$1" in
    v*) printf '%s\n' "${1#v}" ;;
    *) printf '%s\n' "$1" ;;
    esac
}

to_shell_path() {
    case "$1" in
    [A-Za-z]:[\\/]*)
        if command -v cygpath >/dev/null 2>&1; then
            cygpath -u "$1"
        else
            printf '%s\n' "$1" | sed 's|\\|/|g'
        fi
        ;;
    *)
        printf '%s\n' "$1"
        ;;
    esac
}

can_install_to() {
    install_target="$1"

    if [ -d "$install_target" ]; then
        [ -w "$install_target" ]
        return
    fi

    parent="$install_target"
    while :; do
        next_parent="$(dirname "$parent")"
        if [ "$next_parent" = "$parent" ]; then
            return 1
        fi
        parent="$next_parent"
        if [ -d "$parent" ]; then
            [ -w "$parent" ]
            return
        fi
    done
}

default_windows_install_dir() {
    if [ -n "${LOCALAPPDATA-}" ]; then
        base_dir="$LOCALAPPDATA"
    elif [ -n "${USERPROFILE-}" ]; then
        base_dir="${USERPROFILE}\\AppData\\Local"
    else
        base_dir="$HOME/AppData/Local"
    fi

    base_dir="$(to_shell_path "$base_dir")"
    printf '%s\n' "${base_dir}/Programs/h5v/bin"
}

default_install_dir() {
    platform="$1"

    case "$platform" in
    linux | macos)
        if path_contains /usr/local/bin && [ -d /usr/local/bin ] && can_install_to /usr/local/bin; then
            printf '%s\n' /usr/local/bin
            return
        fi
        printf '%s\n' "$HOME/.local/bin"
        ;;
    windows)
        printf '%s\n' "$(default_windows_install_dir)"
        ;;
    *)
        printf '%s\n' "$HOME/.local/bin"
        ;;
    esac
}

path_contains() {
    case ":${PATH-}:" in
    *:"$1":*) return 0 ;;
    *) return 1 ;;
    esac
}

shell_quote() {
    printf "'"
    printf '%s' "$1" | sed "s/'/'\\\\''/g"
    printf "'"
}

# Stage before replacing anything. Refuse symlinks, special files, and
# unwritable locations rather than following or truncating user configuration.
stage_config() {
    config="$1"
    [ ! -L "$config" ] || return 1
    [ -d "$(dirname "$config")" ] && [ -w "$(dirname "$config")" ] || return 1
    if [ -e "$config" ]; then
        [ -f "$config" ] && [ -w "$config" ] || return 1
        cp -p "$config" "$2" || return 1
    else
        : >"$2" || return 1
        chmod 600 "$2" || return 1
    fi
    if ! grep -Fqx -- "$path_line" "$2"; then
        printf '\n# h5v installer: append without changing command precedence\n%s\n' "$path_line" >>"$2" || return 1
    fi
}

setup_unix_path() (
    # Backups and staging live beside the files so replacement is atomic.
    stage1=""
    stage2=""
    backup1=""
    backup2=""
    changed1=0
    changed2=0
    complete=0
    restore_configs() {
        if [ "$complete" -ne 1 ]; then
            if [ "$changed1" -eq 1 ]; then
                if [ -n "$backup1" ]; then
                    if ! mv -f "$backup1" "$rc1"; then
                        printf 'WARNING: Restore %s manually from backup %s.\n' "$(shell_quote "$rc1")" "$(shell_quote "$backup1")" >&2
                        backup1=""
                    fi
                else rm -f "$rc1"; fi
            fi
            if [ "$changed2" -eq 1 ]; then
                if [ -n "$backup2" ]; then
                    if ! mv -f "$backup2" "$rc2"; then
                        printf 'WARNING: Restore %s manually from backup %s.\n' "$(shell_quote "$rc2")" "$(shell_quote "$backup2")" >&2
                        backup2=""
                    fi
                else rm -f "$rc2"; fi
            fi
        fi
        for temporary in "$stage1" "$stage2" "$backup1" "$backup2"; do
            [ -z "$temporary" ] || rm -f "$temporary"
        done
    }
    trap restore_configs EXIT
    trap 'exit 1' HUP INT TERM
    stage1="$(mktemp "$(dirname "$rc1")/.h5v-path.XXXXXX")" || exit 1
    stage_config "$rc1" "$stage1" || exit 1
    if [ -e "$rc1" ]; then
        backup1="$(mktemp "$(dirname "$rc1")/.h5v-backup.XXXXXX")" || exit 1
        cp -p "$rc1" "$backup1" || exit 1
    fi
    if [ -n "$rc2" ]; then
        stage2="$(mktemp "$(dirname "$rc2")/.h5v-path.XXXXXX")" || exit 1
        stage_config "$rc2" "$stage2" || exit 1
        if [ -e "$rc2" ]; then
            backup2="$(mktemp "$(dirname "$rc2")/.h5v-backup.XXXXXX")" || exit 1
            cp -p "$rc2" "$backup2" || exit 1
        fi
    fi
    mv -f "$stage1" "$rc1" || exit 1
    changed1=1
    if [ -n "$rc2" ]; then
        mv -f "$stage2" "$rc2" || exit 1
        changed2=1
    fi
    complete=1
)

setup_windows_path() {
    native_dir=""
    if command -v cygpath >/dev/null 2>&1; then
        native_dir="$(cygpath -aw "$INSTALL_DIR")" || return 1
    else
        case "$INSTALL_DIR" in
        [A-Za-z]:[\\/]*) native_dir="$INSTALL_DIR" ;;
        *) return 1 ;;
        esac
    fi
    powershell=""
    for candidate in powershell.exe pwsh.exe; do
        if command -v "$candidate" >/dev/null 2>&1; then
            powershell="$candidate"
            break
        fi
    done
    [ -n "$powershell" ] || return 1
    # Never interpolate paths into PowerShell code, or persist the MSYS PATH.
    H5V_NATIVE_INSTALL_DIR="$native_dir" "$powershell" -NoProfile -NonInteractive -Command '
$ErrorActionPreference = "Stop"
$dir = $env:H5V_NATIVE_INSTALL_DIR
$key = $null
try {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Environment")
    if ($null -eq $key) { throw "Cannot open or create the writable User Environment registry key." }
    $exists = $key.GetValueNames() -contains "Path"
    $kind = if ($exists) {
        $key.GetValueKind("Path")
    } else {
        [Microsoft.Win32.RegistryValueKind]::ExpandString
    }
    if ($kind -ne [Microsoft.Win32.RegistryValueKind]::String -and
        $kind -ne [Microsoft.Win32.RegistryValueKind]::ExpandString) {
        throw "User PATH is not a string registry value."
    }
    $old = $key.GetValue("Path", $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    if (($exists -and $old -isnot [string]) -or ($null -ne $old -and $old -isnot [string])) {
        throw "User PATH is not a string registry value."
    }
    $found = $false
    foreach ($entry in ($old -split ";")) {
        if ($entry.Trim().Trim([char]34).TrimEnd([char[]]"\/").Equals($dir.TrimEnd([char[]]"\/"), [StringComparison]::OrdinalIgnoreCase)) {
            $found = $true
            break
        }
    }
    if (-not $found) {
        $separator = if ([string]::IsNullOrEmpty($old) -or $old.EndsWith(";")) { "" } else { ";" }
        $key.SetValue("Path", $old + $separator + $dir, $kind)
    }
} finally {
    if ($null -ne $key) { $key.Dispose() }
}
' || return 1
}

finish_install() {
    installed="${INSTALL_DIR}/${binary_name}"
    quoted_dir="$(shell_quote "$INSTALL_DIR")"
    path_line='case ":${PATH-}:" in *:'"$quoted_dir"':*) ;; *) export PATH="${PATH:+${PATH}:}"'"$quoted_dir"' ;; esac'
    shell_hint="${SHELL-}"
    shell_kind="${shell_hint##*/}"
    rc1=""
    rc2=""
    case "$shell_kind" in
    bash)
        rc1="$HOME/.bashrc"
        for login_file in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
            if [ -e "$login_file" ] || [ -L "$login_file" ]; then
                rc2="$login_file"
                break
            fi
        done
        [ -n "$rc2" ] || rc2="$HOME/.profile"
        ;;
    zsh) rc1="${ZDOTDIR:-$HOME}/.zshrc" ;;
    esac

    printf 'Installed h5v to %s\n' "$installed"
    printf 'Run directly: %s --help\n' "$(shell_quote "$installed")"
    if [ "$NO_MODIFY_PATH" -eq 0 ]; then
        if [ "$platform" = windows ]; then
            if setup_windows_path; then
                printf 'Native Windows User PATH is configured; no machine PATH or shell profiles were changed.\n'
                printf 'This cannot update the invoking shell. A new process must inherit the updated Windows User PATH.\n'
            else
                printf 'WARNING: Windows User PATH setup failed or native PowerShell/path conversion is unavailable. The binary is installed.\n' >&2
                printf 'Manually append the native Windows form of %s to your User Path in Windows Environment Variables (not the Unix/MSYS PATH).\n' "$(shell_quote "$INSTALL_DIR")" >&2
            fi
        elif ! path_contains "$INSTALL_DIR" && [ -n "$rc1" ]; then
            if (: </dev/tty) 2>/dev/null; then
                printf 'Detected shell hint: %s. Append PATH setup to these exact files:\n  %s\n' "${SHELL-}" "$(shell_quote "$rc1")" >/dev/tty
                if [ -n "$rc2" ]; then printf '  %s\n' "$(shell_quote "$rc2")" >/dev/tty; fi
                printf 'Directory to append: %s\nAllow these persistent changes? [y/N] ' "$quoted_dir" >/dev/tty
                answer=""
                IFS= read -r answer </dev/tty || answer=""
                case "$answer" in
                y | Y | yes | YES)
                    if setup_unix_path; then
                        printf 'PATH setup saved. It takes effect only in shells that read the listed files; the invoking shell is unchanged.\n'
                    else
                        printf 'WARNING: PATH setup failed; the binary remains installed. Existing configuration was preserved unless a restore warning appears above. Use the manual session command below, or safely append it to your shell configuration.\n' >&2
                    fi
                    ;;
                *) printf 'Persistent PATH setup declined; configuration unchanged.\n' ;;
                esac
            else
                printf 'No interactive terminal; persistent PATH setup skipped.\n'
            fi
        fi
    fi

    found="$(command -v h5v 2>/dev/null || :)"
    if [ -z "$found" ] && [ "$platform" = windows ]; then
        found="$(command -v h5v.exe 2>/dev/null || :)"
    fi
    if [ -n "$found" ] && [ "$found" -ef "$installed" ]; then
        printf 'Ready: h5v resolves to the installed binary in the inherited PATH.\n'
    else
        printf 'Installed; PATH/session activation is still required for this binary.\n'
        if [ -n "$found" ]; then
            printf 'Existing h5v shadows this installation: %s\nNo commands were removed or reordered; use the full path above.\n' "$(shell_quote "$found")"
        fi
        if [ "$platform" != windows ]; then
            if [ -n "$rc1" ]; then
                printf 'For the current %s session (without sourcing any rc files):\n  %s\n' "$shell_kind" "$path_line"
                if [ "$shell_kind" = bash ]; then printf '  hash -r\n'; else printf '  rehash\n'; fi
            else
                printf 'Unknown shell hint: %s. Manually append %s to PATH using your shell documentation, or use the full path above.\n' "${SHELL-unknown}" "$quoted_dir"
            fi
        else
            printf 'The invoking shell is unchanged. For the current Git Bash/MSYS2/Cygwin POSIX-shell session, run:\n  %s\n  hash -r\n' "$path_line"
            printf 'This session-only append preserves existing command precedence; native Windows User PATH changes apply only to processes that inherit them.\n'
        fi
    fi
}

latest_tag() {
    curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest" |
        sed 's|.*/||'
}

verify_sha256() {
    file="$1"
    checksum_file="$2"

    # Normalize line endings
    tr -d '\r' <"$checksum_file" >"${checksum_file}.tmp"
    mv "${checksum_file}.tmp" "$checksum_file"

    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$(dirname "$file")" && sha256sum -c "$(basename "$checksum_file")")
    elif command -v shasum >/dev/null 2>&1; then
        expected="$(cut -d ' ' -f1 "$checksum_file")"
        actual="$(shasum -a 256 "$file" | cut -d ' ' -f1)"
        [ "$expected" = "$actual" ] || {
            echo "SHA256 mismatch for $(basename "$file")" >&2
            exit 1
        }
    else
        echo "Need sha256sum or shasum to verify the download" >&2
        exit 1
    fi
}

require_cmd curl
require_cmd mktemp
require_cmd sed

os="$(uname -s)"
arch="$(uname -m)"

case "${os}:${arch}" in
Linux:x86_64 | Linux:amd64)
    platform="linux"
    target="x86_64-unknown-linux-gnu"
    archive_format="tar.gz"
    binary_name="h5v"
    ;;
Darwin:x86_64)
    platform="macos"
    target="x86_64-apple-darwin"
    archive_format="tar.gz"
    binary_name="h5v"
    ;;
Darwin:arm64 | Darwin:aarch64)
    platform="macos"
    target="aarch64-apple-darwin"
    archive_format="tar.gz"
    binary_name="h5v"
    ;;
Linux:arm64 | Linux:aarch64)
    echo "Linux ARM64 installers are not published yet." >&2
    exit 1
    ;;
MINGW*:x86_64 | MINGW*:amd64 | MSYS*:x86_64 | MSYS*:amd64 | CYGWIN*:x86_64 | CYGWIN*:amd64)
    platform="windows"
    target="x86_64-pc-windows-msvc"
    archive_format="zip"
    binary_name="h5v.exe"
    ;;
MINGW*:arm64 | MINGW*:aarch64 | MSYS*:arm64 | MSYS*:aarch64 | CYGWIN*:arm64 | CYGWIN*:aarch64)
    echo "Windows ARM64 installers are not published yet." >&2
    exit 1
    ;;
*)
    echo "Unsupported platform: ${os} ${arch}" >&2
    exit 1
    ;;
esac

if [ -z "$INSTALL_DIR" ]; then
    INSTALL_DIR="$(default_install_dir "$platform")"
fi
if [ "$platform" = windows ]; then
    INSTALL_DIR="$(to_shell_path "$INSTALL_DIR")"
fi
case "$INSTALL_DIR" in
/* | [A-Za-z]:[\\/]*) ;;
*) INSTALL_DIR="$(pwd -P)/$INSTALL_DIR" ;;
esac

if [ -n "$VERSION" ]; then
    version="$(normalize_version "$VERSION")"
    tag="v${version}"
else
    tag="$(latest_tag)"
    version="$(normalize_version "$tag")"
fi

archive="h5v-${target}-v${version}.${archive_format}"
checksum="${archive}.sha256"
archive_url="https://github.com/${REPO}/releases/download/${tag}/${archive}"
checksum_url="https://github.com/${REPO}/releases/download/${tag}/${checksum}"

if [ "$DRY_RUN" -eq 1 ]; then
    printf 'Repository: %s\nVersion: %s\nTarget: %s\nInstall dir: %s\nArchive URL: %s\n' \
        "$REPO" "$version" "$target" "$INSTALL_DIR" "$archive_url"
    exit 0
fi

tmpdir="$(mktemp -d)"
cleanup() {
    rm -rf "$tmpdir"
}
trap cleanup EXIT INT HUP TERM

archive_path="${tmpdir}/${archive}"
checksum_path="${tmpdir}/${checksum}"

curl -fsSL "$archive_url" -o "$archive_path"
curl -fsSL "$checksum_url" -o "$checksum_path"
verify_sha256 "$archive_path" "$checksum_path"

case "$archive_format" in
tar.gz)
    require_cmd tar
    tar -xzf "$archive_path" -C "$tmpdir"
    ;;
zip)
    if tar -tf "$archive_path" >/dev/null 2>&1; then
        tar -xf "$archive_path" -C "$tmpdir"
    elif command -v unzip >/dev/null 2>&1; then
        unzip -q "$archive_path" -d "$tmpdir"
    elif command -v bsdtar >/dev/null 2>&1; then
        bsdtar -xf "$archive_path" -C "$tmpdir"
    else
        echo "Need tar, unzip, or bsdtar to extract ${archive}" >&2
        exit 1
    fi
    ;;
esac

mkdir -p "$INSTALL_DIR"
cp "${tmpdir}/h5v-${target}-v${version}/${binary_name}" "${INSTALL_DIR}/${binary_name}"
if [ "$platform" != "windows" ]; then
    chmod 755 "${INSTALL_DIR}/${binary_name}"
fi

finish_install
