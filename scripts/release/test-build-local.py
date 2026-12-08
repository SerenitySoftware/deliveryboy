#!/usr/bin/env python3
"""Test parallel local release builds with stand-ins; never build or publish a release."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest
import zipfile


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/release/build-local.sh"
CHECK_ARTIFACTS = ROOT / "scripts/release/check-artifacts.sh"

TOOLCHAIN_FILES = ("Dockerfile.toolchain-linux-x86_64", "Dockerfile.toolchain-windows")

TOOLCHAIN_TARGETS = {
    "x86_64-unknown-linux-gnu": "linux-x86_64",
    "x86_64-pc-windows-gnu": "windows",
}


def toolchain_image(name):
    digest = hashlib.sha256((ROOT / f"scripts/release/Dockerfile.toolchain-{name}").read_bytes()).hexdigest()[:12]
    return f"deliveryboy-release-toolchain:{name}-{os.uname().machine}-{digest}"


TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-gnu",
)

CARGO_STUB = '''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys
import time

state = Path(os.environ["STATE"])
args = sys.argv[1:]
target = args[args.index("--target") + 1]
(state / f"build-{target}.args").write_text(json.dumps(args))
(state / f"build-{target}.target-dir").write_text(os.environ.get("CARGO_TARGET_DIR", ""))
print(f"{target} stdout", flush=True)
print(f"{target} stderr", file=sys.stderr, flush=True)

all_targets = os.environ["ALL_TARGETS"].split(",")
(state / f"build-{target}.started").touch()
deadline = time.monotonic() + 5
while not all((state / f"build-{t}.started").exists() for t in all_targets):
    if time.monotonic() > deadline:
        sys.exit(90)
    time.sleep(0.01)

if target == os.environ.get("SLOW_TARGET"):
    time.sleep(0.15)

if target in os.environ.get("FAIL_TARGETS", "").split(","):
    (state / f"build-{target}.finished").touch()
    sys.exit(7)

binary = Path(os.environ["CARGO_TARGET_DIR"]) / target / "release" / "deliver"
binary.parent.mkdir(parents=True, exist_ok=True)
binary.write_text(
    "#!/usr/bin/env python3\\n"
    "import os, sys\\n"
    "from pathlib import Path\\n"
    f"Path(os.environ['STATE'], 'version-{target}.called').write_text(' '.join(sys.argv[1:]))\\n"
    f"print('deliver {target} 0.0.0-test')\\n"
)
binary.chmod(0o755)
(state / f"build-{target}.finished").touch()
'''

DOCKER_STUB = '''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys
import time

state = Path(os.environ["STATE"])
args = sys.argv[1:]

if args == ["info"]:
    sys.exit(0)

if args[:2] == ["image", "inspect"]:
    if os.environ.get("PRESEED_TOOLCHAINS"):
        sys.exit(0)
    marker = state / ("toolchain-" + args[2].replace("/", "_").replace(":", "_"))
    sys.exit(0 if marker.exists() else 1)

if args[:2] == ["buildx", "build"] and "--load" in args:
    tag = args[args.index("--tag") + 1]
    (state / ("toolchain-" + tag.replace("/", "_").replace(":", "_"))).touch()
    with (state / "toolchain-builds.log").open("a") as log:
        log.write(args[args.index("--file") + 1] + "\\n")
    sys.exit(0)

if args[:2] == ["buildx", "build"]:
    output_arg = args[args.index("--output") + 1]
    dest = Path(output_arg.split("dest=", 1)[1])
    if "scripts/release/Dockerfile.windows" in args:
        target = "x86_64-pc-windows-gnu"
    elif "scripts/release/Dockerfile.linux-x86_64" in args:
        target = "x86_64-unknown-linux-gnu"
    else:
        platform = args[args.index("--platform") + 1]
        target = "aarch64-unknown-linux-gnu" if platform == "linux/arm64" else "x86_64-unknown-linux-gnu"
    (state / f"build-{target}.args").write_text(json.dumps(args))
    print(f"{target} stdout", flush=True)
    print(f"{target} stderr", file=sys.stderr, flush=True)

    all_targets = os.environ["ALL_TARGETS"].split(",")
    (state / f"build-{target}.started").touch()
    deadline = time.monotonic() + 5
    while not all((state / f"build-{t}.started").exists() for t in all_targets):
        if time.monotonic() > deadline:
            sys.exit(90)
        time.sleep(0.01)

    if target == os.environ.get("SLOW_TARGET"):
        time.sleep(0.15)

    if target in os.environ.get("FAIL_TARGETS", "").split(","):
        (state / f"build-{target}.finished").touch()
        sys.exit(8)

    dest.mkdir(parents=True, exist_ok=True)
    if target == "x86_64-pc-windows-gnu":
        (dest / "deliver.exe").write_bytes(b"fake-windows-binary")
    else:
        binary = dest / "deliver"
        binary.write_bytes(b"fake-linux-binary")
        binary.chmod(0o755)
    (state / f"build-{target}.finished").touch()
    sys.exit(0)

if args[:1] == ["run"]:
    platform = args[args.index("--platform") + 1]
    target = "aarch64-unknown-linux-gnu" if platform == "linux/arm64" else "x86_64-unknown-linux-gnu"
    all_targets = os.environ["ALL_TARGETS"].split(",")
    # Smoke run must happen only after all five builds finished.
    missing = [t for t in all_targets if not (state / f"build-{t}.finished").exists()]
    if missing:
        sys.exit(91)
    (state / f"smoke-{target}.args").write_text(json.dumps(args))
    print(f"deliver {target} 0.0.0-test")
    sys.exit(0)

sys.exit(99)
'''

RUSTUP_STUB = '''#!/usr/bin/env python3
import os
import sys

args = sys.argv[1:]
if args[:1] == ["which"]:
    tool = args[-1]
    print(os.path.join(os.environ["STUB_BIN"], tool))
sys.exit(0)
'''

ARCH_STUB = '''#!/usr/bin/env python3
import os
from pathlib import Path
import subprocess
import sys

state = Path(os.environ["STATE"])
args = sys.argv[1:]
assert args[0] == "-x86_64", args
(state / "arch.called").write_text(" ".join(args))
sys.exit(subprocess.call(args[1:]))
'''

RUSTC_STUB = "#!/bin/sh\nexit 0\n"


class BuildLocalTest(unittest.TestCase):
    def run_build(self, failures=(), slow="", preseed=False):
        with tempfile.TemporaryDirectory(prefix="build local ") as directory:
            root = Path(directory).resolve()
            tools = root / "bin"
            tools.mkdir()
            release = root / "scripts/release"
            release.mkdir(parents=True)
            shutil.copy2(SCRIPT, release / SCRIPT.name)
            shutil.copy2(CHECK_ARTIFACTS, release / CHECK_ARTIFACTS.name)
            for toolchain in TOOLCHAIN_FILES:
                shutil.copy2(ROOT / "scripts/release" / toolchain, release / toolchain)
            (root / "README.md").write_text("readme\n")
            (root / "LICENSE").write_text("MIT\n")

            stubs = {
                "cargo": CARGO_STUB,
                "rustc": RUSTC_STUB,
                "docker": DOCKER_STUB,
                "rustup": RUSTUP_STUB,
                "arch": ARCH_STUB,
            }
            for name, content in stubs.items():
                path = tools / name
                path.write_text(content)
                path.chmod(0o755)

            state = root / "state"
            state.mkdir()
            fake_home = root / "home"
            fake_home.mkdir()
            work = root / "work dir"
            env = dict(
                os.environ,
                PATH=f"{tools}:{os.environ['PATH']}",
                HOME=str(fake_home),
                STUB_BIN=str(tools),
                STATE=str(state),
                ALL_TARGETS=",".join(TARGETS),
                FAIL_TARGETS=",".join(failures),
                SLOW_TARGET=slow,
            )
            if preseed:
                env["PRESEED_TOOLCHAINS"] = "1"
            env.pop("CARGO_TARGET_DIR", None)
            env.pop("XDG_CACHE_HOME", None)
            result = subprocess.run(
                [str(release / SCRIPT.name), "0.0.0-test", str(work)],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
            )
            files = {path.name: path.read_text() for path in state.iterdir()}
            files["expected_target_dir"] = str(
                fake_home / "Library/Caches/deliveryboy-release-target"
                if os.uname().sysname == "Darwin"
                else fake_home / ".cache/deliveryboy-release-target"
            )
            files["local_target_exists"] = str((root / "target").exists())
            dist = work / "release"
            dist_files = sorted(p.name for p in dist.iterdir()) if dist.exists() else []
            archives = {}
            for name in dist_files:
                archive = dist / name
                if name.endswith(".tar.gz"):
                    with tarfile.open(archive, "r:gz") as tf:
                        archives[name] = sorted(
                            m.name
                            for m in tf.getmembers()
                            if not m.isdir() and not Path(m.name).name.startswith("._")
                        )
                elif name.endswith(".zip"):
                    with zipfile.ZipFile(archive) as zf:
                        archives[name] = sorted(zf.namelist())
            return result, files, dist_files, archives

    def expected_log_block(self, preseed=False):
        headers = {
            "aarch64-apple-darwin": "building macOS Apple Silicon",
            "x86_64-apple-darwin": "building macOS Intel",
            "aarch64-unknown-linux-gnu": "building aarch64-unknown-linux-gnu in local Docker",
            "x86_64-unknown-linux-gnu": "building x86_64-unknown-linux-gnu in local Docker",
            "x86_64-pc-windows-gnu": "building x86_64-pc-windows-gnu in local Docker",
        }
        def block(target):
            text = f"{headers[target]}\n{target} stdout\n{target} stderr\n"
            if target in TOOLCHAIN_TARGETS:
                verb = "reusing" if preseed else "building"
                text = f"{verb} toolchain image {toolchain_image(TOOLCHAIN_TARGETS[target])}\n" + text
            return text

        return "".join(block(target) for target in TARGETS)

    def test_parallel_builds_ordered_logs_and_post_wait_checks(self):
        result, files, dist_files, archives = self.run_build()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stderr, "")
        self.assertTrue(
            result.stdout.startswith(self.expected_log_block()),
            f"unexpected stdout:\n{result.stdout}",
        )

        # Each docker build keeps --progress plain.
        for target in (
            "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-gnu",
            "x86_64-pc-windows-gnu",
        ):
            args = json.loads(files[f"build-{target}.args"])
            idx = args.index("--progress")
            self.assertEqual(args[idx + 1], "plain")

        # Linux x86_64 cross-compiles natively on linux/arm64 without amd64 emulation.
        linux_x86_64_args = json.loads(files["build-x86_64-unknown-linux-gnu.args"])
        self.assertEqual(
            linux_x86_64_args[linux_x86_64_args.index("--platform") + 1],
            "linux/arm64",
        )
        self.assertEqual(
            linux_x86_64_args[linux_x86_64_args.index("--file") + 1],
            "scripts/release/Dockerfile.linux-x86_64",
        )

        # Post-wait version checks and Debian smoke runs executed.
        expected_target_dir = files["expected_target_dir"]
        self.assertEqual(files["build-aarch64-apple-darwin.target-dir"], expected_target_dir)
        self.assertEqual(files["build-x86_64-apple-darwin.target-dir"], expected_target_dir)
        self.assertEqual(files["local_target_exists"], "False")
        self.assertEqual(files["version-aarch64-apple-darwin.called"], "--version")
        self.assertEqual(files["version-x86_64-apple-darwin.called"], "--version")
        self.assertIn("arch.called", files)
        self.assertIn("smoke-aarch64-unknown-linux-gnu.args", files)
        self.assertIn("smoke-x86_64-unknown-linux-gnu.args", files)
        smoke_x86_64_args = json.loads(files["smoke-x86_64-unknown-linux-gnu.args"])
        self.assertEqual(
            smoke_x86_64_args[smoke_x86_64_args.index("--platform") + 1],
            "linux/amd64",
        )

        # Five archives + SHA256SUMS exist and contain expected files.
        self.assertEqual(
            dist_files,
            [
                "SHA256SUMS",
                "deliveryboy-0.0.0-test-aarch64-apple-darwin.tar.gz",
                "deliveryboy-0.0.0-test-aarch64-unknown-linux-gnu.tar.gz",
                "deliveryboy-0.0.0-test-x86_64-apple-darwin.tar.gz",
                "deliveryboy-0.0.0-test-x86_64-pc-windows-gnu.zip",
                "deliveryboy-0.0.0-test-x86_64-unknown-linux-gnu.tar.gz",
            ],
        )
        for target in TARGETS[:4]:
            name = f"deliveryboy-0.0.0-test-{target}.tar.gz"
            prefix = f"deliveryboy-0.0.0-test-{target}"
            self.assertEqual(
                archives[name],
                [f"{prefix}/LICENSE", f"{prefix}/README.md", f"{prefix}/deliver"],
            )
        self.assertEqual(
            archives["deliveryboy-0.0.0-test-x86_64-pc-windows-gnu.zip"],
            ["LICENSE", "README.md", "deliver.exe"],
        )

    def test_toolchain_images_are_built_once_and_passed_to_release_builds(self):
        result, files, _, _ = self.run_build()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(
            sorted(files["toolchain-builds.log"].split()),
            [
                "scripts/release/Dockerfile.toolchain-linux-x86_64",
                "scripts/release/Dockerfile.toolchain-windows",
            ],
        )
        for target, name in TOOLCHAIN_TARGETS.items():
            args = json.loads(files[f"build-{target}.args"])
            self.assertIn(f"TOOLCHAIN_IMAGE={toolchain_image(name)}", args)

    def test_existing_toolchain_images_are_reused_without_apt_rebuild(self):
        result, files, _, _ = self.run_build(preseed=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("toolchain-builds.log", files)
        self.assertTrue(result.stdout.startswith(self.expected_log_block(preseed=True)), result.stdout)

    def test_any_single_failure_waits_for_all_prints_all_logs_and_stops(self):
        for failed in TARGETS:
            with self.subTest(failed=failed):
                slow = "x86_64-pc-windows-gnu" if failed != "x86_64-pc-windows-gnu" else "aarch64-apple-darwin"
                result, files, dist_files, _ = self.run_build((failed,), slow)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertEqual(result.stderr, "")
                self.assertEqual(result.stdout, self.expected_log_block())
                for target in TARGETS:
                    self.assertIn(f"build-{target}.finished", files)
                self.assertNotIn("version-aarch64-apple-darwin.called", files)
                self.assertNotIn("version-x86_64-apple-darwin.called", files)
                self.assertNotIn("smoke-aarch64-unknown-linux-gnu.args", files)
                self.assertNotIn("smoke-x86_64-unknown-linux-gnu.args", files)
                self.assertEqual(dist_files, [])

    def test_multiple_failures_wait_and_print_all_logs(self):
        result, files, dist_files, _ = self.run_build(("aarch64-apple-darwin", "x86_64-unknown-linux-gnu"))
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, self.expected_log_block())
        for target in TARGETS:
            self.assertIn(f"build-{target}.finished", files)
        self.assertEqual(dist_files, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
