use crate::{
    Config,
    infrastructure::shutdown,
    object_storage::{configured_s3, lfs_local_root, open_local, publish_local},
    open_store,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use forged_objectstore::S3;
use forged_store::{Access, ObjectCollection, Store, StoredObject};
use sha2::{Digest, Sha256};
use std::path::Path;
use tempfile::NamedTempFile;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const S3_PREFIX: &str = "s3:";
type Sha256Digest = [u8; 32];

#[derive(Args)]
pub(crate) struct Options {
    /// Destination backend.
    #[arg(long, value_enum, default_value = "s3")]
    to: Destination,
}

#[derive(Clone, Copy, ValueEnum)]
enum Destination {
    S3,
    Local,
}

impl Destination {
    fn name(self) -> &'static str {
        match self {
            Self::S3 => "s3",
            Self::Local => "local",
        }
    }
}

pub(crate) async fn run(config: &Config, options: Options) -> Result<()> {
    let signal = shutdown();
    tokio::pin!(signal);
    let remote = tokio::select! {
        biased;
        _ = &mut signal => bail!("object migration interrupted"),
        configured = configured_s3(config) => {
            configured?.context("shared object storage is not configured")?
        }
    };
    {
        let migration = migrate(config, &remote, options.to);
        tokio::pin!(migration);
        tokio::select! {
            biased;
            _ = &mut signal => {},
            result = &mut migration => return result,
        }
    }
    remote.drain_upload_aborts().await;
    bail!("object migration interrupted")
}

async fn migrate(config: &Config, remote: &S3, destination: Destination) -> Result<()> {
    let store = open_store(config, Access::ReadWrite).await?;
    store.migrate().await?;

    let collections = [
        (ObjectCollection::Lfs, lfs_local_root(&config.data_dir)),
        (ObjectCollection::CiArtifacts, config.artifacts_dir()),
        (ObjectCollection::ReleaseAssets, config.release_assets_dir()),
    ];
    let mut counts = [0; 3];
    let mut errors = Vec::new();
    for ((collection, root), moved) in collections.into_iter().zip(&mut counts) {
        if let Err(error) =
            migrate_rows(&store, remote, &root, collection, destination, moved).await
        {
            errors.push(format!("{error:#}"));
        }
    }

    let [lfs, artifacts, assets] = counts;
    let to = destination.name();
    println!(
        "Moved {lfs} LFS objects and {artifacts} CI artifacts and {assets} release assets to {to}. Source copies were retained."
    );
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    Ok(())
}

async fn migrate_rows(
    store: &Store,
    remote: &S3,
    root: &Path,
    collection: ObjectCollection,
    destination: Destination,
    moved: &mut u64,
) -> Result<()> {
    let mut after = 0;
    let mut failed = 0;
    let mut first_error = None;
    loop {
        let page = store.objects_to_migrate(collection, after).await?;
        if page.is_empty() {
            break;
        }
        for object in page {
            after = object.id;
            match migrate_one(store, remote, root, collection, destination, &object).await {
                Ok(true) => *moved += 1,
                Ok(false) => {}
                Err(error) => {
                    failed += 1;
                    first_error.get_or_insert_with(|| error.context(format!("record {after}")));
                }
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error.context(format!("{failed} {collection} could not be migrated")));
    }
    Ok(())
}

async fn migrate_one(
    store: &Store,
    remote: &S3,
    root: &Path,
    collection: ObjectCollection,
    destination: Destination,
    object: &StoredObject,
) -> Result<bool> {
    let old_remote_key = object.location.strip_prefix(S3_PREFIX);
    if matches!(destination, Destination::Local) && old_remote_key.is_none() {
        return Ok(false);
    }
    let (local_location, remote_key) = object.keys().context("invalid object identity")?;
    if let Some(old_key) = old_remote_key {
        ensure!(
            old_key == remote_key.as_str(),
            "invalid shared object location"
        );
        if matches!(destination, Destination::S3) {
            return Ok(false);
        }
    }
    let file_key = match collection {
        ObjectCollection::Lfs => local_location
            .strip_prefix("lfs/")
            .context("invalid local LFS key")?,
        _ => local_location.as_str(),
    };
    let size = u64::try_from(object.size).context("invalid recorded size")?;

    let (staged, digest) = match destination {
        Destination::S3 => {
            let (reader, len) = open_local(root, file_key)
                .await
                .context("open local source")?
                .context("local source is missing")?;
            ensure!(len == size, "local source size differs from metadata");
            stage_payload(reader, size).await
        }
        Destination::Local => {
            let source = remote
                .open(&remote_key)
                .await
                .context("open S3 source")?
                .context("S3 source is missing")?;
            ensure!(source.len == size, "S3 source size differs from metadata");
            stage_payload(source.reader, size).await
        }
    }
    .context("stage source payload")?;
    if let Some(expected) = &object.sha256 {
        ensure!(
            hex::encode(digest).eq_ignore_ascii_case(expected),
            "LFS source differs from its recorded SHA-256"
        );
    }

    let (new_location, destination_digest) = match destination {
        Destination::S3 => {
            remote
                .put_if_absent(&remote_key, staged.path(), size)
                .await
                .context("publish S3 destination")?;
            let existing = remote
                .open(&remote_key)
                .await
                .context("open S3 destination for verification")?
                .context("S3 destination is missing after publication")?;
            ensure!(
                existing.len == size,
                "S3 destination size differs from source"
            );
            (
                format!("{S3_PREFIX}{remote_key}"),
                copy_payload(existing.reader, io::sink(), size).await,
            )
        }
        Destination::Local => {
            publish_local(root, file_key, staged.path(), false)
                .await
                .context("publish local destination")?;
            let (reader, len) = open_local(root, file_key)
                .await
                .context("open local destination for verification")?
                .context("local destination is missing after publication")?;
            ensure!(len == size, "local destination size differs from source");
            let hash = copy_payload(reader, io::sink(), size).await;
            (local_location, hash)
        }
    };
    ensure!(
        destination_digest.context("verify destination payload")? == digest,
        "destination SHA-256 differs from source"
    );
    ensure!(
        store
            .set_migrated_object_location(object, &new_location)
            .await?,
        "source metadata changed during the copy"
    );
    Ok(true)
}

async fn stage_payload(
    source: impl AsyncRead + Unpin,
    size: u64,
) -> Result<(NamedTempFile, Sha256Digest)> {
    let staged = tempfile::Builder::new()
        .prefix(".forged-object-")
        .tempfile()?;
    let output = tokio::fs::File::from_std(staged.reopen()?);
    let digest = copy_payload(source, output, size).await?;
    Ok((staged, digest))
}

async fn copy_payload(
    mut source: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    size: u64,
) -> Result<Sha256Digest> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut remaining = size;
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let read = source.read(&mut buffer[..limit]).await?;
        ensure!(read > 0, "object ended before its recorded size");
        hash.update(&buffer[..read]);
        output.write_all(&buffer[..read]).await?;
        remaining -= read as u64;
    }
    ensure!(
        source.read(&mut buffer[..1]).await? == 0,
        "object exceeded its recorded size"
    );
    output.flush().await?;
    Ok(hash.finalize().into())
}
