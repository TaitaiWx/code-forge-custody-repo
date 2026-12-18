use crate::{configure_git, open_git_lock};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use regex::bytes::{Regex, RegexBuilder};
use serde::Serialize;
use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdout;
use tokio::time::{Instant, sleep_until, timeout};

pub(crate) const MAX_OBJECTS: usize = 20_000;
pub(crate) const MAX_OBJECT_BYTES: usize = 16 << 20;
pub(crate) const MAX_SCAN_BYTES: usize = 128 << 20;
pub(crate) const MAX_FINDINGS: usize = 20;
pub(crate) const SCAN_TIMEOUT: Duration = Duration::from_secs(12);
const SCAN_QUEUE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScanFailure {
    ScanLimit,
    Timeout,
    Unavailable,
}

impl From<io::Error> for ScanFailure {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}

type ScanResult<T> = std::result::Result<T, ScanFailure>;

#[derive(Serialize)]
pub struct SecretFinding {
    pub rule: &'static str,
    pub object: String,
    pub kind: &'static str,
    pub line: usize,
}

pub struct PushSecretScan {
    findings: Option<Vec<SecretFinding>>,
    failure: Option<ScanFailure>,
}

impl PushSecretScan {
    pub fn complete(&self) -> bool {
        self.failure.is_none()
    }

    pub fn has_findings(&self) -> bool {
        self.findings
            .as_ref()
            .is_some_and(|findings| !findings.is_empty())
    }

    /// Only rule and object metadata leave the scanner.
    pub fn alert(&self) -> Option<String> {
        self.findings.as_ref()?.first().map(|finding| {
            format!(
                "{} in {} at line {} (object {})",
                finding.rule, finding.kind, finding.line, finding.object
            )
        })
    }

    pub fn audit_detail(&self, blocked: bool) -> Result<String> {
        self.audit_detail_for(blocked, "push")
    }

    pub fn audit_detail_for(&self, blocked: bool, origin: &'static str) -> Result<String> {
        #[derive(Serialize)]
        struct Detail<'a> {
            outcome: &'static str,
            origin: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            reason: Option<ScanFailure>,
            findings: Option<&'a [SecretFinding]>,
            complete: bool,
        }
        Ok(serde_json::to_string(&Detail {
            outcome: if blocked { "blocked" } else { "reported" },
            origin,
            reason: self.failure,
            findings: self.findings.as_deref(),
            complete: self.complete(),
        })?)
    }
}

/// Scan a proposed commit message before it is written as a Git object.
pub fn scan_commit_message(message: &str) -> PushSecretScan {
    scan_texts(&[("", "message", message.as_bytes())])
}

/// Scan proposed file text even when its Git object would already be reachable.
pub fn scan_file_content(content: &str) -> PushSecretScan {
    scan_texts(&[("", "blob", content.as_bytes())])
}

pub(crate) fn scan_file_commit<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    commit: &str,
    message: &str,
) -> PushSecretScan {
    let mut inputs = files
        .into_iter()
        .map(|(oid, text)| (oid, "blob", text))
        .collect::<Vec<_>>();
    inputs.push((commit, "message", message.as_bytes()));
    scan_texts(&inputs)
}

fn scan_texts(inputs: &[(&str, &'static str, &[u8])]) -> PushSecretScan {
    if inputs
        .iter()
        .any(|(_, _, text)| text.len() > MAX_OBJECT_BYTES)
        || inputs.iter().map(|(_, _, text)| text.len()).sum::<usize>() > MAX_SCAN_BYTES
    {
        return PushSecretScan {
            findings: None,
            failure: Some(ScanFailure::ScanLimit),
        };
    }
    PushSecretScan {
        findings: Some(
            inputs
                .iter()
                .filter_map(|&(id, kind, text)| scan_text(id, kind, text))
                .collect(),
        ),
        failure: None,
    }
}

/// Validate a receive-pack quarantine against the repository's objects directory.
pub fn validated_push_quarantine(
    repo_path: &Path,
    quarantine: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let Some(quarantine) = quarantine.filter(|path| !path.as_os_str().is_empty()) else {
        return Ok(None);
    };
    let name = quarantine.file_name().context("invalid Git quarantine")?;
    let bytes = name.as_encoded_bytes();
    // Git 2.29–2.34 uses incoming-XXXXXX. Git 2.35 added the tmp_objdir prefix.
    let suffix = bytes
        .strip_prefix(b"tmp_objdir-incoming-")
        .or_else(|| bytes.strip_prefix(b"incoming-"));
    ensure!(
        quarantine.is_absolute()
            && suffix.is_some_and(
                |value| value.len() == 6 && value.iter().all(u8::is_ascii_alphanumeric)
            ),
        "invalid Git quarantine"
    );
    let objects = repo_path.join("objects").canonicalize()?;
    let resolved = quarantine
        .canonicalize()
        .context("invalid Git quarantine")?;
    ensure!(
        resolved == objects.join(name) && resolved.is_dir(),
        "invalid Git quarantine"
    );
    Ok(Some(resolved))
}

/// Open Git for policy inspection with the same object visibility as receive-pack.
pub fn git_push_command(repo_path: &Path, quarantine: Option<&Path>) -> Result<Command> {
    let quarantine = validated_push_quarantine(repo_path, quarantine)?;
    let mut command = Command::new(crate::git_executable());
    command
        .env_clear()
        .env("GIT_ALLOW_PROTOCOL", "")
        .stderr(Stdio::null());
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    configure_git(&mut command, repo_path);
    if let Some(quarantine) = quarantine {
        let objects = quarantine.parent().context("invalid Git quarantine")?;
        command
            .env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                quote_object_path(objects),
            )
            .env("GIT_OBJECT_DIRECTORY", quarantine);
    }
    Ok(command)
}

pub(crate) fn quote_object_path(path: &Path) -> String {
    // Git parses the alternate list as C-quoted paths, including path separators
    // such as ':' inside quotes and octal escapes for non-UTF-8 path bytes.
    let mut quoted = String::from("\"");
    for &byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'"' | b'\\' | 0..=31 | 127..=255 => {
                write!(&mut quoted, "\\{byte:03o}").expect("write to String");
            }
            _ => quoted.push(char::from(byte)),
        }
    }
    quoted.push('"');
    quoted
}

pub async fn scan_push_secrets(
    git_root: &Path,
    repo_path: &Path,
    quarantine: Option<&Path>,
    tips: &[String],
) -> PushSecretScan {
    let mut findings = None;
    let failure = if tips.is_empty() {
        findings = Some(Vec::new());
        None
    } else {
        timeout(SCAN_TIMEOUT, async {
            let _slot = acquire_scan_slot(git_root).await?;
            scan_objects(repo_path, quarantine, tips, &mut findings).await
        })
        .await
        .unwrap_or(Err(ScanFailure::Timeout))
        .err()
    };
    PushSecretScan { findings, failure }
}

pub(crate) async fn acquire_scan_slot(root: &Path) -> ScanResult<File> {
    if let Some(slot) = try_slots(root, ".forged-secret-scan-slots", 4)? {
        return Ok(slot);
    }
    // The receive hook runs in a separate process for each push. Lock files
    // preserve the active and pending scan limits across hook processes.
    let _waiting =
        try_slots(root, ".forged-secret-scan-waiters", 8)?.ok_or(ScanFailure::Unavailable)?;
    let deadline = Instant::now() + SCAN_QUEUE_TIMEOUT;
    loop {
        if let Some(slot) = try_slots(root, ".forged-secret-scan-slots", 4)? {
            return Ok(slot);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ScanFailure::Unavailable);
        }
        sleep_until(deadline.min(now + Duration::from_millis(50))).await;
    }
}

fn try_slots(root: &Path, namespace: &str, slots: i64) -> ScanResult<Option<File>> {
    for id in 1..=slots {
        let slot = open_git_lock(root, namespace, id).map_err(|_| ScanFailure::Unavailable)?;
        match FileExt::try_lock_exclusive(&slot) {
            Ok(()) => return Ok(Some(slot)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

async fn scan_objects(
    repo_path: &Path,
    quarantine: Option<&Path>,
    tips: &[String],
    findings: &mut Option<Vec<SecretFinding>>,
) -> ScanResult<()> {
    let mut input = Vec::new();
    for tip in tips {
        if !valid_object_id(tip.as_bytes()) {
            return Err(ScanFailure::Unavailable);
        }
        input.extend_from_slice(tip.as_bytes());
        input.push(b'\n');
    }

    let mut walk = git_push_command(repo_path, quarantine).map_err(|_| ScanFailure::Unavailable)?;
    let findings = findings.insert(Vec::new());
    walk.args([
        "rev-list",
        "--objects",
        "--no-object-names",
        "--stdin",
        "--not",
        "--branches",
        "--tags",
    ]);
    let mut ids = Vec::new();
    let walk_result = git_output(walk, &input, async |reader| {
        collect_objects(reader, &mut ids).await
    })
    .await;
    if ids.is_empty()
        || matches!(
            walk_result,
            Err(ScanFailure::Timeout | ScanFailure::Unavailable)
        )
    {
        return walk_result;
    }

    let mut cat = git_push_command(repo_path, quarantine).map_err(|_| ScanFailure::Unavailable)?;
    cat.args(["cat-file", "--batch"]);
    git_output(cat, &ids, async |reader| {
        inspect_objects(reader, findings).await
    })
    .await?;
    walk_result
}

async fn git_output(
    command: Command,
    input: &[u8],
    read: impl AsyncFnOnce(BufReader<ChildStdout>) -> ScanResult<()>,
) -> ScanResult<()> {
    let mut child = tokio::process::Command::from(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or(ScanFailure::Unavailable)?;
    let stdout = child.stdout.take().ok_or(ScanFailure::Unavailable)?;
    let write = async move {
        stdin.write_all(input).await?;
        drop(stdin);
        Ok(())
    };
    let result = tokio::try_join!(biased; read(BufReader::new(stdout)), write);
    if let Err(error) = result {
        let _ = child.kill().await;
        return Err(error);
    }
    if !child.wait().await?.success() {
        return Err(ScanFailure::Unavailable);
    }
    Ok(())
}

async fn collect_objects(mut reader: BufReader<ChildStdout>, ids: &mut Vec<u8>) -> ScanResult<()> {
    let mut line = Vec::new();
    for _ in 0..MAX_OBJECTS {
        if !read_git_line(&mut reader, &mut line).await? {
            return Ok(());
        }
        if !valid_object_id(&line) {
            return Err(ScanFailure::Unavailable);
        }
        ids.extend_from_slice(&line);
        ids.push(b'\n');
    }
    if read_git_line(&mut reader, &mut line).await? {
        return Err(ScanFailure::ScanLimit);
    }
    Ok(())
}

async fn inspect_objects(
    mut reader: BufReader<ChildStdout>,
    findings: &mut Vec<SecretFinding>,
) -> ScanResult<()> {
    let mut total = 0;
    let mut header = Vec::new();
    let mut payload = Vec::new();
    while read_git_line(&mut reader, &mut header).await? {
        let mut fields = std::str::from_utf8(&header)
            .map_err(|_| ScanFailure::Unavailable)?
            .split_ascii_whitespace();
        let (Some(id), Some(kind), Some(size), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(ScanFailure::Unavailable);
        };
        if !valid_object_id(id.as_bytes()) {
            return Err(ScanFailure::Unavailable);
        }
        let size: usize = size.parse().map_err(|_| ScanFailure::Unavailable)?;
        if size > MAX_OBJECT_BYTES || size > MAX_SCAN_BYTES - total {
            return Err(ScanFailure::ScanLimit);
        }
        total += size;

        let kind = match kind {
            "tree" => "tree",
            "blob" => "blob",
            "commit" => "commit",
            "tag" => "tag",
            _ => return Err(ScanFailure::Unavailable),
        };
        if kind == "tree" {
            let mut tree = (&mut reader).take(size as u64);
            if tokio::io::copy(&mut tree, &mut tokio::io::sink()).await? != size as u64 {
                return Err(ScanFailure::Unavailable);
            }
        } else {
            payload.resize(size, 0);
            reader.read_exact(&mut payload).await?;
            if let Some(finding) = scan_text(id, kind, &payload) {
                findings.push(finding);
            }
        }
        if reader.read_u8().await? != b'\n' {
            return Err(ScanFailure::Unavailable);
        }
        if findings.len() >= MAX_FINDINGS {
            return Err(ScanFailure::ScanLimit);
        }
    }
    Ok(())
}

async fn read_git_line(
    reader: &mut BufReader<ChildStdout>,
    line: &mut Vec<u8>,
) -> ScanResult<bool> {
    line.clear();
    if reader.take(128).read_until(b'\n', line).await? == 0 {
        return Ok(false);
    }
    if line.pop() != Some(b'\n') {
        return Err(ScanFailure::Unavailable);
    }
    Ok(true)
}

pub(crate) fn valid_object_id(id: &[u8]) -> bool {
    matches!(id.len(), 40 | 64) && id.iter().all(u8::is_ascii_hexdigit)
}

const AWS_RULE: &str = "aws-secret-access-key";

// Rule names are persisted and must remain stable across upgrades.
static RULES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        (
            "private-key",
            r"-----BEGIN (?:(?:RSA |DSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY|PGP PRIVATE KEY BLOCK)-----(?:\r?\n|\\n)(?:(?:Proc-Type:[^\r\n]{1,80}|DEK-Info:[^\r\n]{1,120})\r?\n|\r?\n){0,3}[ \t]*[A-Za-z0-9+/=]{20,}",
        ),
        (
            "forge-token",
            r"(?:^|[^A-Za-z0-9_-])(forged_pat_[A-Za-z0-9_-]{32})(?:$|[^A-Za-z0-9_-])",
        ),
        (
            "github-token",
            r"(?:^|[^A-Za-z0-9_])(gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{82})(?:$|[^A-Za-z0-9_])",
        ),
        (
            "gitlab-token",
            r"(?:^|[^A-Za-z0-9_-])(glpat-[A-Za-z0-9_-]{20})(?:$|[^A-Za-z0-9_-])",
        ),
        (
            "slack-token",
            r"(?:^|[^A-Za-z0-9-])(xox[baprs]-[0-9]{9,15}-[0-9]{9,15}-[A-Za-z0-9-]{16,})(?:$|[^A-Za-z0-9-])",
        ),
        (
            AWS_RULE,
            r#"(?i)aws_secret_access_key[ \t"']{0,8}[:=][ \t"']{0,8}([A-Za-z0-9/+=]{40})(?:$|[^A-Za-z0-9/+=])"#,
        ),
    ]
    .into_iter()
    .map(|(name, pattern)| {
        let regex = RegexBuilder::new(pattern)
            .unicode(name == AWS_RULE)
            .build()
            .expect("valid secret scan rule");
        (name, regex)
    })
    .collect()
});

pub(crate) fn scan_text(id: &str, kind: &'static str, payload: &[u8]) -> Option<SecretFinding> {
    let (position, rule) = RULES
        .iter()
        .filter_map(|(rule, pattern)| {
            let position = if *rule == AWS_RULE {
                aws_match_position(pattern, payload)
            } else {
                match_position(pattern, payload)
            }?;
            Some((position, *rule))
        })
        .min_by_key(|(position, _)| *position)?;
    Some(SecretFinding {
        rule,
        object: id.to_owned(),
        kind,
        line: payload[..position].iter().filter(|&&b| b == b'\n').count() + 1,
    })
}

fn match_position(pattern: &Regex, payload: &[u8]) -> Option<usize> {
    let captures = pattern.captures(payload)?;
    Some(captures.get(1).or_else(|| captures.get(0))?.start())
}

fn aws_match_position(pattern: &Regex, payload: &[u8]) -> Option<usize> {
    // Use Unicode case folding while treating invalid UTF-8 bytes as
    // delimiters, including binary data immediately after a credential.
    let mut offset = 0;
    for chunk in payload.utf8_chunks() {
        let valid = chunk.valid().as_bytes();
        if valid.len() >= "aws_secret_access_key=".len() + 40
            && let Some(position) = match_position(pattern, valid)
        {
            return Some(offset + position);
        }
        offset += valid.len() + chunk.invalid().len();
    }
    None
}
