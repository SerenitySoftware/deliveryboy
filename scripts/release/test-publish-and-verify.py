#!/usr/bin/env python3
"""Test publish-crate.sh and verify.sh with stand-ins; never publish or touch the network."""

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tarfile
import tempfile
import unittest
import zipfile


ROOT = Path(__file__).resolve().parents[2]
PUBLISH_SCRIPT = ROOT / "scripts/release/publish-crate.sh"
VERIFY_SCRIPT = ROOT / "scripts/release/verify.sh"
CHECK_ARTIFACTS = ROOT / "scripts/release/check-artifacts.sh"

FAKE_CARGO = """#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

state = Path(os.environ["STATE"])
calls_file = state / "cargo.calls.jsonl"
with calls_file.open("a") as fh:
    fh.write(json.dumps({
        "args": sys.argv[1:],
        "target_dir": os.environ.get("CARGO_TARGET_DIR", ""),
    }) + "\\n")

if sys.argv[1:] == ["pkgid"]:
    print("path+file:///tmp/deliveryboy#" + os.environ.get("FAKE_VERSION", "1.2.3"))
    sys.exit(0)
sys.exit(0)
"""

FAKE_CURL = """#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

state = Path(os.environ["STATE"])
(state / "curl.args").write_text(json.dumps(sys.argv[1:]))
sys.stdout.write(os.environ.get("FAKE_HTTP_STATUS", "200"))
"""

FAKE_GH = """#!/usr/bin/env python3
import hashlib
import io
import json
import os
from pathlib import Path
import stat
import sys
import tarfile
import zipfile

state = Path(os.environ["STATE"])
with (state / "gh.calls.jsonl").open("a") as fh:
    fh.write(json.dumps(sys.argv[1:]) + "\\n")

args = sys.argv[1:]
if args[:2] == ["release", "view"]:
    if "isDraft" in args:
        print(os.environ.get("FAKE_IS_DRAFT", "false"))
        sys.exit(0)
    if "assets" in args:
        print(os.environ.get("FAKE_ASSET_COUNT", "6"))
        sys.exit(0)

if args[:2] == ["release", "download"]:
    dest = Path(args[args.index("--dir") + 1])
    version = os.environ.get("FAKE_VERSION", "1.2.3")
    deliver_out = os.environ.get("FAKE_DELIVER_VERSION", f"deliver {version}")
    deliver_bytes = f"#!/bin/sh\\nprintf '%s\\\\n' '{deliver_out}'\\n".encode()

    tar_targets = [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
    ]
    sums = []
    for target in tar_targets:
        name = f"deliveryboy-{version}-{target}"
        archive = dest / f"{name}.tar.gz"
        with tarfile.open(archive, "w:gz") as tf:
            info = tarfile.TarInfo(name=f"{name}/deliver")
            info.size = len(deliver_bytes)
            info.mode = 0o755
            tf.addfile(info, io.BytesIO(deliver_bytes))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        sums.append(f"{digest}  {archive.name}")

    zip_path = dest / f"deliveryboy-{version}-x86_64-pc-windows-gnu.zip"
    with zipfile.ZipFile(zip_path, "w") as zf:
        zf.writestr("deliver.exe", b"MZ")
    digest = hashlib.sha256(zip_path.read_bytes()).hexdigest()
    sums.append(f"{digest}  {zip_path.name}")

    (dest / "SHA256SUMS").write_text("\\n".join(sums) + "\\n")
    sys.exit(0)

sys.exit(2)
"""


def expected_target_dir(fake_home: Path) -> str:
    if os.uname().sysname == "Darwin":
        return str(fake_home / "Library/Caches/deliveryboy-release-target")
    return str(fake_home / ".cache/deliveryboy-release-target")


class PublishAndVerifyTest(unittest.TestCase):
    def make_env(self, root: Path, extra_env=None):
        tools = root / "bin"
        tools.mkdir()
        for name, content in (
            ("cargo", FAKE_CARGO),
            ("curl", FAKE_CURL),
            ("gh", FAKE_GH),
        ):
            path = tools / name
            path.write_text(content)
            path.chmod(0o755)

        release = root / "scripts/release"
        release.mkdir(parents=True)
        for script in (PUBLISH_SCRIPT, VERIFY_SCRIPT, CHECK_ARTIFACTS):
            shutil.copy2(script, release / script.name)

        state = root / "state"
        state.mkdir()
        fake_home = root / "home"
        fake_home.mkdir()
        tmpdir = root / "tmp"
        tmpdir.mkdir()

        env = dict(
            os.environ,
            PATH=f"{tools}:{os.environ['PATH']}",
            HOME=str(fake_home),
            TMPDIR=str(tmpdir),
            STATE=str(state),
            FAKE_VERSION="1.2.3",
        )
        env.pop("CARGO_TARGET_DIR", None)
        env.pop("XDG_CACHE_HOME", None)
        if extra_env:
            env.update(extra_env)
        return release, state, fake_home, tmpdir, env

    def read_cargo_calls(self, state: Path):
        calls_file = state / "cargo.calls.jsonl"
        if not calls_file.exists():
            return []
        return [json.loads(line) for line in calls_file.read_text().splitlines() if line]

    def test_publish_uses_no_verify_when_crate_missing(self):
        with tempfile.TemporaryDirectory(prefix="publish test ") as directory:
            root = Path(directory).resolve()
            release, state, fake_home, _, env = self.make_env(
                root, {"FAKE_HTTP_STATUS": "404"}
            )
            result = subprocess.run(
                [str(release / "publish-crate.sh"), "1.2.3"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            calls = self.read_cargo_calls(state)
            self.assertEqual(
                calls,
                [
                    {
                        "args": ["publish", "--locked", "--no-verify"],
                        "target_dir": expected_target_dir(fake_home),
                    }
                ],
            )

    def test_publish_skips_when_already_on_crates_io(self):
        with tempfile.TemporaryDirectory(prefix="publish test ") as directory:
            root = Path(directory).resolve()
            release, state, _, _, env = self.make_env(
                root, {"FAKE_HTTP_STATUS": "200"}
            )
            result = subprocess.run(
                [str(release / "publish-crate.sh"), "1.2.3"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("deliveryboy 1.2.3 is already on crates.io", result.stdout)
            self.assertEqual(self.read_cargo_calls(state), [])

    def test_publish_fails_on_unexpected_http_status(self):
        with tempfile.TemporaryDirectory(prefix="publish test ") as directory:
            root = Path(directory).resolve()
            release, state, _, _, env = self.make_env(
                root, {"FAKE_HTTP_STATUS": "503"}
            )
            result = subprocess.run(
                [str(release / "publish-crate.sh"), "1.2.3"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("HTTP 503", result.stderr)
            self.assertEqual(self.read_cargo_calls(state), [])

    def test_verify_runs_downloaded_archive_without_cargo_install(self):
        with tempfile.TemporaryDirectory(prefix="verify test ") as directory:
            root = Path(directory).resolve()
            release, state, fake_home, tmpdir, env = self.make_env(
                root, {"FAKE_HTTP_STATUS": "200"}
            )
            result = subprocess.run(
                [str(release / "verify.sh")],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("deliver 1.2.3\n", result.stdout)
            self.assertIn(
                "deliveryboy 1.2.3 is published, checksummed, and runs deliver from the release archive",
                result.stdout,
            )
            calls = self.read_cargo_calls(state)
            self.assertEqual(
                calls,
                [
                    {
                        "args": ["pkgid"],
                        "target_dir": expected_target_dir(fake_home),
                    }
                ],
                "verify.sh must not invoke cargo install",
            )
            self.assertEqual(
                list(tmpdir.iterdir()),
                [],
                "verify.sh must clean up its temporary directory",
            )

    def test_verify_fails_on_wrong_deliver_version(self):
        with tempfile.TemporaryDirectory(prefix="verify test ") as directory:
            root = Path(directory).resolve()
            release, _, _, tmpdir, env = self.make_env(
                root,
                {
                    "FAKE_HTTP_STATUS": "200",
                    "FAKE_DELIVER_VERSION": "deliver 0.0.0",
                },
            )
            result = subprocess.run(
                [str(release / "verify.sh")],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unexpected deliver --version output", result.stderr)
            self.assertEqual(list(tmpdir.iterdir()), [])

    def test_verify_fails_when_crates_io_missing(self):
        with tempfile.TemporaryDirectory(prefix="verify test ") as directory:
            root = Path(directory).resolve()
            release, _, _, _, env = self.make_env(
                root, {"FAKE_HTTP_STATUS": "404"}
            )
            result = subprocess.run(
                [str(release / "verify.sh")],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("not visible on crates.io", result.stderr)

    def test_deliver_yml_keeps_dry_run_before_publish(self):
        config = (ROOT / ".deliver.yml").read_text()
        dry_run_idx = config.index("cargo publish --dry-run --locked")
        publish_idx = config.index("./scripts/release/publish-crate.sh {version}")
        self.assertLess(dry_run_idx, publish_idx)


if __name__ == "__main__":
    unittest.main(verbosity=2)
