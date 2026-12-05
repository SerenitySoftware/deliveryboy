#![cfg(unix)]

use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Runner(PathBuf);

impl Runner {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "deliver-action-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join("deliveryboy-bin")).unwrap();
        std::fs::copy(
            env!("CARGO_BIN_EXE_deliver"),
            path.join("deliveryboy-bin/deliver"),
        )
        .unwrap();
        Self(path)
    }
}

#[test]
fn action_installs_only_archives_with_a_matching_checksum() {
    let action: serde_yaml::Value = serde_yaml::from_str(include_str!("../action.yml")).unwrap();
    let script = action["runs"]["steps"][0]["run"].as_str().unwrap();
    let runner = Runner::new();
    let assets = runner.0.join("assets");
    std::fs::create_dir(&assets).unwrap();
    let archive = "deliveryboy-0.4.1-x86_64-unknown-linux-gnu.tar.gz";
    assert!(Command::new("tar")
        .arg("-czf")
        .arg(assets.join(archive))
        .arg("-C")
        .arg(runner.0.join("deliveryboy-bin"))
        .arg("deliver")
        .status()
        .unwrap()
        .success());
    let hash = format!(
        "{:x}",
        Sha256::digest(std::fs::read(assets.join(archive)).unwrap())
    );
    let gh = runner.0.join("gh");
    std::fs::write(&gh, "#!/bin/bash\ncp \"$TEST_ASSETS_DIR\"/* \"${!#}\"/\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (manifest, expected) in [
        (format!("{hash}  {archive}\n"), 0),
        (format!("{}  {archive}\n", "0".repeat(64)), 2),
        (format!("{hash}  other.tar.gz\n"), 2),
    ] {
        let binary = runner.0.join("deliveryboy-bin/deliver");
        if binary.exists() {
            std::fs::remove_file(&binary).unwrap();
        }
        std::fs::write(assets.join("SHA256SUMS"), manifest).unwrap();
        let output = Command::new("bash")
            .args(["-e", "-o", "pipefail", "-c", script])
            .env("RUNNER_TEMP", &runner.0)
            .env("TMPDIR", &runner.0)
            .env("GITHUB_PATH", runner.0.join("github-path"))
            .env("DB_VERSION", "0.4.1")
            .env("RUNNER_OS", "Linux")
            .env("RUNNER_ARCH", "X64")
            .env("TEST_ASSETS_DIR", &assets)
            .env(
                "PATH",
                format!("{}:{}", runner.0.display(), std::env::var("PATH").unwrap()),
            )
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
        assert_eq!(binary.exists(), expected == 0, "{output:?}");
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn action_reports_success_and_failure_with_github_bash_flags() {
    let action: serde_yaml::Value = serde_yaml::from_str(include_str!("../action.yml")).unwrap();
    let script = action["runs"]["steps"][1]["run"].as_str().unwrap();
    let runner = Runner::new();
    for (config, expected) in [(".deliver.yml", 0), ("missing.yml", 2)] {
        let output_file = runner.0.join("output");
        std::fs::write(&output_file, "").unwrap();
        let output = Command::new("bash")
            .args([
                "--noprofile",
                "--norc",
                "-e",
                "-o",
                "pipefail",
                "-c",
                script,
            ])
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/action"))
            .env("RUNNER_TEMP", &runner.0)
            .env("GITHUB_OUTPUT", &output_file)
            .env("DB_COMMAND", "validate")
            .env("DB_ARGS", "")
            .env("DB_CONFIG", config)
            .env("DB_TARGET", "production")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
        let outputs = std::fs::read_to_string(&output_file).unwrap();
        assert!(outputs.contains("version=deliver "), "{outputs}");
        assert!(
            outputs.contains(&format!("exit-code={expected}\n")),
            "{outputs}"
        );
    }
}
