use crate::valid_hash;
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub const LIMIT: u64 = 512 << 20;
pub const BINARIES: [&str; 3] = ["forged", "forged-runner", "forge"];
fn binary(name: &str) -> bool {
    name == "forged-agent" || BINARIES.contains(&name)
}

fn site_path(name: &str) -> bool {
    name.strip_prefix("site/").is_some_and(|rest| {
        rest.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    })
}
fn mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}
pub fn unpack(archive: &Path, dir: &Path, revision: &str, web: bool) -> Result<()> {
    let gz = GzDecoder::new(fs::File::open(archive)?);
    let mut bundle = tar::Archive::new(gz.take(LIMIT + (16 << 20)));
    let mut pending = HashSet::new();
    let mut remaining = LIMIT;
    for (i, item) in bundle.entries()?.enumerate() {
        ensure!(i < 10000, "too many archive entries");
        let mut entry = item?;
        let raw = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        let name = raw.strip_prefix("./").unwrap_or(&raw);
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            let dir_name = name.trim_end_matches('/');
            ensure!(
                matches!(dir_name, "" | ".")
                    || (web && (dir_name == "site" || site_path(dir_name))),
                "invalid archive directory"
            );
            continue;
        }
        let size = entry.size();
        remaining = remaining
            .checked_sub(size)
            .context("expanded artifact exceeds limit")?;
        let allowed = match name {
            "COMMIT" => (1..=1024).contains(&size),
            "SHA256SUMS" => (1..=2 << 20).contains(&size),
            "site/index.html" => web && size < 2 << 20,
            _ if web => site_path(name),
            _ => size > 0 && binary(name),
        };
        ensure!(
            kind.is_file() && allowed && pending.insert(name.to_owned()),
            "invalid or duplicate artifact entry"
        );
        let path = dir.join(name);
        let parent = path.parent().context("missing parent")?;
        fs::create_dir_all(parent)?;
        for p in parent.ancestors().take_while(|p| *p != dir) {
            mode(p, 0o755)?
        }
        let mut file = fs::File::create_new(&path)?;
        ensure!(
            io::copy(&mut entry, &mut file)? == size,
            "truncated archive entry"
        );
        mode(&path, if binary(name) { 0o755 } else { 0o644 })?;
    }
    ensure!(
        pending.remove("SHA256SUMS") && fs::read_to_string(dir.join("COMMIT"))?.trim() == revision,
        "incorrect deployment revision"
    );
    if web {
        for name in [
            "site/index.html",
            "site/api-docs/init.js",
            "site/api-docs/swagger-ui-bundle.js",
            "site/api-docs/swagger-ui.css",
        ] {
            ensure!(
                pending.contains(name) && dir.join(name).metadata()?.len() > 0,
                "missing {name}"
            );
        }
        let html = fs::read_to_string(dir.join("site/index.html"))?;
        let pattern = regex::Regex::new(r#"(?:src|href)="/(assets/[^"]+)""#)?;
        let mut js = false;
        for caps in pattern.captures_iter(&html) {
            ensure!(
                pending.contains(&format!("site/{}", &caps[1])),
                "missing Web asset"
            );
            js |= caps[1].ends_with(".js");
        }
        ensure!(js, "missing Web entry script");
    } else {
        ensure!(
            pending.contains("forged-agent") && BINARIES.iter().all(|name| pending.contains(*name)),
            "missing server binaries"
        );
    }
    for line in fs::read_to_string(dir.join("SHA256SUMS"))?.lines() {
        let (hash, name) = line.split_once("  ").context("invalid checksum line")?;
        ensure!(
            hash.len() == 64 && valid_hash(hash) && pending.remove(name),
            "invalid checksum manifest"
        );
        let mut digest = Sha256::new();
        io::copy(&mut fs::File::open(dir.join(name))?, &mut digest)?;
        ensure!(
            hex::encode(digest.finalize()) == hash,
            "checksum mismatch for {name}"
        );
    }
    ensure!(pending.is_empty(), "incomplete checksum manifest");
    Ok(())
}

pub fn retain_assets(current: &Path, site: &Path) -> Result<()> {
    let assets = site.join("assets");
    let mut names = vec![];
    for entry in fs::read_dir(&assets)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            names.push(entry.file_name().to_string_lossy().into_owned())
        }
    }
    names.sort_unstable();
    fs::write(site.join(".assets"), names.join("\n"))?;
    if !current.join("assets").is_dir() {
        return Ok(());
    }
    let manifest = match fs::read_to_string(current.join(".assets")) {
        Ok(s) => Some(s.lines().map(str::to_owned).collect::<HashSet<_>>()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    for entry in fs::read_dir(current.join("assets"))? {
        let entry = entry?;
        let name = entry.file_name();
        let dest = assets.join(&name);
        if !entry.file_type()?.is_file()
            || dest.try_exists()?
            || manifest
                .as_ref()
                .is_some_and(|m| !m.contains(name.to_string_lossy().as_ref()))
        {
            continue;
        }
        if let Err(e) = fs::hard_link(entry.path(), &dest) {
            if e.kind() != io::ErrorKind::PermissionDenied {
                return Err(e.into());
            }
            fs::copy(entry.path(), &dest)?;
            mode(&dest, 0o644)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_site_paths() {
        assert!(site_path("site/assets/_page-a.js"));
        for s in [
            "site/../key",
            "site/./foo",
            "site//foo",
            "site/a\\b",
            "site/.assets",
            "/site/x",
        ] {
            assert!(!site_path(s))
        }
    }
    #[test]
    fn lazy_chunks_survive_exactly_one_release() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut last = dir.path().join("none");
        for name in ["one", "two", "three"] {
            let next = dir.path().join(name);
            fs::create_dir_all(next.join("assets"))?;
            fs::write(next.join("assets").join(name), name)?;
            retain_assets(&last, &next)?;
            last = next;
        }
        assert!(!last.join("assets/one").exists());
        assert_eq!(fs::read_to_string(last.join("assets/two"))?, "two");
        Ok(())
    }
}

pub fn verify(dir: &Path, trusted: &Path, namespace: &str) -> Result<()> {
    let status = std::process::Command::new("/usr/bin/ssh-keygen")
        .args(["-Y", "verify", "-q", "-f"])
        .arg(trusted)
        .args(["-I", "forge-build", "-n", namespace, "-s"])
        .arg(dir.join("manifest.sig"))
        .stdin(fs::File::open(dir.join("SHA256SUMS"))?)
        .status()?;
    ensure!(status.success(), "untrusted release signature");
    Ok(())
}

#[test]
fn signed_manifest_binds_job_revision_and_contents() -> Result<()> {
    use std::process::Command;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let key = root.join("key");
    ensure!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()?
            .success()
    );
    let trust = root.join("signers");
    fs::write(
        &trust,
        format!("forge-build {}", fs::read_to_string(root.join("key.pub"))?),
    )?;
    let manifest = root.join("SHA256SUMS");
    fs::write(&manifest, "release")?;
    ensure!(
        Command::new("ssh-keygen")
            .args(["-Y", "sign", "-q", "-n", "forge-web-1-revision", "-f"])
            .arg(&key)
            .arg(&manifest)
            .status()?
            .success()
    );
    fs::rename(root.join("SHA256SUMS.sig"), root.join("manifest.sig"))?;
    verify(root, &trust, "forge-web-1-revision")?;
    assert!(verify(root, &trust, "forge-web-2-revision").is_err());
    fs::write(&manifest, "changed")?;
    assert!(verify(root, &trust, "forge-web-1-revision").is_err());
    Ok(())
}
