#!/usr/bin/env python3
"""Exercise the shipped CLI against a disposable, real nginx (no remote hosts)."""
import json
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid


def run(*args, **kwargs):
    return subprocess.run(args, text=True, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, check=True, **kwargs).stdout


repo = Path(__file__).resolve().parents[1]
binary = repo / "target/debug/deliver"
name = "deliver-maintenance-" + uuid.uuid4().hex[:10]
proof = os.environ.get("DELIVER_MAINTENANCE_PROOF")
orca = os.environ.get("ORCA_CLI_COMMAND", "orca")
page_id = None
recording = False


def capture(url, filename):
    global page_id, recording
    if not proof:
        return
    if page_id is None:
        result = json.loads(run(orca, "tab", "create", "--url", url, "--json"))
        page_id = result["result"]["browserPageId"]
    else:
        run(orca, "goto", "--page", page_id, "--url", url, "--json")
    run(orca, "snapshot", "--page", page_id, "--json")
    if not recording:
        run(orca, "exec", "--page", page_id, "--command",
            "record start " + str(Path(proof) / "05-walkthrough.webm"), "--json")
        recording = True
    result = json.loads(run(orca, "screenshot", "--page", page_id, "--json"))
    print("CAPTURE", filename, json.dumps(result), flush=True)
    # Orca's result names the saved PNG; keep the original bytes.
    def paths(value):
        if isinstance(value, str) and value.endswith(".png") and Path(value).is_file():
            yield value
        elif isinstance(value, dict):
            for item in value.values():
                yield from paths(item)
        elif isinstance(value, list):
            for item in value:
                yield from paths(item)
    import shutil
    shutil.copyfile(next(paths(result)), Path(proof) / filename)


with tempfile.TemporaryDirectory(prefix="deliver-maintenance-") as tmp:
    root = Path(tmp)
    root.chmod(0o755)
    nginx = root / "nginx"
    for directory in [nginx / "sites-available", nginx / "sites-enabled", root / "bin", root / "app", root / "source"]:
        directory.mkdir(parents=True, exist_ok=True)
    conf = nginx / "sites-available/site.conf"
    # No preinstalled maintenance hooks: the first 'on' must prepare this vhost.
    original = 'server { listen 80; server_name _; location / { return 200 "Site is live"; } location = /health { return 200 "healthy"; } location = /busy { return 503 "App is busy"; } }\n'
    conf.write_text(original)
    (nginx / "sites-enabled/site.conf").symlink_to(conf)
    (nginx / "nginx.conf").write_text(f"events {{}}\nhttp {{ include {nginx}/sites-enabled/*; }}\n")
    env = dict(os.environ, DELIVER_NGINX_DIR=str(nginx), DELIVER_NGINX_LOCK=str(root / "nginx.lock"),
               PATH=str(root / "bin") + os.pathsep + os.environ["PATH"])
    for tool, command in [
        ("nginx", f"docker exec {name} nginx -c {shlex.quote(str(nginx / 'nginx.conf'))} \"$@\""),
        ("systemctl", f"docker exec {name} nginx -c {shlex.quote(str(nginx / 'nginx.conf'))} -s reload"),
    ]:
        path = root / "bin" / tool
        path.write_text("#!/bin/sh\n" + command + "\n")
        path.chmod(0o755)

    def config(pre="true", verify="true", page=False, soak=False):
        raw = {
            "version": 1, "app": "fixture", "defaults": {"target": "local"},
            "targets": {"local": {"host": "localhost", "method": "local", "dir": str(root / "app")}},
            "services": {
                "ingress": {"deployer": "nginx-vhost", "enabled": False, "config": {
                    "conf": "source/site.conf", "ssl": False,
                    "maintenance": {"health_path": "/health", "retry_after": 90,
                                    **({"page": "custom.html"} if page else {})}}},
                "migration": {"deployer": "commands", "maintenance": "ingress", "pre": [{"ssh": pre}],
                              "config": {"steps": [{"ssh": "true"}]}, "verify": [{"remote_command": verify}]},
            },
        }
        if soak:
            raw["services"]["migration"]["soak"] = {"for": "2s", "every": "1s"}
        (root / "config.yml").write_text(json.dumps(raw))
        (root / "source/site.conf").write_text(original)

    def cli(*args, expected=0):
        result = subprocess.run([str(binary), "--config", str(root / "config.yml"), *args],
                                env=env, cwd=root, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        output = result.stdout + result.stderr
        print("$ deliver", " ".join(args), "\n" + output, flush=True)
        assert result.returncode == expected, (result.returncode, output)
        if args[0] == "deploy" and "--json" in args:
            events = [json.loads(line) for line in result.stdout.splitlines() if line]
            assert events[-1]["event"] == "deploy.outcome" and events[-1]["ok"]
        return output

    def request(path="/", method="GET"):
        req = urllib.request.Request(url + path, method=method)
        try:
            response = urllib.request.urlopen(req, timeout=5)
        except urllib.error.HTTPError as error:
            response = error
        return response.status, dict(response.headers), response.read().decode()

    def expect_status(status):
        # macOS bind mounts can take a moment to expose marker changes to Linux.
        for _ in range(100):
            response = request()
            if response[0] == status:
                return response
            time.sleep(0.05)
        raise AssertionError((status, response))

    try:
        run("docker", "run", "--rm", "-d", "--name", name, "-p", "127.0.0.1::80", "-v", f"{root}:{root}",
            "nginx:alpine", "nginx", "-c", str(nginx / "nginx.conf"), "-g", "daemon off;")
        port = run("docker", "port", name, "80").strip().split(":")[-1]
        url = f"http://127.0.0.1:{port}"
        for _ in range(100):
            try:
                if request()[0] == 200:
                    break
            except (OSError, urllib.error.URLError):
                pass
            time.sleep(0.1)
        expect_status(200)
        config()
        capture(url, "01-live.png")
        cli("maintenance", "on")
        # Allow the old nginx worker to drain after reload.
        for _ in range(100):
            if request()[0] == 503:
                break
            time.sleep(0.05)
        time.sleep(0.5)  # reload is asynchronous; old workers finish accepting first
        for path, method in [("/", "GET"), ("/missing?x=1", "GET"), ("/submit", "POST"), ("/asset.css", "HEAD")]:
            status, headers, body = request(path, method)
            assert status == 503, (path, method, status, body)
            assert headers["Retry-After"] == "90", headers
            assert headers["Cache-Control"] == "no-store", headers
            if method != "HEAD":
                assert "Back shortly" in body, body
            print(f"HTTP {method} {path}: {status}; Retry-After={headers['Retry-After']}; Cache-Control={headers['Cache-Control']}", flush=True)
        assert request("/health?probe=1")[0] == 200
        capture(url, "02-maintenance.png")
        assert '"maintenance": true' in cli("status", "--json", "--service", "ingress")
        assert "maintenance   ON" in cli("status", "--service", "ingress")
        assert "maintenance   ON" in cli("status", "--service", "migration")
        assert "maintenance   ON" in cli("status")
        cli("maintenance", "on")
        assert conf.read_text().count("# deliver maintenance gate") == 2  # literal-dollar map + server gate
        cli("maintenance", "off")
        expect_status(200)
        assert request("/busy")[2] == "App is busy"
        assert '"maintenance": false' in cli("status", "--json", "--service", "ingress")
        print("PASS: on/off, repeat on, all paths, POST/HEAD, headers, health bypass, text/JSON status", flush=True)

        marker = str(conf) + ".deliver-maintenance"
        config(pre=f"test -f {shlex.quote(marker)}", verify=f"test -f {shlex.quote(marker)}", soak=True)
        cli("deploy", "--service", "migration", "--sha", "a" * 40, "--yes", "--json")
        expect_status(200)
        config(pre="false")
        failed = cli("deploy", "--service", "migration", "--sha", "b" * 40, "--yes", expected=1)
        assert "maintenance remains on" in failed and "deliver maintenance off" in failed
        assert "--config " in failed and str(root / "config.yml") in failed
        expect_status(503)
        cli("maintenance", "off")
        config(verify="false")
        cli("deploy", "--service", "migration", "--sha", "c" * 40, "--yes", expected=1)
        expect_status(503)
        cli("maintenance", "off")
        config(verify="false")
        before = conf.read_text()
        rolled_back = cli("deploy", "--service", "ingress", "--service", "migration", "--sha", "e" * 40, "--yes", expected=1)
        assert "restored previous vhost" in rolled_back
        expect_status(503)
        assert conf.read_text() == before
        cli("maintenance", "off")
        config()
        cli("deploy", "--service", "migration", "--sha", "d" * 40, "--yes", "--dry-run")
        expect_status(200)
        print("PASS: enabled before pre and verify/soak, JSON output valid, cleared after success, retained through pre/verify failures and nginx rollback, dry run unchanged", flush=True)

        custom = "<!doctype html><title>Planned update</title><h1>Back after this update</h1><!-- literal ' $uri \\ newline\n" + "é" * 5000 + " -->"
        (root / "custom.html").write_text(custom)
        config(page=True)
        cli("maintenance", "on")
        expect_status(503)
        time.sleep(0.5)
        assert request()[2] == custom
        capture(url, "03-custom-page.png")
        (root / "custom.html").unlink()
        # Recovery does not need the optional local page to exist.
        cli("maintenance", "off")
        expect_status(200)
        capture(url, "04-restored.png")
        print("PASS: custom HTML and recovery without local page; 3 behavior groups passed", flush=True)
    finally:
        try:
            if page_id:
                if recording:
                    print(run(orca, "exec", "--page", page_id, "--command", "record stop", "--json"), flush=True)
                    run("ffmpeg", "-y", "-i", str(Path(proof) / "05-walkthrough.webm"),
                        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-movflags", "+faststart",
                        str(Path(proof) / "05-walkthrough.mp4"))
                run(orca, "tab", "close", "--page", page_id, "--json")
        finally:
            run("docker", "stop", name)
