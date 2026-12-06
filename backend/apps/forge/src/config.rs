use std::{
    collections::BTreeMap,
    env,
    fs::{self, DirBuilder, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Config {
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub(crate) active: String,
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub(crate) hosts: BTreeMap<String, Credential>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Credential {
    #[serde(default, deserialize_with = "null_default")]
    pub(crate) user: String,
    #[serde(default, deserialize_with = "null_default")]
    pub(crate) token: String,
}

fn null_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn path() -> PathBuf {
    if let Some(path) = env::var_os("FORGE_CONFIG").filter(|path| !path.is_empty()) {
        return path.into();
    }
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(home)
        .filter(|path| !path.is_empty())
        .map(|home| PathBuf::from(home).join(".config/forge/config.json"))
        .unwrap_or_else(|| PathBuf::from(".forge.json"))
}

fn load_at(path: &Path) -> Result<Config> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Option<Config>>(&bytes)
            .map(Option::unwrap_or_default)
            .with_context(|| format!("parse {}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub(crate) fn load() -> Result<Config> {
    load_at(&path())
}

pub(crate) fn update(edit: impl FnOnce(&mut Config) -> Result<bool>) -> Result<()> {
    let path = path();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut directory = DirBuilder::new();
    directory.recursive(true);

    let mut lock_options = OpenOptions::new();
    lock_options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        directory.mode(0o700);
        lock_options.mode(0o600);
    }

    directory
        .create(parent)
        .context("create config directory")?;
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock = lock_options.open(lock_path).context("open config lock")?;
    lock.lock().context("lock config")?;

    let mut config = load_at(&path)?;
    if edit(&mut config)? {
        let mut temp =
            tempfile::NamedTempFile::new_in(parent).context("create temporary config")?;
        serde_json::to_writer_pretty(&mut temp, &config).context("serialize config")?;
        temp.flush().context("flush config")?;
        temp.as_file().sync_all().context("sync config")?;
        temp.persist(&path)
            .with_context(|| format!("replace {}", path.display()))?;
    }
    Ok(())
}

impl Config {
    pub(crate) fn resolve(&self, host_flag: Option<&str>) -> Result<(String, Credential)> {
        let host = host_flag
            .filter(|host| !host.is_empty())
            .map(str::to_owned)
            .or_else(|| env::var("FORGE_HOST").ok().filter(|host| !host.is_empty()))
            .unwrap_or_else(|| self.active.clone());
        let host = host.trim_end_matches('/');
        if host.is_empty() {
            bail!("no host configured — run `forge auth login --host <url>` first");
        }
        Ok((
            host.into(),
            self.hosts.get(host).cloned().unwrap_or_default(),
        ))
    }
}
