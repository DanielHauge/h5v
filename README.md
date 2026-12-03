<div class="oranda-hide">
<p align="center" class="hide-">
  <img src="https://raw.githubusercontent.com/DanielHauge/h5v/main/docs/src/assets/banner.png" alt="h5v banner with logo and title" />
</p>
</div>

# h5v

> **A terminal-first HDF5 explorer for charts, matrices, images, compound schemas, and scripted workflows.**

```bash
curl -fsSL https://raw.githubusercontent.com/DanielHauge/h5v/main/install.sh | sh
```

The shell installer supports Linux, macOS, and POSIX-style Windows shells such as Git Bash, MSYS2, and Cygwin.

`h5v` is a Rust TUI for inspecting HDF5 files: browse the tree, preview charts, matrices, heatmaps, images, and compound schemas, edit attributes in write mode, and automate startup with scripts. CSV, TSV, XLSX, and Parquet files are imported into cached HDF5 snapshots so they use the same workflows.

See [Parquet import](https://danielhauge.github.io/h5v/book/parquet-import.html) for stored metadata, naming rules, and preview limits.

<div class="oranda-hide">

## What it looks like

| Charts                                                                                                     | Heatmap                                                                                             | Images                                                                                              |
| ---------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| ![Chart preview](https://raw.githubusercontent.com/DanielHauge/h5v/main/docs/src/assets/chart.jpg)         | ![Heatmap view](https://raw.githubusercontent.com/DanielHauge/h5v/main/docs/src/assets/heatmap.png) | ![Image preview](https://raw.githubusercontent.com/DanielHauge/h5v/main/docs/src/assets/images.jpg) |
| Multichart                                                                                                 | Commands                                                                                            | Help                                                                                                |
| ![Multichart view](https://raw.githubusercontent.com/DanielHauge/h5v/main/docs/src/assets/multi-chart.jpg) | ![Command mode](https://raw.githubusercontent.com/DanielHauge/h5v/main/docs/src/assets/cmd.jpg)     | ![Help overlay](https://raw.githubusercontent.com/DanielHauge/h5v/main/docs/src/assets/help.jpg)    |

</div>

## Quick start

```bash
curl -fsSL https://raw.githubusercontent.com/DanielHauge/h5v/main/examples/h5v-example.h5 -o h5v-example.h5
h5v h5v-example.h5
```

Open tabular data directly:

```bash
h5v data.csv
h5v reference.h5 experiment.tsv
h5v workbook.xlsx metrics.parquet
```

Open a file that may be in use elsewhere, or enable edits:

```bash
h5v --read-mode auto live-data.h5
h5v -w h5v-example.h5
```

`--read-mode auto` tries standard read-only access, SWMR, then a copied snapshot. Use `--compatibility` when your terminal has problems with icons, line drawing, or graphics previews.

Run the bundled walkthrough:

```bash
h5v examples/h5v-example.h5 --script examples/h5v-example.h5v
```

## Installation

| Method | Command |
| --- | --- |
| Shell installer | `curl -fsSL https://raw.githubusercontent.com/DanielHauge/h5v/main/install.sh \| sh` |
| PowerShell installer | `irm https://raw.githubusercontent.com/DanielHauge/h5v/main/install.ps1 \| iex` |
| Homebrew | `brew tap DanielHauge/h5v https://github.com/DanielHauge/h5v.git && brew install h5v` |
| Scoop | `scoop bucket add h5v https://github.com/DanielHauge/h5v && scoop install h5v/h5v` |
| Debian package | Download `h5v_<version>_amd64.deb` from [Releases](https://github.com/DanielHauge/h5v/releases), then `sudo apt install ./h5v_<version>_amd64.deb` |
| cargo-binstall | `cargo binstall h5v` |
| Build from source | `cargo install --locked h5v` |

The recommended installers do not use sudo or request elevation. On Linux, macOS, and WSL, the shell installer chooses `/usr/local/bin` only when writable and already on `PATH`; otherwise it uses `~/.local/bin`. Explicit install-directory overrides are preserved. If needed, it offers a default-no terminal prompt before updating Bash or zsh startup files; unattended installs and other shells get manual instructions instead.

On Windows, PowerShell and Git Bash/MSYS2/Cygwin default to `%LOCALAPPDATA%\Programs\h5v\bin` and append it to Windows **User** PATH, not machine PATH. Existing terminal processes may still need manual activation; a new tab does not always refresh the environment.

To skip persistent PATH changes and the shell prompt:

```bash
curl -fsSL https://raw.githubusercontent.com/DanielHauge/h5v/main/install.sh | sh -s -- --no-modify-path
```

For PowerShell options, download the script and run `.\install.ps1 -NoModifyPath`; do not pass script parameters to `iex`. A piped shell installer cannot change its parent shell's PATH. Follow the installer's quoted full-path/session commands if PATH setup is required or fails; optional PATH setup failure leaves the installed binary intact. See the [installation guide](https://danielhauge.github.io/h5v/book/installation.html) for startup files, options, and recovery.

For a source build on Ubuntu 22.04:

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential cmake pkg-config libfontconfig1-dev libfreetype6-dev libexpat1-dev
cargo install --locked h5v
```

Other Linux distributions need equivalent compiler, CMake, `pkg-config`, and fontconfig/freetype/expat development packages. See the [installation guide](https://danielhauge.github.io/h5v/book/installation.html) for platform details.

## Configuration and documentation

Run `:configure` inside h5v to open `init.lua`; `:configure reset` regenerates the default scaffold. Use `--config <PATH>` for another configuration file, and `--init-plugin <PATH>` to create a plugin scaffold.

Press `?` in h5v for the current commands, keybindings, health checks, and customization help. The full guide is at [danielhauge.github.io/h5v/book](https://danielhauge.github.io/h5v/book/).
