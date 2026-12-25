use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{json, Value};

const SECRET_ID: &str = "secret_provider_fixture";
const SECRET_NAME: &str = "SORREL_SECRET_PROVIDER_FIXTURE";

#[test]
fn secret_run_respects_declared_providers_and_explicit_overrides() {
    for (provider, dotenv_path, environment_value, override_provider, expected) in [
        ("env", None, Some("fixture-env"), None, "fixture-env"),
        ("sorrel-vault", Some(".env"), None, None, "fixture-dotenv"),
        (
            "dotenv:fixture.env",
            Some("fixture.env"),
            None,
            None,
            "fixture-dotenv",
        ),
        (
            "env",
            Some(".env"),
            Some("fixture-env"),
            Some("dotenv:.env"),
            "fixture-dotenv",
        ),
        (
            "dotenv",
            Some(".env"),
            Some("fixture-env"),
            Some("env"),
            "fixture-env",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        cli(root, None).arg("init").assert().success();
        fs::write(
            root.join("sorrel.secrets.yml"),
            format!(
                "secretRefs:\n  - id: {SECRET_ID}\n    name: {SECRET_NAME}\n    provider: {provider}\n    environment: dev\n    required: true\n"
            ),
        )
        .unwrap();
        if let Some(path) = dotenv_path {
            fs::write(root.join(path), format!("{SECRET_NAME}=fixture-dotenv\n")).unwrap();
        }
        cli(root, None)
            .args([
                "grant",
                "create",
                "--local-demo",
                "--action",
                "secret.inject",
                "--secret",
                SECRET_ID,
                "--agent",
                "agent_mock_cli",
                "--environment",
                "dev",
            ])
            .assert()
            .success();

        let mut get = cli(root, environment_value);
        get.args(["secret", "get", SECRET_ID, "--reveal", "--json"]);
        if let Some(override_provider) = override_provider {
            get.args(["--provider", override_provider]);
        }
        let get_output = get.assert().success();
        let revealed: Value = serde_json::from_slice(&get_output.get_output().stdout).unwrap();
        assert_eq!(revealed["value"], expected);

        // The first use of a secret generates this file.
        let _ = fs::remove_file(root.join("secretspec.toml"));
        let mut run = cli(root, environment_value);
        run.args(["secret", "run", "--secret", SECRET_ID, "--json"]);
        if let Some(override_provider) = override_provider {
            run.args(["--provider", override_provider]);
        }
        // The child verifies injection without printing even synthetic secret values.
        run.args([
            "--",
            "node",
            "--eval",
            &format!("process.exit(process.env.{SECRET_NAME} === '{expected}' ? 0 : 17)"),
        ]);
        let run_output = run.assert().success();
        let result: Value = serde_json::from_slice(&run_output.get_output().stdout).unwrap();
        assert_eq!(result["exitCode"], 0);
        assert_eq!(result["status"], "completed");
        assert_eq!(result["injected"], json!([SECRET_NAME]));
        let expected_provider = override_provider.unwrap_or(match provider {
            "sorrel-vault" | "dotenv" => "dotenv:.env",
            other => other,
        });
        if let Some(expected_path) = expected_provider.strip_prefix("dotenv:") {
            let actual_provider = result["provider"].as_str().expect("provider string");
            let actual_path = actual_provider
                .strip_prefix("dotenv:")
                .expect("dotenv provider");
            assert_eq!(
                root.join(actual_path).canonicalize().unwrap(),
                root.join(expected_path).canonicalize().unwrap(),
                "provider paths must identify the exact selected dotenv file"
            );
        } else {
            assert_eq!(result["provider"], expected_provider);
        }
        assert!(!String::from_utf8_lossy(&run_output.get_output().stdout).contains(expected));
    }
}

/// The provider answers only after the files were exchanged for others.
#[cfg(unix)]
#[test]
fn secrets_are_not_given_to_a_program_that_was_exchanged_meanwhile() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    cli(root, None).arg("init").assert().success();
    fs::write(
        root.join("sorrel.secrets.yml"),
        format!(
            "secretRefs:\n  - id: {SECRET_ID}\n    name: {SECRET_NAME}\n    provider: dotenv:slow.env\n    environment: dev\n    required: true\n"
        ),
    )
    .unwrap();
    fs::write(root.join("script.sh"), "true\n").unwrap();
    fs::write(root.join("slow.env"), format!("{SECRET_NAME}=synthetic\n")).unwrap();
    let grant = [
        "grant",
        "create",
        "--local-demo",
        "--action",
        "secret.inject",
        "--secret",
        SECRET_ID,
        "--agent",
        "agent_mock_cli",
        "--environment",
        "dev",
    ];
    for args in [
        &grant[..],
        // Generates a configuration file, which is recorded with the rest.
        &["secret", "get", SECRET_ID, "--reveal"],
        &["change", "create", "-m", "first"],
        &["lane", "create", "--name", "other"],
        &["lane", "switch", "other"],
    ] {
        cli(root, None).args(args).assert().success();
    }
    fs::write(root.join("script.sh"), "touch ran\n").unwrap();
    cli(root, None)
        .args(["change", "create", "-m", "second"])
        .assert()
        .success();
    fs::remove_file(root.join("slow.env")).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(root.join("slow.env"))
        .status()
        .unwrap();
    assert!(made.success());

    let mut run = std::process::Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .current_dir(root)
        .env("SORREL_LOCAL_DEMO", "1")
        .args([
            "secret",
            "run",
            "--secret",
            SECRET_ID,
            "--",
            "sh",
            "script.sh",
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Opening waits for the provider to read.
    let mut provider = fs::OpenOptions::new()
        .write(true)
        .open(root.join("slow.env"))
        .unwrap();
    cli(root, None)
        .args(["lane", "switch", "lane_main"])
        .assert()
        .success();
    std::io::Write::write_all(
        &mut provider,
        format!("{SECRET_NAME}=synthetic\n").as_bytes(),
    )
    .unwrap();
    drop(provider);
    let mut stderr = String::new();
    std::io::Read::read_to_string(run.stderr.as_mut().unwrap(), &mut stderr).unwrap();
    assert!(!run.wait().unwrap().success());
    assert!(stderr.contains("changed the workspace"), "{stderr}");
    assert!(!root.join("ran").exists());
}

fn cli(root: &Path, environment_value: Option<&str>) -> Command {
    let mut command = Command::cargo_bin("sorrel").unwrap();
    command
        .current_dir(root)
        .env_remove(SECRET_NAME)
        .env("SORREL_LOCAL_DEMO", "1");
    if let Some(value) = environment_value {
        command.env(SECRET_NAME, value);
    }
    command
}
