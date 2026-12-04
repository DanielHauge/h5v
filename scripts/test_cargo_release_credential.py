#!/usr/bin/env python3
"""Subprocess protocol tests plus Cargo's safe, isolated logout launcher smoke."""

import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
import unittest


PROVIDER = Path(__file__).with_name("cargo_release_credential.py").resolve()
INDEX = "https://github.com/rust-lang/crates.io-index"
TOKEN = "test-private-token-not-for-logs"


class CredentialTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="h5v-credential-test-")
        self.addCleanup(self.temporary.cleanup)
        self.work = Path(self.temporary.name)
        self.approval = self.work / "approval.json"
        self.approval.write_text(json.dumps({
            "schema": 1, "toolchain": "1.99.0", "version": "1.2.3", "tag": "v1.2.3",
            "files": {"h5v-macros-1.2.3.crate": "a" * 64, "h5v-1.2.3.crate": "b" * 64},
        }))
        self.env = {key: value for key, value in os.environ.items()
                    if key not in ("CARGO_TOKEN", "CARGO_REGISTRY_TOKEN",
                                   "CARGO_REGISTRIES_CRATES_IO_TOKEN")}
        self.env.update(CARGO_TOKEN=TOKEN, H5V_CARGO_APPROVAL=str(self.approval))
        self.request = {
            "v": 1, "registry": {"index-url": INDEX, "name": "crates-io"},
            "kind": "get", "operation": "publish", "name": "h5v", "vers": "1.2.3",
            "cksum": "b" * 64,
        }

    def launch(self, request=None, *, raw=None, argv=None, env=None):
        if raw is None:
            raw = (json.dumps(request if request is not None else self.request) + "\n").encode()
        result = subprocess.run(
            [sys.executable, str(PROVIDER), *(argv if argv is not None else ["--cargo-plugin"])],
            input=raw, capture_output=True, env=env if env is not None else self.env,
            check=True, timeout=10,
        )
        self.assertEqual(result.stderr, b"")
        values = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertEqual(values[0], {"v": [1]})
        return values[1:]

    def assert_denied(self, responses, kind="other"):
        self.assertEqual(len(responses), 1)
        self.assertEqual(responses[0]["Err"]["kind"], kind)
        self.assertNotIn(TOKEN, json.dumps(responses))

    def test_hello_is_flushed_before_request(self):
        process = subprocess.Popen(
            [sys.executable, str(PROVIDER), "--cargo-plugin"], stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=self.env,
        )
        try:
            self.assertTrue(select.select([process.stdout], [], [], 5)[0], "hello was not flushed")
            self.assertEqual(json.loads(process.stdout.readline()), {"v": [1]})
            stdout, stderr = process.communicate(b"", timeout=10)
            self.assertEqual((process.returncode, stdout, stderr), (0, b"", b""))
        finally:
            if process.poll() is None:
                process.kill()
                process.communicate()

    def test_approved_read_then_publish_are_operation_specific_and_never_cached(self):
        for operation in ("read", "publish"):
            request = dict(self.request, operation=operation)
            values = self.launch(request)
            self.assertEqual(values, [{"Ok": {
                "kind": "get", "token": TOKEN, "cache": "never", "operation_independent": False,
            }}])

    def test_macros_and_both_supported_registry_indexes(self):
        for index in (INDEX, "sparse+https://index.crates.io/"):
            for registry_name in (None, "crates-io"):
                request = dict(self.request, name="h5v-macros", cksum="a" * 64,
                               registry={"index-url": index, "name": registry_name})
                self.assertIn("Ok", self.launch(request)[0])

    def test_wrong_digest_version_name_registry_protocol_or_args_terminal(self):
        cases = [
            dict(self.request, cksum="c" * 64),
            dict(self.request, vers="1.2.4"),
            dict(self.request, name="another-crate"),
            dict(self.request, registry={"index-url": "https://evil.invalid/", "name": "crates-io"}),
            dict(self.request, registry={"index-url": INDEX, "name": "other"}),
            dict(self.request, args=["unexpected"]),
            dict(self.request, v=True),
            dict(self.request, v=2),
            dict(self.request, kind=None),
        ]
        for request in cases:
            with self.subTest(request_keys=sorted(request)):
                self.assert_denied(self.launch(request))

    def test_missing_token_and_approval_denied(self):
        for key in ("CARGO_TOKEN", "H5V_CARGO_APPROVAL"):
            env = dict(self.env)
            del env[key]
            self.assert_denied(self.launch(env=env))
        self.approval.unlink()
        self.assert_denied(self.launch())

    def test_approval_must_contain_both_hashes(self):
        data = json.loads(self.approval.read_text())
        del data["files"]["h5v-macros-1.2.3.crate"]
        self.approval.write_text(json.dumps(data))
        self.assert_denied(self.launch())

    def test_schema_two_approves_only_exact_crate_checksum_and_other_schemas_are_denied(self):
        data = json.loads(self.approval.read_text())
        data.update(schema=2, base_tag="v1.2.2", base_sha="c" * 40)
        data["files"]["CHANGELOG.md"] = "d" * 64
        self.approval.write_text(json.dumps(data))
        self.assertIn("Ok", self.launch()[0])
        for checksum in ("a" * 64, "d" * 64):
            self.assert_denied(self.launch(dict(self.request, cksum=checksum)))
        for schema in (True, "2", 3):
            self.approval.write_text(json.dumps(dict(data, schema=schema)))
            self.assert_denied(self.launch())

    def test_unsupported_operations(self):
        for request in (
            dict(self.request, kind="login"),
            dict(self.request, kind="logout"),
            dict(self.request, operation="yank"),
            dict(self.request, operation="unyank"),
            dict(self.request, operation="owners"),
        ):
            self.assert_denied(self.launch(request), "operation-not-supported")
        # Logout does not require credentials or an approval file.
        env = dict(self.env)
        del env["CARGO_TOKEN"]
        del env["H5V_CARGO_APPROVAL"]
        self.assert_denied(self.launch(dict(self.request, kind="logout"), env=env),
                           "operation-not-supported")

    def test_malformed_requests_never_log_input_or_token(self):
        for raw in (b"not-json\n", b"[]\n", b'{"v":1,"v":1}\n', b"\xff\n",
                    b'{"v":1}', b"x" * 65537 + b"\n"):
            self.assert_denied(self.launch(raw=raw))

    def test_only_cargo_plugin_os_argument_allowed(self):
        for argv in ([], ["--cargo-plugin", "extra"], ["--other"]):
            self.assert_denied(self.launch(argv=argv))

    def test_eof_is_normal(self):
        self.assertEqual(self.launch(raw=b""), [])

    def test_real_cargo_199_logout_uses_singleton_provider_without_fallback(self):
        # This operation only touches an isolated local Cargo home. It never
        # uploads, contacts a registry write endpoint, or invokes publish.
        provider = self.work / "credential-provider"
        shutil.copyfile(PROVIDER, provider)
        provider.chmod(0o755)
        home = self.work / "cargo-home"
        home.mkdir()
        (home / "config.toml").write_text(
            '[registry]\nglobal-credential-providers = ["cargo:token"]\n')
        credentials = home / "credentials.toml"
        original = '[registry]\ntoken = "fallback-must-not-be-used"\n'
        credentials.write_text(original)
        env = dict(self.env, CARGO_HOME=str(home), RUSTUP_TOOLCHAIN="1.99.0",
                   CARGO_REGISTRY_CREDENTIAL_PROVIDER=str(provider))
        result = subprocess.run(
            ["cargo", "logout", "--registry", "crates-io"], cwd=self.work,
            env=env, capture_output=True, text=True, timeout=30,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("operation", result.stderr.lower())
        self.assertIn("not supported", result.stderr.lower())
        self.assertNotIn("invalid response", result.stderr.lower())
        self.assertNotIn(TOKEN, result.stdout + result.stderr)
        self.assertEqual(credentials.read_text(), original)


if __name__ == "__main__":
    unittest.main()
