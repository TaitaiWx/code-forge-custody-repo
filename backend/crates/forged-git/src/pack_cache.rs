use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};
use tempfile::TempDir;

static CACHE: OnceLock<(PathBuf, PathBuf, u64)> = OnceLock::new();
const MIB: u64 = 1 << 20;
const INPUT_LIMIT: u64 = 256 << 10;

pub fn initialize() -> Result<Option<TempDir>> {
    let mib = crate::limits::read_limit("PACK_CACHE_MIB", 256, 0, 65536)?;
    if mib == 0 {
        return Ok(None);
    }
    let directory = tempfile::Builder::new().prefix("forged-pack-").tempdir()?;
    let _ = CACHE.set((directory.path().canonicalize()?, env::current_exe()?, mib));
    Ok(Some(directory))
}

pub(crate) fn configure(cmd: &mut tokio::process::Command, repo: i64, checkout: bool) {
    if let Some((root, program, mib)) = CACHE.get() {
        let setting = if checkout {
            r#"alias.forged-source-pack=!"$FORGED_PACK_PROGRAM" git-pack-cache git pack-objects"#
        } else {
            r#"uploadpack.packObjectsHook="$FORGED_PACK_PROGRAM" git-pack-cache"#
        };
        cmd.args(["-c", setting])
            .env("FORGED_PACK_PROGRAM", program)
            .env("FORGED_PACK_ROOT", root)
            .env("FORGED_PACK_REPO", repo.to_string())
            .env("FORGED_PACK_MIB", mib.to_string());
    }
    if checkout {
        cmd.arg(if CACHE.get().is_some() {
            "forged-source-pack"
        } else {
            "pack-objects"
        });
    }
}

fn key(args: &[OsString], input: &[u8]) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    for value in [
        env::var_os("FORGED_PACK_REPO").context("missing repository")?,
        env::current_dir()?.into_os_string(),
    ]
    .iter()
    .chain(args)
    {
        hash.update(value.as_encoded_bytes());
        hash.update([0]);
    }
    hash.update((input.len() as u64).to_be_bytes());
    hash.update(input);
    if args.iter().any(|v| v == "--include-tag") {
        let mut tags = Command::new(crate::git_executable())
            .args(["for-each-ref", "--format=%(objectname)", "refs/tags"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let result = io::copy(&mut tags.stdout.take().context("missing tags")?, &mut hash);
        ensure!(tags.wait()?.success(), "cannot enumerate tags");
        result?;
    }
    Ok(hash.finalize().into())
}

enum Entry {
    Hit(File),
    Fill(File, u64),
}
fn lookup(key: &[u8; 32]) -> Option<Entry> {
    let budget = env::var("FORGED_PACK_MIB")
        .ok()?
        .parse::<u64>()
        .ok()?
        .checked_mul(MIB)?;
    let slots = (budget / (16 * MIB)).clamp(1, 256);
    let index = u32::from_le_bytes(key[..4].try_into().ok()?) as u64 % slots;
    let path = PathBuf::from(env::var_os("FORGED_PACK_ROOT")?).join(index.to_string());
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()?;
    let start = Instant::now();
    let mut delay = Duration::from_millis(2);
    loop {
        if file.try_lock_shared().is_ok() {
            let meta = file.metadata().ok()?;
            let mut saved = [0; 32];
            if meta.len() > 32
                && meta.modified().ok()?.elapsed().ok()? < Duration::from_secs(60)
                && file.read_exact(&mut saved).is_ok()
                && &saved == key
            {
                return Some(Entry::Hit(file));
            }
            file.unlock().ok()?;
            file.rewind().ok()?;
            if file.try_lock().is_ok() {
                file.set_len(0).ok()?;
                file.write_all(&[0; 32]).ok()?;
                return Some(Entry::Fill(file, budget / slots - 32));
            }
        }
        if start.elapsed() >= Duration::from_millis(500) {
            return None;
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(32));
    }
}

pub fn run() -> Result<()> {
    let mut args = env::args_os().skip(2);
    ensure!(
        args.next().is_some_and(|v| v == "git"),
        "invalid pack command"
    );
    let args: Vec<_> = args.collect();
    let shallow = args.first().is_some_and(|v| v == "--shallow-file");
    ensure!(
        args.get(if shallow { 2 } else { 0 })
            .is_some_and(|v| v == "pack-objects")
            && args.iter().any(|v| v == "--stdout"),
        "unexpected pack command"
    );
    let mut git = Command::new(crate::git_executable());
    git.args(&args);
    if shallow
        || args
            .iter()
            .any(|v| v == "--shallow" || v.as_encoded_bytes().starts_with(b"--uri-protocol="))
    {
        ensure!(git.status()?.success(), "Git pack generation failed");
        return Ok(());
    }
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(INPUT_LIMIT + 1)
        .read_to_end(&mut input)?;
    let large = input.len() as u64 > INPUT_LIMIT;
    let digest = (!large).then(|| key(&args, &input).ok()).flatten();
    let mut output = io::stdout().lock();
    let mut cache = match digest.as_ref().and_then(lookup) {
        Some(Entry::Hit(mut file)) => {
            io::copy(&mut file, &mut output)?;
            return Ok(());
        }
        Some(Entry::Fill(file, limit)) => Some((file, limit)),
        None => None,
    };
    let mut child = git.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut writer = child.stdin.take().context("pack stdin")?;
    let mut reader = child.stdout.take().context("pack stdout")?;
    let feed = std::thread::spawn(move || -> io::Result<()> {
        writer.write_all(&input)?;
        if large {
            io::copy(&mut io::stdin().lock(), &mut writer)?;
        }
        Ok(())
    });
    let transfer = (|| -> io::Result<()> {
        let mut buffer = vec![0; 128 << 10];
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            output.write_all(&buffer[..n])?;
            if let Some((file, remaining)) = &mut cache {
                if n as u64 > *remaining || file.write_all(&buffer[..n]).is_err() {
                    let _ = file.set_len(0);
                    cache = None;
                } else {
                    *remaining -= n as u64;
                }
            }
        }
    })();
    drop(reader);
    if transfer.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    transfer?;
    feed.join()
        .map_err(|_| anyhow::anyhow!("pack input failed"))??;
    ensure!(status.success(), "Git pack generation failed");
    if let (Some((mut file, _)), Some(hash)) = (cache, digest) {
        let _ = file.rewind().and_then(|_| file.write_all(&hash));
    }
    Ok(())
}
