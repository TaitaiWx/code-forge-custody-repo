use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

use tempfile::{TempDir, tempdir};

struct Installation {
    directory: TempDir,
    data: PathBuf,
}

impl Installation {
    fn new() -> Self {
        let directory = tempdir().expect("create disposable Forge installation");
        let data = directory.path().join("data");
        fs::create_dir(&data).expect("create Forge data directory");
        Self { directory, data }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_forged"));
        for (name, _) in env::vars_os() {
            if name.as_encoded_bytes().starts_with(b"FORGED_") {
                command.env_remove(name);
            }
        }
        command
            .env("FORGED_DB_DRIVER", "sqlite")
            .env("FORGED_DATA_DIR", &self.data);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        run(self.command().args(args))
    }

    fn with_password(&self, args: &[&str], password: &str) -> Output {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start forged with password input");
        writeln!(
            child.stdin.take().expect("password input pipe"),
            "{password}"
        )
        .expect("write password");
        child.wait_with_output().expect("collect forged output")
    }

    fn init(&self, username: &str, email: &str) -> Output {
        self.with_password(
            &[
                "init",
                "--password-stdin",
                "--admin",
                username,
                "--email",
                email,
            ],
            "operator-test-password",
        )
    }

    fn initialized() -> Self {
        let installation = Self::new();
        succeeded(installation.init("admin", "admin@example.test"));
        installation
    }
}

fn run(command: &mut Command) -> Output {
    command.output().expect("run forged")
}

fn succeeded(output: Output) -> String {
    assert!(
        output.status.success(),
        "expected success: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("forged stdout is UTF-8")
}

fn rejected(output: Output, diagnostics: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected failure, got stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        diagnostics.is_empty() || diagnostics.iter().any(|text| stderr.contains(text)),
        "expected one of {diagnostics:?}, got stderr: {stderr}"
    );
}

fn users(output: &str) -> impl Iterator<Item = Vec<&str>> {
    output.lines().filter_map(|line| {
        let columns: Vec<_> = line.split_whitespace().collect();
        columns.first()?.parse::<i64>().ok()?;
        Some(columns)
    })
}

#[test]
fn init_preserves_the_original_administrator_on_retry() {
    let installation = Installation::initialized();
    let _ = installation.init("second-admin", "second@example.test");
    let output = succeeded(installation.run(&["user", "list"]));
    let accounts: Vec<_> = users(&output).collect();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].get(1), Some(&"admin"));
    assert_eq!(accounts[0].get(3), Some(&"yes"));
}

#[test]
fn version_identifies_the_binary() {
    let installation = Installation::new();
    let output = succeeded(installation.run(&["version"]));
    assert!(output.starts_with("forged "), "{output}");
}

#[test]
fn user_lifecycle_preserves_account_and_audit_rules() {
    let installation = Installation::initialized();
    succeeded(installation.with_password(
        &["user", "add", "alice", "--email", "alice@example.test"],
        "alice-password",
    ));
    rejected(
        installation.with_password(
            &["user", "add", "bob", "--email", "bob@example.test"],
            "short",
        ),
        &[],
    );
    rejected(
        installation.with_password(&["user", "add", "alice"], "another-password"),
        &[],
    );

    let accounts = succeeded(installation.run(&["user", "list"]));
    for username in ["admin", "alice"] {
        assert!(users(&accounts).any(|account| account.get(1) == Some(&username)));
    }
    succeeded(installation.with_password(&["user", "passwd", "alice"], "new-password"));
    for action in ["disable", "disable", "enable"] {
        succeeded(installation.run(&["user", action, "alice"]));
    }
    for quota in ["5GB", "0"] {
        succeeded(installation.run(&["user", "quota", "alice", quota]));
    }
    rejected(
        installation.run(&["user", "quota", "alice", "abc"]),
        &["quota size", "parse size"],
    );

    succeeded(installation.run(&["user", "delete", "alice"]));
    let accounts = succeeded(installation.run(&["user", "list"]));
    assert!(!users(&accounts).any(|account| account.get(1) == Some(&"alice")));
    rejected(
        installation.run(&["user", "enable", "alice"]),
        &["not found"],
    );
    rejected(
        installation.run(&["user", "delete", "admin"]),
        &["last active site administrator"],
    );
    rejected(
        installation.with_password(
            &["user", "add", "alice", "--email", "new@example.test"],
            "another-password",
        ),
        &[],
    );

    for action in ["user.disable", "user.enable", "user.delete"] {
        let output =
            succeeded(installation.run(&["audit", "tail", "-n", "50", "--action", action]));
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(lines.len(), 2, "{output}");
        let event: Vec<_> = lines[1].split('\t').collect();
        assert_eq!(event.get(2), Some(&action), "{output}");
        let user_id = event.get(3).and_then(|value| value.strip_prefix("user/"));
        assert!(
            user_id.is_some_and(|id| id.parse::<u64>().is_ok()),
            "{output}"
        );
        assert_eq!(event.get(5), Some(&r#"{"source":"cli"}"#), "{output}");
    }
}

#[test]
fn repo_commands_handle_an_empty_installation() {
    let installation = Installation::initialized();
    succeeded(installation.run(&["repo", "list"]));
    for action in ["archive", "unarchive"] {
        rejected(
            installation.run(&["repo", action, "admin/no-such-repo"]),
            &["repo not found", "repository not found"],
        );
    }
}

#[test]
fn doctor_detects_unavailable_artifact_storage() {
    let installation = Installation::initialized();
    succeeded(installation.run(&["doctor"]));
    let artifacts = installation.data.join("artifacts");
    fs::rename(&artifacts, installation.data.join("artifacts-original"))
        .expect("isolate artifact directory");
    fs::File::create(artifacts).expect("block the artifact directory with a file");
    rejected(
        installation.run(&["doctor"]),
        &["artifacts directory unavailable"],
    );
}

#[test]
fn backup_restores_users_and_refuses_to_overwrite_the_source() {
    let installation = Installation::initialized();
    let archive = installation.directory.path().join("backup.tar.gz");
    succeeded(run(installation.command().arg("backup").arg(&archive)));
    assert!(fs::metadata(&archive).expect("backup archive").len() > 0);

    let restored = installation.directory.path().join("restored");
    fs::create_dir(&restored).expect("create empty restore directory");
    succeeded(run(installation
        .command()
        .env("FORGED_DATA_DIR", &restored)
        .arg("restore")
        .arg(&archive)));
    rejected(
        run(installation.command().arg("restore").arg(&archive)),
        &["is not empty; pass --force"],
    );
    let accounts = succeeded(run(installation
        .command()
        .env("FORGED_DATA_DIR", &restored)
        .args(["user", "list"])));
    assert!(users(&accounts).any(|account| account.get(1) == Some(&"admin")));
}
