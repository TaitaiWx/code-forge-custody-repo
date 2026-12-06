use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Read},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use tokio::process::Command;

use crate::{
    ReadRepository,
    merge_candidate::{MergeCandidateError, bounded_read},
    nofollow_options,
};

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const CONFIG_KEYS: &str =
    r"^(merge\.default|merge\..*\.(driver|recursive)|filter\..*\.(clean|smudge|process))$";

#[derive(Default)]
pub struct MergeDriverPolicy(BTreeMap<String, Vec<String>>);

impl MergeDriverPolicy {
    pub fn from_json(value: &str) -> Result<Self> {
        if value.trim().is_empty() {
            return Ok(Self::default());
        }
        ensure!(
            value.len() as u64 <= MAX_CONFIG_BYTES,
            "merge driver policy exceeds its size limit"
        );
        let definitions: BTreeMap<String, Vec<String>> =
            serde_json::from_str(value).map_err(|_| {
                anyhow::anyhow!("merge driver policy must be a JSON object of argument lists")
            })?;
        for (name, words) in &definitions {
            let Some((program, args)) = words.split_first() else {
                anyhow::bail!("merge driver policy requires an executable");
            };
            ensure!(
                driver_name(name) && !builtin(name),
                "invalid custom merge driver name"
            );
            ensure!(
                Path::new(program).is_absolute() && literal_word(program),
                "merge driver requires a literal absolute executable path"
            );
            ensure!(
                args.iter().all(|word| literal_word(word)
                    || matches!(word.as_str(), "%O" | "%A" | "%B" | "%L" | "%P")),
                "merge driver arguments must be literal words or standalone Git placeholders"
            );
        }
        Ok(Self(definitions))
    }
}

#[derive(Default)]
pub(crate) struct MergeConfig {
    options: Vec<String>,
    attributes: Option<Vec<u8>>,
}

#[derive(Default)]
struct Driver<'a> {
    command: Option<&'a str>,
    recursive: Option<&'a str>,
}

impl MergeConfig {
    pub(crate) async fn read(git: &ReadRepository, policy: &MergeDriverPolicy) -> Result<Self> {
        let (status, bytes) = bounded_read(
            git,
            &[
                "config",
                "--includes",
                "--null",
                "--get-regexp",
                CONFIG_KEYS,
            ],
            MAX_CONFIG_BYTES,
        )
        .await?;
        ensure!(
            matches!(status.code(), Some(0 | 1)),
            "could not verify merge configuration"
        );
        let options = if bytes.is_empty() {
            Vec::new()
        } else {
            let records = bytes
                .strip_suffix(b"\0")
                .context("incomplete merge configuration")?;
            parse_options(std::str::from_utf8(records)?, policy)?
        };
        let path = git.path.join("info");
        let attributes = tokio::task::spawn_blocking(move || read_attributes(&path))
            .await
            .context("join repository attribute inspection")??;
        Ok(Self {
            options,
            attributes,
        })
    }

    pub(crate) fn apply(&self, command: &mut Command) {
        for option in &self.options {
            command.arg("-c").arg(option);
        }
    }

    pub(crate) async fn install_attributes(&self, scratch: &Path) -> Result<()> {
        if let Some(attributes) = &self.attributes {
            let info = scratch.join(".git/info");
            tokio::fs::create_dir_all(&info).await?;
            tokio::fs::write(info.join("attributes"), attributes).await?;
        }
        Ok(())
    }
}

fn parse_options(text: &str, policy: &MergeDriverPolicy) -> Result<Vec<String>> {
    let rejected = || MergeCandidateError::CustomDriver;
    let mut drivers = BTreeMap::<&str, Driver<'_>>::new();
    let mut default = None;
    for record in text.split('\0') {
        let (key, value) = record.split_once('\n').ok_or_else(rejected)?;
        if key == "merge.default" {
            default = Some(value);
            continue;
        }
        let (driver, option) = key
            .strip_prefix("merge.")
            .and_then(|key| key.rsplit_once('.'))
            .ok_or_else(rejected)?;
        if !driver_name(driver) || builtin(driver) {
            return Err(rejected().into());
        }
        let entry = drivers.entry(driver).or_default();
        match option {
            "driver" => entry.command = Some(value),
            "recursive" => entry.recursive = Some(value),
            _ => return Err(rejected().into()),
        }
    }
    let is_known = |driver| builtin(driver) || drivers.contains_key(driver);
    let mut options = Vec::new();
    if let Some(driver) = default {
        ensure!(is_known(driver), rejected());
        options.push(format!("merge.default={driver}"));
    }
    for (name, driver) in &drivers {
        let allowed = policy.0.get(*name).ok_or_else(rejected)?;
        let configured = driver.command.ok_or_else(rejected)?;
        ensure!(
            configured
                .bytes()
                .all(|byte| !byte.is_ascii_control() || byte == b'\t')
                && configured
                    .split_ascii_whitespace()
                    .eq(allowed.iter().map(String::as_str)),
            rejected()
        );
        if let Some(recursive) = driver.recursive {
            ensure!(is_known(recursive), rejected());
            options.push(format!("merge.{name}.recursive={recursive}"));
        }
        // Only build the command from operator-supplied words. Git shell-quotes
        // %P itself and the other supported placeholders contain no shell syntax.
        options.push(format!("merge.{name}.driver={}", allowed.join(" ")));
    }
    Ok(options)
}

fn driver_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn builtin(name: &str) -> bool {
    matches!(name, "text" | "binary" | "union")
}

fn literal_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./:+=@,-".contains(&byte))
}

fn read_attributes(info: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(info) {
        Ok(metadata) => ensure!(
            metadata.is_dir(),
            "repository Git info directory must be a local directory"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let path = info.join("attributes");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => ensure!(
            metadata.is_file(),
            "repository Git attributes must be a regular file"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let file = nofollow_options().read(true).open(&path)?;
    ensure!(
        file.metadata()?.is_file(),
        "repository Git attributes must be a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_CONFIG_BYTES,
        "repository Git attributes exceed the size limit"
    );
    Ok(Some(bytes))
}
