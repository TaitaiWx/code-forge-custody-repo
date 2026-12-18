use std::{
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use forged_objectstore::{ObjectRange, OpenedObject, S3, S3Config};
use tokio::io::AsyncSeekExt;

use crate::Config;

pub(crate) async fn configured_s3(config: &Config) -> Result<Option<S3>> {
    if config.s3_bucket.is_empty() {
        ensure!(
            config.s3_prefix.is_empty() && config.s3_endpoint.is_empty(),
            "FORGED_S3_BUCKET is required when configuring shared storage"
        );
        return Ok(None);
    }
    S3::connect(S3Config {
        bucket: config.s3_bucket.clone(),
        prefix: config.s3_prefix.clone(),
        endpoint: config.s3_endpoint.clone(),
        region: String::new(),
    })
    .await
    .map(Some)
    .context("configure shared S3 storage")
}

pub(crate) async fn open_local(
    root: &Path,
    key: &str,
) -> io::Result<Option<(tokio::fs::File, u64)>> {
    let root = root.to_path_buf();
    let key = key.to_owned();
    match tokio::task::spawn_blocking(move || local::open(&root, &key))
        .await
        .map_err(io::Error::other)?
    {
        Ok((file, len)) => Ok(Some((tokio::fs::File::from_std(file), len))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A stored location selects the backend. Repository and object metadata
/// supply canonical keys, so a stored path cannot redirect an authorized read.
pub(crate) async fn open_recorded(
    s3: Option<&S3>,
    location: &str,
    shared_key: &str,
    root: &Path,
    local_key: &str,
) -> Result<Option<OpenedObject>> {
    open_recorded_range(s3, location, shared_key, root, local_key, None).await
}

pub(crate) async fn open_recorded_range(
    s3: Option<&S3>,
    location: &str,
    shared_key: &str,
    root: &Path,
    local_key: &str,
    range: Option<ObjectRange>,
) -> Result<Option<OpenedObject>> {
    if let Some(key) = location.strip_prefix("s3:") {
        ensure!(key == shared_key, "invalid shared object location");
        return s3
            .context("S3 is not configured")?
            .open_range(key, range)
            .await;
    }
    let Some((mut file, len)) = open_local(root, local_key).await? else {
        return Ok(None);
    };
    if let Some(range) = range {
        ensure!(len == range.total(), "local object size mismatch");
        file.seek(io::SeekFrom::Start(range.start())).await?;
    }
    Ok(Some(OpenedObject {
        reader: Box::pin(file),
        len: range.map_or(len, ObjectRange::content_length),
    }))
}

/// Copy a verified staging file to a temporary sibling before publishing. The
/// local volume can be on a different filesystem from the staging directory.
pub(crate) async fn publish_local(
    root: &Path,
    key: &str,
    staged: &Path,
    replace: bool,
) -> io::Result<bool> {
    let root = root.to_path_buf();
    let key = key.to_owned();
    let staged = staged.to_owned();
    tokio::task::spawn_blocking(move || local::publish(&root, &key, &staged, replace))
        .await
        .map_err(io::Error::other)?
}

pub(crate) async fn remove_local(root: &Path, key: &str) -> io::Result<()> {
    let root = root.to_path_buf();
    let key = key.to_owned();
    match tokio::task::spawn_blocking(move || local::remove(&root, &key))
        .await
        .map_err(io::Error::other)?
    {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(crate) async fn publish_pending_local(
    root: &Path,
    key: &str,
    staged: &Path,
    expires_at: i64,
) -> io::Result<bool> {
    let (root, key, staged) = (root.to_path_buf(), key.to_owned(), staged.to_path_buf());
    tokio::task::spawn_blocking(move || local::publish_pending(&root, &key, &staged, expires_at))
        .await
        .map_err(io::Error::other)?
}

pub(crate) struct PendingLocalUpload {
    pub(crate) file: tokio::fs::File,
    directory: tokio::fs::File,
    _lock: std::fs::File,
}

impl PendingLocalUpload {
    pub(crate) async fn sync(&self) -> io::Result<()> {
        self.file.sync_all().await?;
        self.directory.sync_all().await
    }
}

pub(crate) async fn create_pending_local(
    root: &Path,
    key: &str,
    expires_at: i64,
) -> io::Result<PendingLocalUpload> {
    let (root, key) = (root.to_path_buf(), key.to_owned());
    let (file, directory, lock) =
        tokio::task::spawn_blocking(move || local::create_pending(&root, &key, expires_at))
            .await
            .map_err(io::Error::other)??
            .ok_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists))?;
    Ok(PendingLocalUpload {
        file: tokio::fs::File::from_std(file),
        directory: tokio::fs::File::from_std(directory),
        _lock: lock,
    })
}

pub(crate) async fn remove_pending_local(root: &Path, key: &str) -> io::Result<()> {
    let (root, key) = (root.to_path_buf(), key.to_owned());
    tokio::task::spawn_blocking(move || local::remove_pending(&root, &key))
        .await
        .map_err(io::Error::other)?
}

pub(crate) struct LocalStage(local::Stage);

pub(crate) async fn stage_local(
    root: &Path,
    key: &str,
) -> io::Result<(LocalStage, tokio::fs::File)> {
    let root = root.to_path_buf();
    let key = key.to_owned();
    let (stage, file) = tokio::task::spawn_blocking(move || local::Stage::create(&root, &key))
        .await
        .map_err(io::Error::other)??;
    Ok((LocalStage(stage), tokio::fs::File::from_std(file)))
}

impl LocalStage {
    pub(crate) async fn publish(self) -> io::Result<()> {
        tokio::task::spawn_blocking(move || self.0.publish(true))
            .await
            .map_err(io::Error::other)??;
        Ok(())
    }
}

pub(crate) fn lfs_local_root(data_dir: &Path) -> PathBuf {
    data_dir.join("lfs")
}

#[cfg(unix)]
mod local {
    use std::{
        ffi::{CStr, CString},
        fs::{self, File},
        io,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::OpenOptionsExt,
        },
        path::Path,
    };

    pub(super) fn open(root: &Path, key: &str) -> io::Result<(File, u64)> {
        let (directory, name) = parent(root, key, false)?;
        // Opening a FIFO must not block the object-serving worker.
        let file = open_at(&directory, &name, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
        let info = file.metadata()?;
        if !info.is_file() {
            return Err(io::Error::other("local object must be a regular file"));
        }
        Ok((file, info.len()))
    }

    pub(super) fn remove(root: &Path, key: &str) -> io::Result<()> {
        let (directory, name) = parent(root, key, false)?;
        // SAFETY: the retained directory and validated name live across unlinkat.
        if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        directory.sync_all()
    }

    pub(super) fn publish(
        root: &Path,
        key: &str,
        staged: &Path,
        replace: bool,
    ) -> io::Result<bool> {
        let mut source = File::open(staged)?;
        let info = source.metadata()?;
        if !info.is_file() {
            return Err(io::Error::other("staged object must be a regular file"));
        }
        let (stage, mut destination) = Stage::create(root, key)?;
        if io::copy(&mut source, &mut destination)? != info.len() {
            return Err(io::Error::other("staged object changed while publishing"));
        }
        destination.sync_all()?;
        stage.publish(replace)
    }

    pub(super) fn publish_pending(
        root: &Path,
        key: &str,
        staged: &Path,
        expires_at: i64,
    ) -> io::Result<bool> {
        let mut source = File::open(staged)?;
        let info = source.metadata()?;
        if !info.is_file() {
            return Err(io::Error::other("staged object must be a regular file"));
        }
        let Some((mut destination, directory, _lock)) = create_pending(root, key, expires_at)?
        else {
            return Ok(false);
        };
        if io::copy(&mut source, &mut destination)? != info.len() {
            return Err(io::Error::other("staged object changed while publishing"));
        }
        destination.sync_all()?;
        directory.sync_all()?;
        Ok(true)
    }

    pub(super) fn create_pending(
        root: &Path,
        key: &str,
        expires_at: i64,
    ) -> io::Result<Option<(File, File, File)>> {
        let lock = pending_lock(root, key, libc::LOCK_SH)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid reserved object key")
        })?;
        if jiff::Timestamp::now().as_millisecond() >= expires_at {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "object reservation expired",
            ));
        }
        let (directory, name) = parent(root, key, true)?;
        // Readers resolve committed metadata. The durable pending row owns
        // this generated key until all bytes are synced and metadata commits.
        match open_at(
            &directory,
            &name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        ) {
            Ok(file) => Ok(Some((file, directory, lock))),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn remove_pending(root: &Path, key: &str) -> io::Result<()> {
        let _lock = match pending_lock(root, key, libc::LOCK_EX) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        match remove(root, key) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn pending_lock(root: &Path, key: &str, mode: libc::c_int) -> io::Result<Option<File>> {
        let name = key.rsplit('/').next().unwrap_or_default();
        let (id, expected_len, locks) = if let Some(id) = name.strip_prefix("artifact-") {
            (id, 32, ".forged-artifact-locks")
        } else if let Some(id) = name.strip_prefix("asset-") {
            (id, 32, ".forged-release-asset-locks")
        } else if let Some(id) = name
            .strip_prefix("cache-")
            .and_then(|name| name.strip_suffix(".blob"))
        {
            (id, 64, ".forged-ci-cache-locks")
        } else {
            return Ok(None);
        };
        if id.len() != expected_len || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let shard = &id[..2];
        // Shared publication and exclusive collection use the same files on
        // the object volume. Stable shards bound the number of lock files.
        let (directory, name) = parent(root, &format!("{locks}/{shard}"), true)?;
        let lock = open_at(
            &directory,
            &name,
            libc::O_RDWR | libc::O_CREAT | libc::O_NONBLOCK,
            0o600,
        )?;
        if !lock.metadata()?.is_file() {
            return Err(io::Error::other("invalid object lock file"));
        }
        // SAFETY: the descriptor is valid and the File keeps it open until
        // publication or deletion has finished.
        if unsafe { libc::flock(lock.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
            Ok(Some(lock))
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) struct Stage {
        directory: File,
        temporary: CString,
        name: CString,
        removed: bool,
    }

    impl Stage {
        pub(super) fn create(root: &Path, key: &str) -> io::Result<(Self, File)> {
            let (directory, name) = parent(root, key, true)?;
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(|error| {
                io::Error::other(format!("make temporary object name: {error}"))
            })?;
            let temporary = CString::new(format!(".forged-object-{}", hex::encode(random)))
                .map_err(io::Error::other)?;
            let file = open_at(
                &directory,
                &temporary,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?;
            Ok((
                Self {
                    directory,
                    temporary,
                    name,
                    removed: false,
                },
                file,
            ))
        }

        pub(super) fn publish(mut self, replace: bool) -> io::Result<bool> {
            let directory = self.directory.as_raw_fd();
            // SAFETY: both paths are single validated names and point into
            // the same retained directory descriptor.
            let result = unsafe {
                if replace {
                    libc::renameat(
                        directory,
                        self.temporary.as_ptr(),
                        directory,
                        self.name.as_ptr(),
                    )
                } else {
                    libc::linkat(
                        directory,
                        self.temporary.as_ptr(),
                        directory,
                        self.name.as_ptr(),
                        0,
                    )
                }
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                if !replace && error.kind() == io::ErrorKind::AlreadyExists {
                    self.unlink_temporary();
                    self.directory.sync_all()?;
                    return Ok(false);
                }
                return Err(error);
            }
            if replace {
                self.removed = true;
            } else {
                self.unlink_temporary();
            }
            self.directory.sync_all()?;
            Ok(true)
        }

        fn unlink_temporary(&mut self) {
            if !self.removed {
                // SAFETY: the name and directory live across unlinkat.
                unsafe { libc::unlinkat(self.directory.as_raw_fd(), self.temporary.as_ptr(), 0) };
                self.removed = true;
            }
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            self.unlink_temporary();
        }
    }

    fn parent(root: &Path, key: &str, create: bool) -> io::Result<(File, CString)> {
        if key.contains(['\\', '\0', '\r', '\n'])
            || key.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid local object key",
            ));
        }
        if create && !root.is_dir() {
            fs::create_dir_all(root)?;
            if let Some(parent) = root
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                File::open(parent)?.sync_all()?;
            }
        }
        // The operator can use a symlink for the managed volume itself.
        // Descendants are opened relative to this directory without links.
        let mut directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(root)?;
        let mut pieces = key.split('/').peekable();
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        while let Some(part) = pieces.next() {
            let name = CString::new(part).map_err(io::Error::other)?;
            if pieces.peek().is_none() {
                return Ok((directory, name));
            }
            directory = match open_at(&directory, &name, flags, 0) {
                Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                    // SAFETY: the name and directory live across mkdirat.
                    let result =
                        unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o755) };
                    if result < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::AlreadyExists {
                            return Err(error);
                        }
                    } else {
                        directory.sync_all()?;
                    }
                    open_at(&directory, &name, flags, 0)?
                }
                result => result?,
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty local object key",
        ))
    }

    fn open_at(
        parent: &File,
        name: &CStr,
        flags: libc::c_int,
        mode: libc::mode_t,
    ) -> io::Result<File> {
        // SAFETY: parent and name are valid, and a creation mode is supplied
        // even when flags do not request creation.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                mode as libc::c_int,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

#[cfg(not(unix))]
mod local {
    use std::{fs::File, io, path::Path};

    pub(super) fn open(_root: &Path, _key: &str) -> io::Result<(File, u64)> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) fn remove(_root: &Path, _key: &str) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) fn publish(
        _root: &Path,
        _key: &str,
        _staged: &Path,
        _replace: bool,
    ) -> io::Result<bool> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) fn publish_pending(
        _root: &Path,
        _key: &str,
        _staged: &Path,
        _expires_at: i64,
    ) -> io::Result<bool> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) fn create_pending(
        _root: &Path,
        _key: &str,
        _expires_at: i64,
    ) -> io::Result<Option<(File, File, File)>> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) fn remove_pending(_root: &Path, _key: &str) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) struct Stage;

    impl Stage {
        pub(super) fn create(_root: &Path, _key: &str) -> io::Result<(Stage, File)> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        pub(super) fn publish(self, _replace: bool) -> io::Result<bool> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

pub(crate) fn open_regular(path: &Path, create: bool) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("storage path must be a regular file"));
    }
    Ok(file)
}
