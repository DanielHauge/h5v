"""Offline installer contract tests; all writable state is under a temporary HOME."""

import hashlib
import io
import json
import os
from pathlib import Path
import pty
import select
import shutil
import signal
import subprocess
import tarfile
import tempfile
import time
import unittest
import zipfile


INSTALLER = Path(__file__).resolve().parents[1] / "install.sh"
TOOLS = ("curl", "uname", "mktemp", "sed", "dirname", "tr", "mv", "sha256sum", "shasum", "cut",
         "basename", "tar", "gzip", "mkdir", "cp", "chmod", "rm", "grep", "unzip")


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="h5v-install-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.tools = self.root / "tools"
        self.tools.mkdir()
        for name in TOOLS:
            command = shutil.which(name)
            if command:
                (self.tools / name).symlink_to(command)
        self.env = dict(os.environ, HOME=str(self.home), SHELL="/bin/bash",
                        PATH=str(self.tools), TMPDIR=str(self.root), FAKE_OS="Linux", PS_FAIL="0")
        for name in ("H5V_INSTALL_DIR", "H5V_REPO", "ZDOTDIR", "LOCALAPPDATA",
                     "USERPROFILE"):
            self.env.pop(name, None)
        self.fixture = self.root / "releases"
        self.fixture.mkdir()
        self.make_release("x86_64-unknown-linux-gnu", "tar.gz", "h5v")
        self.make_release("x86_64-pc-windows-msvc", "zip", "h5v.exe")
        self.env["FIXTURES"] = str(self.fixture)
        self.script("uname", '#!/bin/sh\ncase "$1" in -s) echo "${FAKE_OS:-Linux}";; -m) echo x86_64;; esac\n')
        self.script("curl", """#!/bin/sh
for arg do
    case "$arg" in
    https:*) url="$arg" ;;
    esac
done
case "$url" in
*/latest) printf 'https://github.com/fixture/repo/releases/tag/v1.2.3'; exit ;;
esac
while [ "$#" -gt 0 ]; do
    if [ "$1" = -o ]; then cp "$FIXTURES/${url##*/}" "$2"; exit; fi
    shift
done
exit 1
""")

    def script(self, name, content):
        path = self.tools / name
        if path.is_symlink():
            path.unlink()
        path.write_text(content)
        path.chmod(0o755)

    def make_release(self, target, extension, binary):
        stem = f"h5v-{target}-v1.2.3"
        archive = self.fixture / f"{stem}.{extension}"
        payload = b"#!/bin/sh\nprintf 'fixture h5v\\n'\n"
        if extension == "zip":
            with zipfile.ZipFile(archive, "w") as output:
                output.writestr(f"{stem}/{binary}", payload)
        else:
            with tarfile.open(archive, "w:gz") as output:
                info = tarfile.TarInfo(f"{stem}/{binary}")
                info.mode = 0o755
                info.size = len(payload)
                output.addfile(info, io.BytesIO(payload))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        archive.with_name(archive.name + ".sha256").write_text(f"{digest}  {archive.name}\n")

    def run_installer(self, *args, env=None, terminal_answer=None):
        environment = dict(self.env)
        environment.update(env or {})
        command = ["/bin/sh", str(INSTALLER), "--version", "1.2.3", *args]
        if terminal_answer is None:
            # Start a new session so tests never inherit the developer's /dev/tty.
            result = subprocess.run(command, env=environment, input="y\n", text=True,
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                    start_new_session=True, timeout=15)
            self.assertEqual(result.returncode, 0, result.stdout)
            return result.stdout
        master, slave = pty.openpty()

        def controlling_terminal():
            import fcntl
            import termios
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        process = subprocess.Popen(command, env=environment, stdin=subprocess.PIPE,
                                   stdout=slave, stderr=slave, preexec_fn=controlling_terminal)
        os.close(slave)
        output = bytearray()
        answered = False
        deadline = time.monotonic() + 15
        try:
            while time.monotonic() < deadline:
                readable, _, _ = select.select([master], [], [], 0.1)
                if readable:
                    try:
                        chunk = os.read(master, 65536)
                    except OSError:
                        break
                    if not chunk:
                        break
                    output.extend(chunk)
                    if b"[y/N]" in output and not answered:
                        os.write(master, terminal_answer)
                        answered = True
                if process.poll() is not None and not readable:
                    break
            process.wait(timeout=2)
        finally:
            if process.poll() is None:
                process.send_signal(signal.SIGKILL)
                process.wait()
            os.close(master)
            process.stdin.close()
        text = output.decode(errors="replace")
        self.assertEqual(process.returncode, 0, text)
        return text

    def test_default_requires_usr_local_on_inherited_path(self):
        output = self.run_installer("--dry-run")
        self.assertIn(f"Install dir: {self.home}/.local/bin", output)
        self.assertFalse((self.home / ".local").exists())
        with_local = str(self.tools) + ":/usr/local/bin"
        output = self.run_installer("--dry-run", env={"PATH": with_local})
        expected = "/usr/local/bin" if os.access("/usr/local/bin", os.W_OK) else str(self.home / ".local/bin")
        self.assertIn(f"Install dir: {expected}", output)

    def test_arbitrary_writable_path_not_selected(self):
        arbitrary = self.root / "other-bin"
        arbitrary.mkdir()
        output = self.run_installer("--dry-run", env={"PATH": f"{arbitrary}:{self.tools}"})
        self.assertIn(f"Install dir: {self.home}/.local/bin", output)

    def test_macos_uses_the_same_target_policy(self):
        output = self.run_installer("--dry-run", env={"FAKE_OS": "Darwin"})
        self.assertIn("Target: x86_64-apple-darwin", output)
        self.assertIn(f"Install dir: {self.home}/.local/bin", output)

    def test_relative_override_has_an_absolute_direct_invocation(self):
        output = self.run_installer("--dry-run", "--install-dir", ".")
        self.assertIn(f"Install dir: {Path.cwd()}/.", output)

    def test_explicit_overrides_and_quoted_invocation(self):
        target = self.home / "space ' quote $ ; [bin]"
        output = self.run_installer("--install-dir", str(target),
                                    env={"H5V_INSTALL_DIR": str(self.root / "ignored")})
        self.assertTrue((target / "h5v").is_file())
        invocation = next(line.removeprefix("Run directly: ") for line in output.splitlines()
                          if line.startswith("Run directly: "))
        result = subprocess.run(["/bin/sh", "-c", invocation], capture_output=True, text=True)
        self.assertEqual(result.stdout, "fixture h5v\n")
        self.assertIn("No interactive terminal", output)
        self.assertFalse((self.home / ".bashrc").exists())
        target2 = self.home / "env target"
        self.run_installer(env={"H5V_INSTALL_DIR": str(target2)})
        self.assertTrue((target2 / "h5v").exists())

    def test_session_command_preserves_order_and_deduplicates(self):
        target = self.home / "space ' quote $ ; bin"
        output = self.run_installer("--install-dir", str(target), "--no-modify-path")
        command = next(line.strip() for line in output.splitlines() if line.startswith("  case "))
        code = command + "\n" + command + '\nprintf "%s" "$PATH"'
        result = subprocess.run(["/bin/sh", "-c", code], env=self.env,
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, f"{self.tools}:{target}")

    def test_ready_and_shadowed_are_binary_lookups(self):
        target = self.home / ".local/bin"
        target.mkdir(parents=True)
        path = f"{self.tools}:{target}"
        output = self.run_installer("--no-modify-path", env={"PATH": path})
        self.assertIn("Ready: h5v resolves to the installed binary", output)
        self.script("h5v", "#!/bin/sh\nexit 0\n")
        output = self.run_installer("--no-modify-path", env={"PATH": path})
        self.assertIn("Existing h5v shadows this installation", output)
        self.assertIn(str(self.tools / "h5v"), output)
        self.assertNotIn("Ready:", output)

    def test_unknown_and_unset_shell_manual_only(self):
        for shell in ("/bin/fish", ""):
            output = self.run_installer(env={"SHELL": shell}, terminal_answer=b"y\n")
            self.assertIn("Unknown shell hint", output)
            self.assertNotIn("[y/N]", output)
            self.assertNotIn("export PATH=", output)
            self.assertFalse((self.home / ".profile").exists())
        self.env.pop("SHELL")
        output = self.run_installer()
        # Some /bin/sh implementations initialize SHELL from the passwd entry.
        self.assertIn("Installed h5v", output)

    def test_unattended_stdin_is_not_consent(self):
        output = self.run_installer()
        self.assertIn("No interactive terminal", output)
        self.assertFalse((self.home / ".bashrc").exists())

    def test_no_modify_and_dryrun_never_prompt_or_write_configs(self):
        for arguments in (("--no-modify-path",), ("--dry-run",)):
            output = self.run_installer(*arguments, terminal_answer=b"y\n")
            self.assertNotIn("[y/N]", output)
            self.assertFalse((self.home / ".bashrc").exists())
            self.assertFalse((self.home / ".profile").exists())

    def test_decline_default_no_and_terminal_eof(self):
        for answer in (b"n\n", b"\n", b"\x04"):
            output = self.run_installer(terminal_answer=answer)
            self.assertIn("Persistent PATH setup declined", output)
            self.assertFalse((self.home / ".bashrc").exists())
            self.assertTrue((self.home / ".local/bin/h5v").exists())

    def test_bash_setup_preserves_contents_and_is_idempotent(self):
        bashrc = self.home / ".bashrc"
        profile = self.home / ".profile"
        # Deliberately no trailing newline; do not execute the existing rc.
        bashrc.write_text("printf BAD > \"$HOME/rc-was-sourced\"")
        profile.write_text("# existing login")
        target = self.home / "space ' quote $ ; [bin]"
        args = ("--install-dir", str(target))
        output = self.run_installer(*args, terminal_answer=b"y\n")
        self.assertIn(str(profile), output)
        self.assertIn("PATH setup saved", output)
        self.assertFalse((self.home / ".bash_profile").exists())
        self.assertFalse((self.home / "rc-was-sourced").exists())
        first = (bashrc.read_bytes(), profile.read_bytes())
        self.assertTrue(first[0].startswith(b"printf BAD"))
        self.assertTrue(first[1].startswith(b"# existing login\n"))
        self.run_installer(*args, terminal_answer=b"yes\n")
        self.assertEqual(first, (bashrc.read_bytes(), profile.read_bytes()))
        result = subprocess.run(["/bin/sh", "-c", '. "$HOME/.profile"; . "$HOME/.profile"; printf "%s" "$PATH"'],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.stdout, f"{self.tools}:{target}")

    def test_bash_login_selection(self):
        for name in (".bash_login", ".bash_profile"):
            (self.home / name).write_text(f"# {name}\n")
        (self.home / ".profile").write_text("# untouched\n")
        self.run_installer(terminal_answer=b"y\n")
        self.assertIn("h5v installer", (self.home / ".bash_profile").read_text())
        self.assertEqual((self.home / ".bash_login").read_text(), "# .bash_login\n")
        self.assertEqual((self.home / ".profile").read_text(), "# untouched\n")
        (self.home / ".bash_profile").unlink()
        self.run_installer(terminal_answer=b"y\n")
        self.assertIn("h5v installer", (self.home / ".bash_login").read_text())

    def test_bash_creates_profile_not_bash_profile(self):
        self.run_installer(terminal_answer=b"Y\n")
        self.assertTrue((self.home / ".profile").exists())
        self.assertFalse((self.home / ".bash_profile").exists())

    def test_zsh_uses_zdotdir_and_is_idempotent(self):
        zdotdir = self.home / "zsh ' config"
        zdotdir.mkdir()
        config = zdotdir / ".zshrc"
        config.write_text("# keep me")
        env = {"SHELL": "/usr/bin/zsh", "ZDOTDIR": str(zdotdir)}
        output = self.run_installer(env=env, terminal_answer=b"y\n")
        self.assertIn(str(zdotdir).split("'")[0], output)
        self.assertIn("  rehash", output)
        first = config.read_bytes()
        self.run_installer(env=env, terminal_answer=b"y\n")
        self.assertEqual(first, config.read_bytes())
        self.assertFalse((self.home / ".zshrc").exists())
        self.assertFalse((self.home / ".profile").exists())

    def test_zsh_default_location(self):
        self.run_installer(env={"SHELL": "/bin/zsh"}, terminal_answer=b"y\n")
        self.assertTrue((self.home / ".zshrc").exists())

    def test_actual_bash_startup_reads_generated_config(self):
        bash = shutil.which("bash")
        if not bash:
            self.skipTest("bash is not installed")
        target = self.home / "bash ' startup $ ; [bin]"
        self.run_installer("--install-dir", str(target), env={"SHELL": bash},
                           terminal_answer=b"y\n")
        # Isolated HOME and an explicit rcfile never select the user's real rc.
        result = subprocess.run(
            [bash, "--noprofile", "--rcfile", str(self.home / ".bashrc"), "-ic",
             'command -v h5v; h5v; printf "%s\\n" "$PATH"'],
            env=self.env, capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(),
                         [str(target / "h5v"), "fixture h5v", f"{self.tools}:{target}"])

    def test_actual_zsh_startup_reads_generated_config(self):
        zsh = shutil.which("zsh")
        if not zsh:
            self.skipTest("zsh is not installed")
        target = self.home / "zsh ' startup $ ; [bin]"
        zdotdir = self.home / "isolated zsh"
        zdotdir.mkdir()
        environment = dict(self.env, SHELL=zsh, ZDOTDIR=str(zdotdir))
        self.run_installer("--install-dir", str(target), env=environment,
                           terminal_answer=b"y\n")
        # -d disables optional global rc files; ZDOTDIR selects only our fixture.
        result = subprocess.run(
            [zsh, "-d", "-ic", 'command -v h5v; h5v; printf "%s\\n" "$PATH"'],
            env=environment, capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(),
                         [str(target / "h5v"), "fixture h5v", f"{self.tools}:{target}"])

    def test_invalid_config_preserves_everything_and_binary(self):
        (self.home / ".bashrc").write_text("# unchanged\n")
        (self.home / ".profile").mkdir()
        output = self.run_installer(terminal_answer=b"y\n")
        self.assertIn("WARNING: PATH setup failed", output)
        self.assertEqual((self.home / ".bashrc").read_text(), "# unchanged\n")
        self.assertTrue((self.home / ".profile").is_dir())
        self.assertTrue((self.home / ".local/bin/h5v").exists())
        self.assertFalse(list(self.home.glob(".h5v-*")))

    def test_second_file_replace_failure_rolls_back_first_file(self):
        for name in (".bashrc", ".profile"):
            (self.home / name).write_text(f"# original {name}\n")
        real_mv = shutil.which("mv")
        self.env["REAL_MV"] = real_mv
        self.script("mv", """#!/bin/sh
case "$1:$3" in
-f:*/.profile)
    case "$2" in */.h5v-path.*) exit 1 ;; esac ;;
esac
exec "$REAL_MV" "$@"
""")
        output = self.run_installer(terminal_answer=b"y\n")
        self.assertIn("WARNING: PATH setup failed", output)
        for name in (".bashrc", ".profile"):
            self.assertEqual((self.home / name).read_text(), f"# original {name}\n")
        self.assertFalse(list(self.home.glob(".h5v-*")))

    def test_symlink_and_nonwritable_configs_are_not_edited(self):
        destination = self.root / "untouched"
        destination.write_text("# unchanged\n")
        config = self.home / ".bashrc"
        config.symlink_to(destination)
        output = self.run_installer(terminal_answer=b"y\n")
        self.assertIn("WARNING: PATH setup failed", output)
        self.assertEqual(destination.read_text(), "# unchanged\n")
        self.assertTrue(config.is_symlink())
        config.unlink()
        config.write_text("# read only\n")
        config.chmod(0o444)
        if not os.access(config, os.W_OK):
            output = self.run_installer(terminal_answer=b"y\n")
            self.assertIn("WARNING: PATH setup failed", output)
            self.assertEqual(config.read_text(), "# read only\n")

    def windows(self, powershell=True):
        local = self.home / "native local"
        self.env.update(FAKE_OS="MINGW64_NT-10.0", LOCALAPPDATA=str(local),
                        NATIVE_LOG=str(self.root / "powershell.json"))
        self.script("cygpath", """#!/bin/sh
case "$1" in
-aw) printf 'C:\\\\Users\\\\Space O\\047Brien\\\\AppData\\\\Local\\\\Programs\\\\h5v\\\\bin\\n' ;;
-u) printf '%s\\n' "$2" ;;
*) exit 1 ;;
esac
""")
        if powershell:
            # Record the exact argument vector/environment, without executing Windows code.
            self.script("powershell.exe", f"""#!{os.sys.executable}
import json, os, sys
with open(os.environ["NATIVE_LOG"], "w") as output:
    json.dump({{"argv": sys.argv[1:], "directory": os.environ["H5V_NATIVE_INSTALL_DIR"]}}, output)
sys.exit(int(os.environ.get("PS_FAIL", "0")))
""")
        return local / "Programs/h5v/bin"

    def test_windows_native_default_and_safe_payload(self):
        target = self.windows()
        output = self.run_installer()
        self.assertTrue((target / "h5v.exe").exists())
        self.assertIn("Native Windows User PATH is configured", output)
        recorded = json.loads((self.root / "powershell.json").read_text())
        self.assertEqual(recorded["directory"], r"C:\Users\Space O'Brien\AppData\Local\Programs\h5v\bin")
        payload = recorded["argv"][-1]
        self.assertNotIn(recorded["directory"], payload)
        self.assertIn('$env:H5V_NATIVE_INSTALL_DIR', payload)
        self.assertIn('[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Environment")', payload)
        self.assertIn('[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames', payload)
        self.assertIn('$key.GetValueKind("Path")', payload)
        self.assertIn('[Microsoft.Win32.RegistryValueKind]::String', payload)
        self.assertIn('[Microsoft.Win32.RegistryValueKind]::ExpandString', payload)
        self.assertIn('$old -isnot [string]', payload)
        self.assertIn('$key.SetValue("Path", $old + $separator + $dir, $kind)', payload)
        self.assertIn('finally', payload)
        self.assertIn('$key.Dispose()', payload)
        self.assertNotIn('GetEnvironmentVariable', payload)
        self.assertNotIn('SetEnvironmentVariable', payload)
        self.assertIn('[StringComparison]::OrdinalIgnoreCase', payload)
        self.assertIn('$old + $separator + $dir', payload)
        self.assertNotIn('"Machine"', payload)
        self.assertNotIn("setx", payload)
        self.assertFalse((self.home / ".bashrc").exists())

    def test_windows_printed_session_activation_resolves_installed_binary(self):
        self.windows()
        target = self.home / "windows ' session $ ; [bin]"
        for arguments in ((), ("--no-modify-path",)):
            with self.subTest(arguments=arguments):
                output = self.run_installer("--install-dir", str(target), *arguments)
                self.assertIn("The invoking shell is unchanged", output)
                self.assertIn("  hash -r", output)
                command = next(line.strip() for line in output.splitlines()
                               if line.startswith("  case "))
                # Linux needs an executable bit and explicit .exe lookup; Windows
                # shells provide these executable/extension semantics natively.
                binary = target / "h5v.exe"
                binary.chmod(0o755)
                result = subprocess.run(
                    ["/bin/sh", "-c", command + "\n" + command
                     + '\nhash -r\ncommand -v h5v.exe\nh5v.exe\nprintf "%s\\n" "$PATH"'],
                    env=self.env, capture_output=True, text=True, timeout=15)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines(),
                                 [str(binary), "fixture h5v", f"{self.tools}:{target}"])
                self.assertEqual(self.env["PATH"], str(self.tools))

    def test_windows_no_modify_dryrun_and_unavailable_recovery(self):
        target = self.windows(powershell=False)
        output = self.run_installer()
        self.assertIn("WARNING: Windows User PATH setup failed", output)
        self.assertIn("Windows Environment Variables", output)
        self.assertTrue((target / "h5v.exe").exists())
        self.windows()
        for arguments in (("--no-modify-path",), ("--dry-run",)):
            output = self.run_installer(*arguments, terminal_answer=b"y\n")
            self.assertNotIn("[y/N]", output)
            self.assertFalse((self.root / "powershell.json").exists())

    def test_windows_powershell_failure_is_successful_install(self):
        target = self.windows()
        output = self.run_installer(env={"PS_FAIL": "1"})
        self.assertIn("WARNING:", output)
        self.assertTrue((target / "h5v.exe").exists())

    def test_msys_and_cygwin_choose_windows_not_unix_setup(self):
        target = self.windows()
        for os_name in ("MSYS_NT-10.0", "CYGWIN_NT-10.0"):
            output = self.run_installer(env={"FAKE_OS": os_name})
            self.assertIn("Native Windows User PATH", output)
            self.assertTrue((target / "h5v.exe").exists())
            self.assertFalse((self.home / ".bashrc").exists())

    def test_checksum_failure_still_stops_before_install(self):
        archive = self.fixture / "h5v-x86_64-unknown-linux-gnu-v1.2.3.tar.gz"
        archive.with_name(archive.name + ".sha256").write_text(f"{'0' * 64}  {archive.name}\n")
        result = subprocess.run(["/bin/sh", str(INSTALLER), "--version", "1.2.3"],
                                env=self.env, capture_output=True, text=True,
                                start_new_session=True, timeout=15)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.home / ".local/bin/h5v").exists())

    def test_shasum_checksum_fallback_installs_without_sha256sum(self):
        if not shutil.which("shasum"):
            self.skipTest("shasum is not installed")
        sha256sum = self.tools / "sha256sum"
        if sha256sum.is_symlink():
            sha256sum.unlink()
        self.assertFalse(sha256sum.exists())
        self.assertTrue((self.tools / "shasum").exists())
        output = self.run_installer("--no-modify-path")
        self.assertIn("Installed h5v", output)
        self.assertTrue((self.home / ".local/bin/h5v").is_file())

    def test_version_repo_and_latest_remain_supported(self):
        output = self.run_installer("--dry-run", "--repo", "owner/project")
        self.assertIn("Repository: owner/project", output)
        self.assertIn("/owner/project/releases/download/v1.2.3/", output)
        result = subprocess.run(["/bin/sh", str(INSTALLER), "--dry-run"],
                                env=self.env, capture_output=True, text=True,
                                start_new_session=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Version: 1.2.3", result.stdout)


if __name__ == "__main__":
    unittest.main()
