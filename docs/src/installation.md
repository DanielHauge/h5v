# Installation

## Recommended: shell installer

Linux and macOS can install the latest release directly from GitHub:

```bash
curl -fsSL https://raw.githubusercontent.com/DanielHauge/h5v/main/install.sh | sh
```

The shell installer also works in Git Bash, MSYS2, and Cygwin on Windows. Neither installer uses sudo or requests elevation.

On Linux, macOS, and WSL, it chooses `/usr/local/bin` only when writable **and already on `PATH`**; otherwise it uses `~/.local/bin`. `--install-dir PATH` or `H5V_INSTALL_DIR` overrides that choice.

Pass options through `sh -s --`, for example:

```bash
curl -fsSL https://raw.githubusercontent.com/DanielHauge/h5v/main/install.sh | sh -s -- --no-modify-path
```

Other options are `--version VERSION`, `--install-dir PATH`, `--repo OWNER/REPO`, and `--dry-run`.

### PATH setup on Unix

If the install directory is missing from PATH, the installer shows the exact startup files it proposes to edit and asks for **default-no** consent through an interactive terminal, never stdin. Unattended installs skip the prompt and get manual instructions. With consent:

- Bash: update `~/.bashrc` and the first existing file among `~/.bash_profile`, `~/.bash_login`, and `~/.profile`; create `~/.profile` if none exists.
- zsh: update `${ZDOTDIR:-$HOME}/.zshrc`.
- Other shells: manual setup only.

Updates preserve existing contents, avoid duplicate entries, and append rather than prepend the install directory. An earlier `h5v` on PATH still takes precedence. `--no-modify-path` disables persistent PATH writes and the prompt.

`curl | sh` cannot change the calling shell's environment. The installer distinguishes **installed and ready** from **installed, PATH setup required/failed**; optional PATH setup failure does not remove the binary. Use the exact quoted commands printed by the installer, or, for the default per-user Unix location:

```bash
"$HOME/.local/bin/h5v" --help
# Activate for this shell session only:
export PATH="${PATH:+$PATH:}$HOME/.local/bin"
```

For a custom location, substitute the actual directory, keeping it quoted. For persistent manual setup, append the corresponding export to the startup file your shell reads. Future shells must read that file; existing sessions are unchanged.

## Other install paths

### PowerShell

```powershell
irm https://raw.githubusercontent.com/DanielHauge/h5v/main/install.ps1 | iex
```

To pass options, download and invoke the script instead of passing parameters to `iex`:

```powershell
Invoke-WebRequest https://raw.githubusercontent.com/DanielHauge/h5v/main/install.ps1 -OutFile .\install.ps1
.\install.ps1 -NoModifyPath
# Optional directory override:
.\install.ps1 -InstallDir 'C:\Tools\h5v' -NoModifyPath
```

`H5V_INSTALL_DIR` also overrides the destination. Other options are `-Version VERSION`, `-Repo OWNER/REPO`, and `-DryRun`.

### Windows PATH and activation

PowerShell and the shell installer under Git Bash, MSYS2, or Cygwin default to `%LOCALAPPDATA%\Programs\h5v\bin`. They register the install directory in Windows **User** PATH, never machine PATH, preserving existing entries and appending without duplicates. Use `-NoModifyPath` (PowerShell) or `--no-modify-path` (shell) to disable persistent changes.

User PATH registration is not the same as updating a running shell. PowerShell can update the session in which the script runs; a separate PowerShell process cannot update its parent. Likewise, the shell installer cannot update its calling Git Bash/MSYS2/Cygwin session. MSYS2 may filter inherited Windows PATH, so registration alone may not expose `h5v` there. WSL uses the Linux policy, not Windows User PATH registration.

Use the installer's quoted full-path or session command if PATH setup is required or fails. For the default PowerShell location:

```powershell
& "$env:LOCALAPPDATA\Programs\h5v\bin\h5v.exe" --help
# Activate for this PowerShell session only:
$env:Path += ";$env:LOCALAPPDATA\Programs\h5v\bin"
```

For Git Bash/MSYS2/Cygwin, use the printed shell-form directory (for example, `'/c/Users/Your Name/AppData/Local/Programs/h5v/bin/h5v.exe' --help` in Git Bash), or append that directory to your session PATH. An earlier `h5v` retains precedence. If persistent registration fails, the binary remains installed: use its full path, or add the install directory through Windows' user environment-variable settings.

Already-running terminals and applications can retain an old environment; even a fresh tab may inherit it. Restart the terminal application from an environment with the updated PATH, or activate the current session explicitly.

### Homebrew

```bash
brew tap DanielHauge/h5v https://github.com/DanielHauge/h5v.git
brew install h5v
```

### Scoop

```powershell
scoop bucket add h5v https://github.com/DanielHauge/h5v
scoop install h5v/h5v
```

### Debian package

Download `h5v_<version>_amd64.deb` from [GitHub Releases](https://github.com/DanielHauge/h5v/releases), then install it on Debian-family amd64 systems:

```bash
sudo apt install ./h5v_<version>_amd64.deb
```

### Prebuilt binaries with cargo-binstall

```bash
cargo binstall h5v
```

On Linux, prebuilt release binaries are the recommended path for most users. They target a GNU libc baseline compatible with Ubuntu 22.04 and newer.

### Build from source

```bash
cargo install h5v
```

`cargo install h5v` builds from the published crates.io source package, so it does not require a Git checkout.

Validated Ubuntu 22.04 prerequisites:

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential cmake pkg-config libfontconfig1-dev libfreetype6-dev libexpat1-dev
```

After those packages are installed, run:

```bash
cargo install h5v
```

Other Linux distributions need the equivalent compiler toolchain, CMake, `pkg-config`, and `fontconfig`/`freetype`/`expat` development headers.

## Terminal graphics

h5v works in plain terminals, but image and chart previews look best with a real graphics protocol such as Kitty.

Links:

- Kitty graphics protocol: <https://sw.kovidgoyal.net/kitty/graphics-protocol/>
- ratatui-image: <https://github.com/ratatui/ratatui-image>
- terminal support gallery: <https://benjajaja.github.io/ratatui-image-screenshots/>

If graphics probing causes trouble:

```bash
h5v --no-terminal-graphics path/to/file.h5
```

That disables graphics probing and uses the safer text-only path.

## Compatibility mode

If your terminal also struggles with icons or line drawing:

```bash
h5v --compatibility path/to/file.h5
```

This switches to simpler symbols and disables terminal graphics probing.

You can also enable it with `H5V_COMPATIBILITY_MODE` or `h5v.compatibility = true`.

```bash
H5V_COMPATIBILITY_MODE=true h5v path/to/file.h5
H5V_COMPATIBILITY_MODE=off h5v path/to/file.h5
```

Precedence:

1. `--compatibility`
2. `h5v.compatibility`
3. `H5V_COMPATIBILITY_MODE`
4. default `false`

For config details, see [Configuration and theming](./configuration.md). For display problems, see [Troubleshooting and limits](./troubleshooting.md).

To make the environment variable permanent:

```bash
# ~/.bashrc or ~/.zshrc
export H5V_COMPATIBILITY_MODE=true
```

```fish
# ~/.config/fish/config.fish
set -gx H5V_COMPATIBILITY_MODE true
```

Invalid values are rejected.

## Write mode

h5v opens files read-only unless you pass `-w`:

```bash
h5v -w path/to/file.h5
```

Without `-w`, edit actions report that the file must be reopened in write mode.
