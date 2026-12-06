use std::{
    ffi::OsString,
    fs::File,
    io::{self, Cursor, Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
};

use crate::{
    archive_reader,
    data::{publish_file, stage_file},
    encrypt_stream,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use flate2::read::MultiGzDecoder;
use percent_encoding::percent_decode_str;
use tar::Archive;

pub const POSTGRES_DUMP_ENTRY: &str = ".forged-backup-postgres.pgdump";
const POSTGRES_MAGIC: [u8; 5] = *b"PGDMP";
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// Write a Go-compatible custom-format PostgreSQL dump. An empty passphrase
/// yields a plain dump. The caller must publish the output only on success.
pub fn write_postgres_dump(dsn: &str, mut output: impl Write, passphrase: &[u8]) -> Result<()> {
    write_postgres_dump_measured(dsn, &mut output, passphrase)?;
    Ok(())
}

pub(crate) fn write_postgres_dump_measured(
    dsn: &str,
    mut output: impl Write,
    passphrase: &[u8],
) -> Result<u64> {
    let mut child = postgres_command("pg_dump", dsn)?
        .args([
            "--format=custom",
            "--no-owner",
            "--exclude-table-data=ci_cache",
            "--exclude-table-data=ci_cache_blob_deletions",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| client_error("pg_dump", error))?;
    let mut stdout = CountedDump {
        reader: child.stdout.take().expect("pg_dump stdout is piped"),
        bytes: 0,
    };
    let result = if passphrase.is_empty() {
        io::copy(&mut stdout, &mut output)
            .map(|_| ())
            .map_err(Into::into)
    } else {
        encrypt_stream(&mut output, &mut stdout, passphrase)
    };
    if result.is_err() {
        let _ = child.kill();
    }
    let bytes = stdout.bytes;
    drop(stdout);
    let status = child.wait().context("wait for pg_dump");
    result.context("write PostgreSQL dump")?;
    let status = status?;
    ensure!(status.success(), "pg_dump failed: {status}");
    Ok(bytes)
}

struct CountedDump<R> {
    reader: R,
    bytes: u64,
}

impl<R: Read> Read for CountedDump<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.reader.read(buffer)?;
        self.bytes += read as u64;
        Ok(read)
    }
}

/// Atomically publish a standalone dump after PostgreSQL and the output
/// stream have both completed successfully.
pub fn backup_postgres_dump(dsn: &str, output: &Path, passphrase: &[u8]) -> Result<()> {
    let mut pending = stage_file(output, ".forged-pgdump-")?;
    write_postgres_dump(dsn, &mut pending, passphrase)?;
    pending
        .as_file()
        .sync_all()
        .context("sync PostgreSQL dump")?;
    publish_file(pending, output)
}

/// Read a standalone PostgreSQL custom-format dump or the embedded dump in a
/// Forge snapshot. Validate the entire encrypted payload and compressed
/// archive before returning a stream from the same file.
pub fn open_postgres_dump(path: &Path, passphrase: &[u8]) -> Result<Box<dyn Read>> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let location = {
        let (mut payload, encrypted) = archive_reader(&mut file, passphrase)?;
        let mut header = [0u8; POSTGRES_MAGIC.len()];
        payload
            .read_exact(&mut header)
            .context("read backup header")?;
        if header.starts_with(&GZIP_MAGIC) {
            let snapshot = Cursor::new(header).chain(payload);
            Some(
                verify_snapshot(snapshot)
                    .context("verify snapshot")?
                    .postgres
                    .context("snapshot does not contain a PostgreSQL dump")?,
            )
        } else {
            ensure!(
                header == POSTGRES_MAGIC,
                "input is not a PostgreSQL custom-format dump"
            );
            if encrypted {
                io::copy(&mut payload, &mut io::sink()).context("verify PostgreSQL dump")?;
            }
            None
        }
    };
    file.rewind()?;
    let (payload, _) = archive_reader(file, passphrase)?;
    if let Some((offset, size)) = location {
        let mut snapshot = MultiGzDecoder::new(payload);
        let skipped = io::copy(&mut snapshot.by_ref().take(offset), &mut io::sink())?;
        ensure!(
            skipped == offset,
            "PostgreSQL dump entry moved or was truncated"
        );
        Ok(Box::new(snapshot.take(size)))
    } else {
        Ok(Box::new(payload))
    }
}

pub fn verify_backup(reader: impl Read, passphrase: &[u8]) -> Result<usize> {
    let (payload, _) = archive_reader(reader, passphrase)?;
    Ok(verify_snapshot(payload)?.entries)
}

pub(crate) struct SnapshotInspection {
    entries: usize,
    postgres: Option<(u64, u64)>,
}

pub(crate) fn verify_snapshot(payload: impl Read) -> Result<SnapshotInspection> {
    let mut archive = Archive::new(MultiGzDecoder::new(payload));
    let mut dump = None;
    let mut entries = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind.is_file() || kind.is_dir() {
            entry.header().mode()?;
            entry.path()?;
        }
        if entry.path_bytes().as_ref() == POSTGRES_DUMP_ENTRY.as_bytes() {
            ensure!(
                dump.is_none() && kind.is_file(),
                "invalid PostgreSQL backup entry"
            );
            let mut header = [0u8; POSTGRES_MAGIC.len()];
            entry.read_exact(&mut header)?;
            ensure!(
                header == POSTGRES_MAGIC,
                "input is not a PostgreSQL custom-format dump"
            );
            dump = Some((entry.raw_file_position(), entry.size()));
        }
        io::copy(&mut entry, &mut io::sink())?;
        entries += 1;
    }
    let mut gzip = archive.into_inner();
    io::copy(&mut gzip, &mut io::sink())?;
    io::copy(&mut gzip.into_inner(), &mut io::sink())?;
    Ok(SnapshotInspection {
        entries,
        postgres: dump,
    })
}

/// Restore a verified dump into a fresh PostgreSQL database. Both the catalog
/// check and the restore use libpq with the same credential-free DSN and
/// are resolved through the standard PostgreSQL client tools.
pub fn restore_postgres_dump(dsn: &str, path: &Path, passphrase: &[u8]) -> Result<()> {
    let mut input = open_postgres_dump(path, passphrase)?;
    require_empty_database(dsn)?;
    let mut child = postgres_command("pg_restore", dsn)?
        .args([
            "--format=custom",
            "--single-transaction",
            "--exit-on-error",
            "--no-owner",
            "--no-privileges",
            "--no-comments",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| client_error("pg_restore", error))?;

    let mut stdin = child.stdin.take().expect("pg_restore stdin is piped");
    let result = io::copy(&mut input, &mut stdin);
    if result.is_err() {
        // A reader failure must not turn into ordinary EOF for the restore.
        let _ = child.kill();
    }
    drop(stdin);
    let status = child.wait().context("wait for pg_restore");
    result.context("send PostgreSQL dump to pg_restore")?;
    let status = status?;
    ensure!(status.success(), "pg_restore failed: {status}");
    Ok(())
}

fn require_empty_database(dsn: &str) -> Result<()> {
    // A managed provider may already have installed extensions. Their
    // objects are allowed, consistent with the Go restore preflight.
    let inspection = r#"
        SELECT CASE
            WHEN pg_catalog.current_setting('transaction_read_only') = 'on' THEN 'read-only'
            WHEN EXISTS (
                SELECT 1
                FROM pg_catalog.pg_class c
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname NOT IN ('pg_catalog', 'information_schema')
                  AND pg_catalog.left(n.nspname, 3) <> 'pg_'
                  AND NOT EXISTS (
                      SELECT 1 FROM pg_catalog.pg_depend d
                      WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass
                        AND d.objid = c.oid AND d.deptype = 'e'
                  )
            ) THEN 'populated'
            ELSE 'empty'
        END
    "#;
    let output = postgres_command("psql", dsn)?
        .args([
            "--no-psqlrc",
            "--quiet",
            "--no-align",
            "--tuples-only",
            "--set=ON_ERROR_STOP=1",
            "--command",
            inspection,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| client_error("psql", error))?;
    ensure!(
        output.status.success(),
        "inspect PostgreSQL restore target: psql failed: {}",
        output.status
    );
    match output.stdout.trim_ascii() {
        b"empty" => Ok(()),
        b"read-only" => bail!("PostgreSQL restore target is read-only"),
        b"populated" => bail!("PostgreSQL restore target must be a fresh, empty database"),
        _ => bail!("could not verify that the PostgreSQL restore target is empty"),
    }
}

fn postgres_command(name: &str, dsn: &str) -> Result<Command> {
    let (dsn, password) = split_password(dsn)?;
    let mut command = Command::new(name);
    command
        .arg("--no-password")
        .arg(format!("--dbname={dsn}"))
        .stderr(Stdio::inherit());
    if !password.is_empty() {
        command.env("PGPASSWORD", password);
    }
    Ok(command)
}

fn client_error(name: &str, error: io::Error) -> anyhow::Error {
    if error.kind() == io::ErrorKind::NotFound {
        anyhow!("--pg-dump: {name} not found on PATH (install the PostgreSQL client tools)")
    } else {
        anyhow!(error).context(format!("launch {name}"))
    }
}

fn split_password(dsn: &str) -> Result<(String, OsString)> {
    let (scheme, rest) = dsn.split_once("://").context("invalid PostgreSQL URL")?;
    let scheme = if scheme.eq_ignore_ascii_case("postgresql") {
        "postgresql"
    } else if scheme.eq_ignore_ascii_case("postgres") {
        "postgres"
    } else {
        bail!("--pg-dump requires a PostgreSQL FORGED_DATABASE_URL");
    };
    ensure!(
        !rest.bytes().any(|byte| byte.is_ascii_control()),
        "invalid PostgreSQL URL"
    );
    let (rest, fragment) = rest
        .split_once('#')
        .map_or((rest, None), |(rest, frag)| (rest, Some(frag)));
    let (location, query) = rest.split_once('?').unwrap_or((rest, ""));
    let authority_end = location.find('/').unwrap_or(location.len());
    let (authority, database) = location.split_at(authority_end);
    let mut dsn = format!("{scheme}://");
    let mut password = Vec::new();
    if let Some((credentials, hosts)) = authority.rsplit_once('@') {
        let (user, secret) = credentials.split_once(':').unwrap_or((credentials, ""));
        password = decode(secret, false)?;
        dsn.push_str(user);
        dsn.push('@');
        dsn.push_str(hosts);
    } else {
        dsn.push_str(authority);
    }
    dsn.push_str(database);
    let mut query_password = None;
    let mut separator = '?';
    ensure!(!query.contains(';'), "invalid PostgreSQL URL parameters");
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode(name, true)? == b"password" {
            if query_password.is_none() {
                query_password = Some(decode(value, true)?);
            }
        } else {
            dsn.push(separator);
            dsn.push_str(pair);
            separator = '&';
        }
    }
    if let Some(fragment) = fragment {
        dsn.push('#');
        dsn.push_str(fragment);
    }
    let password = password_os_string(query_password.unwrap_or(password))?;
    Ok((dsn, password))
}

fn decode(value: &str, form_encoded: bool) -> Result<Vec<u8>> {
    let bytes = value.as_bytes();
    for (index, _) in value.match_indices('%') {
        ensure!(
            bytes
                .get(index + 1..index + 3)
                .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit)),
            "invalid PostgreSQL URL encoding"
        );
    }
    if form_encoded && value.contains('+') {
        Ok(percent_decode_str(&value.replace('+', " ")).collect())
    } else {
        Ok(percent_decode_str(value).collect())
    }
}

#[cfg(unix)]
fn password_os_string(password: Vec<u8>) -> Result<OsString> {
    use std::os::unix::ffi::OsStringExt;
    ensure!(
        !password.contains(&0),
        "invalid PostgreSQL password encoding"
    );
    Ok(OsString::from_vec(password))
}

#[cfg(not(unix))]
fn password_os_string(password: Vec<u8>) -> Result<OsString> {
    ensure!(
        !password.contains(&0),
        "invalid PostgreSQL password encoding"
    );
    String::from_utf8(password)
        .map(OsString::from)
        .map_err(|_| anyhow!("invalid PostgreSQL password encoding"))
}
