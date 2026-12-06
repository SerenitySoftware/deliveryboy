#!/usr/bin/env python3
"""Test release scheduling with stand-ins; never build or publish a release."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/release/checks-and-builds.sh"

# Both groups must start before either can finish. The deadline turns a missing
# background operator into a test failure instead of a hanging test.
TOOL = '''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys
import time

name = Path(sys.argv[0]).name
step = sys.argv[1] if name == "cargo" else name
state = Path(os.environ["STATE"])
(state / (step + ".args")).write_text(json.dumps(sys.argv[1:]))
(state / (step + ".target-dir")).write_text(os.environ.get("CARGO_TARGET_DIR", ""))
print(step + " stdout", flush=True)
print(step + " stderr", file=sys.stderr, flush=True)
if step in ("fmt", "hugo"):
    (state / (step + ".started")).touch()
    other = "hugo" if step == "fmt" else "fmt"
    deadline = time.monotonic() + 3
    while not (state / (other + ".started")).exists():
        if time.monotonic() > deadline:
            sys.exit(90)
        time.sleep(0.01)
if step == os.environ.get("SLOW_STEP"):
    time.sleep(0.15)
(state / (step + ".finished")).touch()
sys.exit(7 if step in os.environ.get("FAIL_STEPS", "").split(",") else 0)
'''


class ChecksAndBuildsTest(unittest.TestCase):
    def run_groups(self, failures=(), slow=""):
        with tempfile.TemporaryDirectory(prefix="release groups ") as directory:
            root = Path(directory).resolve()
            tools = root / "bin"
            tools.mkdir()
            release = root / "scripts/release"
            release.mkdir(parents=True)
            shutil.copy2(SCRIPT, release / SCRIPT.name)
            for path in (tools / "cargo", tools / "hugo", release / "build-local.sh"):
                path.write_text(TOOL)
                path.chmod(0o755)
            state = root / "state"
            state.mkdir()
            fake_home = root / "home"
            fake_home.mkdir()
            env = dict(os.environ, PATH=f"{tools}:{os.environ['PATH']}",
                       HOME=str(fake_home),
                       STATE=str(state), FAIL_STEPS=",".join(failures), SLOW_STEP=slow)
            env.pop("CARGO_TARGET_DIR", None)
            env.pop("XDG_CACHE_HOME", None)
            result = subprocess.run(
                [str(release / SCRIPT.name), "1.2.3", "work dir"],
                cwd=root, env=env, capture_output=True, timeout=10,
            )
            files = {path.name: path.read_bytes() for path in state.iterdir()}
            files["expected_target_dir"] = (
                str(fake_home / "Library/Caches/deliveryboy-release-target")
                if os.uname().sysname == "Darwin"
                else str(fake_home / ".cache/deliveryboy-release-target")
            ).encode()
            work = root / "work dir"
            self.assertEqual(list(work.iterdir()), [], "temporary logs must be removed")
            return result, files, str(work)

    def assert_output(self, result, steps):
        self.assertEqual(result.stderr, b"")
        self.assertEqual(result.stdout, "".join(
            f"{step} stdout\n{step} stderr\n" for step in steps
        ).encode())

    def test_overlap_output_and_arguments(self):
        result, files, work = self.run_groups()
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assert_output(result, ["fmt", "clippy", "test", "hugo", "build-local.sh"])
        expected = {
            "fmt": ["fmt", "--all", "--", "--check"],
            "clippy": ["clippy", "--all-targets", "--locked", "--", "-D", "warnings"],
            "test": ["test", "--locked"],
            "hugo": ["--source", "site", "--minify", "--destination", work + "/site"],
            "build-local.sh": ["1.2.3", work],
        }
        for step, args in expected.items():
            self.assertEqual(json.loads(files[step + ".args"]), args)
            self.assertEqual(files[step + ".target-dir"], files["expected_target_dir"])
            self.assertIn(step + ".finished", files)

    def test_each_failure_blocks_success_but_waits_for_other_group(self):
        for failed in ("fmt", "clippy", "test", "hugo", "build-local.sh"):
            with self.subTest(failed=failed):
                slow = "build-local.sh" if failed in ("fmt", "clippy", "test") else "test"
                result, files, _ = self.run_groups((failed,), slow)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(slow + ".finished", files)
                checks = ["fmt", "clippy", "test"]
                if failed in checks:
                    checks = checks[:checks.index(failed) + 1]
                builds = ["hugo"] if failed == "hugo" else ["hugo", "build-local.sh"]
                self.assert_output(result, checks + builds)
                for step in set(("fmt", "clippy", "test", "hugo", "build-local.sh")) - set(checks + builds):
                    self.assertNotIn(step + ".args", files)

    def test_both_failures_print_both_logs(self):
        result, files, _ = self.run_groups(("fmt", "hugo"))
        self.assertEqual(result.returncode, 1)
        self.assertIn("fmt.finished", files)
        self.assertIn("hugo.finished", files)
        self.assert_output(result, ["fmt", "hugo"])

    def test_missing_arguments_fail(self):
        for args in ([], ["1.2.3"]):
            result = subprocess.run([str(SCRIPT), *args], capture_output=True, timeout=5)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"usage: checks-and-builds.sh VERSION WORK_DIR", result.stderr)

    def test_package_first_and_publication_last(self):
        config = (ROOT / ".deliver.yml").read_text()
        cli = config.split("  cli:\n", 1)[1].split("\n  published:", 1)[0]
        commands = [line.split("- command: ", 1)[1] for line in cli.splitlines()
                    if "- command: " in line]
        self.assertEqual(commands, [
            "./scripts/release/check.sh {version}",
            "cargo publish --dry-run --locked",
            "./scripts/release/checks-and-builds.sh {version} {work}",
            "./scripts/release/publish-crate.sh {version}",
        ])
        self.assertIn("  after_tag:\n    - command: ./scripts/release/publish-github.sh {version} {work}\n", config)

    def test_release_scripts_and_dockerfiles_configure_persistent_target_cache(self):
        for script_name in (
            "check.sh",
            "checks-and-builds.sh",
            "build-local.sh",
            "publish-crate.sh",
            "verify.sh",
        ):
            content = (ROOT / "scripts/release" / script_name).read_text()
            self.assertIn("deliveryboy-release-target", content, script_name)
            self.assertIn("export CARGO_TARGET_DIR", content, script_name)

        dockerfiles = {
            "Dockerfile": "aarch64-unknown-linux-gnu",
            "Dockerfile.linux-x86_64": "x86_64-unknown-linux-gnu",
            "Dockerfile.windows": "x86_64-pc-windows-gnu",
        }
        for dockerfile, target in dockerfiles.items():
            content = (ROOT / "scripts/release" / dockerfile).read_text()
            self.assertIn("ENV CARGO_TARGET_DIR=/cache/target", content, dockerfile)
            self.assertIn(
                f"id=deliveryboy-target-{target},target=/cache/target",
                content,
                dockerfile,
            )
            self.assertIn(
                f"id=deliveryboy-cargo-registry-{target},target=/usr/local/cargo/registry",
                content,
                dockerfile,
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)
