# Installer PATH policy: source rationale

This records the agreed installer policy, not a claim that every platform supplies a working PATH automatically. **Standards**, **conventions**, and **runtime guarantees** differ.

## Unix and shell startup

- **Specification:** [XDG Base Directory Specification](https://specifications.freedesktop.org/basedir/latest/#variables) says user executables may live in `~/.local/bin` and distributions *should* include it in PATH. This is not a guarantee for an existing session; it defines no `XDG_BIN_HOME`.
- **Filesystem standard:** [FHS §4.9](https://refspecs.linuxfoundation.org/FHS_3.0/fhs/ch04s09.html) reserves `/usr/local` for locally installed software. It guarantees neither user write permission nor PATH membership. Choosing `/usr/local/bin` only when both writable and already on PATH, otherwise `~/.local/bin`, is h5v policy, not an FHS requirement. macOS uses the same h5v policy without assuming FHS compliance.
- **Documented startup behavior:** [Bash startup files](https://www.gnu.org/software/bash/manual/html_node/Bash-Startup-Files.html) distinguish interactive non-login `~/.bashrc` from login shells, which read the first readable file among `~/.bash_profile`, `~/.bash_login`, and `~/.profile`. h5v proposes `.bashrc` plus the first existing login file, creating `.profile` if absent; existing is not a guarantee of readable or executed.
- **Documented startup behavior:** [zsh startup files](https://zsh.sourceforge.io/Doc/Release/Files.html#Startup_002fShutdown-Files) place interactive configuration in `$ZDOTDIR/.zshrc`, with HOME as the fallback when ZDOTDIR is unset. h5v uses `${ZDOTDIR:-$HOME}/.zshrc`. Startup options or later configuration may still affect PATH.
- **Execution guarantee:** [POSIX shell execution environment](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_13) isolates a child/subshell environment from its parent. A `curl | sh` installer cannot activate PATH in the calling shell.

Consequently, h5v asks default-no consent through a terminal, never stdin, before changing Unix Bash/zsh files; it skips unattended prompts and gives other shells manual instructions. Proposed files are shown first. Appends preserve content and command precedence, avoid duplicate entries, and respect `--no-modify-path`. Startup-file changes affect only shells that actually read them.

## Windows persistence versus process activation

- **Documented user-install location:** [Windows known folders](https://learn.microsoft.com/en-us/windows/win32/shell/knownfolderid#constants) describes `FOLDERID_UserProgramFiles` under `%LOCALAPPDATA%\Programs`. h5v's `h5v\bin` subdirectory is an application convention, not a Windows requirement.
- **Documented scope:** [PowerShell environment variables](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_environment_variables) distinguish Process, User, and Machine environments. [Environment.SetEnvironmentVariable](https://learn.microsoft.com/en-us/dotnet/api/system.environment.setenvironmentvariable) supports Windows user persistence separately from process changes. User PATH registration does not rewrite existing processes' environments. A new tab may inherit a terminal application's stale environment.
- **Implementation caution:** [`setx`](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/setx) documents a 1,024-character assignment limit and expansion of variable references. Avoid `setx` for PATH updates; preserve existing User PATH entries rather than copying the merged process PATH into User PATH.
- **Compatibility layer, not Linux:** [Git for Windows technical overview](https://gitforwindows.org/technical-overview.html) explains its MSYS2-based Bash environment. Native Windows installation and User PATH registration remain distinct from POSIX-shell activation.
- **Path translation and filtering:** [MSYS2 filesystem paths](https://www.msys2.org/docs/filesystem-paths/) explains Unix/Windows path conversion. [MSYS2 environments](https://www.msys2.org/docs/environments/) documents environment-dependent PATH construction and filtering. Windows User PATH registration therefore does not guarantee discoverability in every MSYS2 session; provide a shell-form full path and manual activation. Cygwin likewise needs its own shell-form recovery path rather than assuming a Git Bash path spelling.
- **Separate environment:** [WSL interop settings](https://learn.microsoft.com/en-us/windows/wsl/wsl-config#interop-settings) allow Windows PATH inheritance to be disabled through `appendWindowsPath`. WSL follows h5v's Linux install policy, not the Windows-native policy.

h5v defaults to Windows **User**, never Machine, PATH registration in native PowerShell and Windows Git Bash/MSYS2/Cygwin. `-NoModifyPath` / `--no-modify-path` opt out. Append without overriding earlier commands; do not elevate.

## Outcome contract

Binary installation and PATH setup are separate outcomes: installed-and-ready versus installed-with-PATH-setup-required/failed. Optional configuration failure must retain the binary and show correctly quoted full-path and session recovery commands. Neither filesystem conventions nor persistent environment writes guarantee that bare `h5v` selects the new binary in an existing shell.
