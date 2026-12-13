use std::io::{self, Cursor, Read, Write};

use anyhow::{Context, Result, anyhow, bail, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use zeroize::Zeroizing;

const MAGIC: [u8; 8] = *b"FORGEDB1";
const LEGACY_VERSION: u8 = 1;
const STREAM_VERSION: u8 = 2;
const SALT_SIZE: usize = 16;
const KEY_SIZE: usize = 32;
const NONCE_SIZE: usize = 12;
const TAG_SIZE: usize = 16;
const CHUNK_SIZE: usize = 1 << 20;

fn derive_key(passphrase: &[u8], salt: &[u8]) -> Result<LessSafeKey> {
    let params = Params::new(64 * 1024, 1, 4, Some(KEY_SIZE))
        .map_err(|error| anyhow!("configure backup key derivation: {error}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; KEY_SIZE]);
    argon2
        .hash_password_into(passphrase, salt, &mut *key)
        .map_err(|error| anyhow!("derive backup key: {error}"))?;
    let key = UnboundKey::new(&AES_256_GCM, &*key)
        .map_err(|_| anyhow!("initialize backup encryption key"))?;
    Ok(LessSafeKey::new(key))
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("backup random bytes: {error}"))?;
    Ok(bytes)
}

/// Write a Forge v2 encrypted backup stream using bounded memory.
/// The caller should publish the output only after this operation succeeds.
pub fn encrypt_stream(
    mut output: impl Write,
    mut input: impl Read,
    passphrase: &[u8],
) -> Result<()> {
    ensure!(!passphrase.is_empty(), "encrypt: empty passphrase");
    let salt = random_bytes::<SALT_SIZE>()?;
    let key = derive_key(passphrase, &salt)?;
    output.write_all(&MAGIC)?;
    output.write_all(&[STREAM_VERSION])?;
    output.write_all(&salt)?;

    let mut chunk = Vec::with_capacity(CHUNK_SIZE + TAG_SIZE);
    let mut index = 0u64;
    loop {
        chunk.resize(CHUNK_SIZE, 0);
        let length = fill(&mut input, &mut chunk)?;
        chunk.truncate(length);
        let nonce = random_bytes::<NONCE_SIZE>()?;
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(index.to_be_bytes()),
            &mut chunk,
        )
        .map_err(|_| anyhow!("encrypt backup chunk {index}"))?;
        output.write_all(&(chunk.len() as u32).to_be_bytes())?;
        output.write_all(&nonce)?;
        output.write_all(&chunk)?;

        if length == 0 {
            return Ok(());
        }
        index = index.checked_add(1).context("too many backup chunks")?;
    }
}

/// Detect encrypted Forge archives by their magic bytes. Drain the returned
/// reader through EOF to verify all chunks and the v2 terminator.
pub fn archive_reader<R: Read>(
    mut input: R,
    passphrase: &[u8],
) -> Result<(impl Read + use<R>, bool)> {
    let mut prefix = [0u8; MAGIC.len()];
    let prefix_size = fill(&mut input, &mut prefix)?;
    let encrypted = prefix_size == MAGIC.len() && prefix == MAGIC;
    let mut source = Cursor::new(prefix).take(prefix_size as u64).chain(input);
    if !encrypted {
        return Ok((Payload::Plain(source), false));
    }
    ensure!(
        !passphrase.is_empty(),
        "encrypted backup: set FORGED_BACKUP_PASSPHRASE (or pass --passphrase-file)"
    );
    let mut header = [0u8; MAGIC.len() + 1 + SALT_SIZE];
    source.read_exact(&mut header)?;
    let version = header[MAGIC.len()];
    match version {
        LEGACY_VERSION | STREAM_VERSION => {}
        _ => bail!("unsupported encrypted backup version: {version}"),
    }
    let key = derive_key(passphrase, &header[MAGIC.len() + 1..])?;
    Ok((
        Payload::Encrypted(Box::new(DecryptReader {
            source,
            key,
            version,
            chunk: Vec::new(),
            offset: 0,
            index: 0,
            done: false,
            failed: false,
        })),
        true,
    ))
}

enum Payload<R> {
    Plain(R),
    Encrypted(Box<DecryptReader<R>>),
}

impl<R: Read> Read for Payload<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(input) => input.read(output),
            Self::Encrypted(input) => input.read(output),
        }
    }
}

struct DecryptReader<R> {
    source: R,
    key: LessSafeKey,
    version: u8,
    chunk: Vec<u8>,
    offset: usize,
    index: u64,
    done: bool,
    failed: bool,
}

impl<R: Read> DecryptReader<R> {
    fn read_chunk(&mut self) -> io::Result<()> {
        let mut length = [0u8; 4];
        match fill(&mut self.source, &mut length)? {
            0 if self.version == LEGACY_VERSION => {
                self.done = true;
                return Ok(());
            }
            0 => return Err(invalid("decrypt: missing final chunk (truncated archive)")),
            4 => {}
            _ => return Err(invalid("decrypt: truncated chunk header")),
        }
        let length = u32::from_be_bytes(length) as usize;
        if !(TAG_SIZE..=CHUNK_SIZE + TAG_SIZE).contains(&length) {
            return Err(invalid(
                "decrypt: chunk length out of range (corrupted archive)",
            ));
        }
        let mut nonce = [0u8; NONCE_SIZE];
        self.source.read_exact(&mut nonce)?;
        self.chunk.resize(length, 0);
        self.source.read_exact(&mut self.chunk)?;

        let position = self.index.to_be_bytes();
        let aad: &[u8] = if self.version == STREAM_VERSION {
            &position
        } else {
            &[]
        };
        let clear_length = self
            .key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut self.chunk,
            )
            .map_err(|_| {
                if self.index == 0 {
                    invalid("cannot decrypt backup: wrong passphrase (or corrupted archive)")
                } else {
                    invalid(format!(
                        "decrypt chunk {}: authentication failed",
                        self.index
                    ))
                }
            })?
            .len();
        self.chunk.truncate(clear_length);
        self.offset = 0;

        if self.version == STREAM_VERSION && clear_length == 0 {
            if fill(&mut self.source, &mut [0u8; 1])? != 0 {
                return Err(invalid("decrypt: unexpected data after final chunk"));
            }
            self.done = true;
        } else {
            self.index = self
                .index
                .checked_add(1)
                .ok_or_else(|| invalid("too many backup chunks"))?;
        }
        Ok(())
    }
}

impl<R: Read> Read for DecryptReader<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.failed {
            return Err(invalid(
                "decrypt: backup stream already failed authentication",
            ));
        }
        while self.offset == self.chunk.len() {
            if self.done {
                return Ok(0);
            }
            if let Err(error) = self.read_chunk() {
                self.failed = true;
                return Err(error);
            }
        }
        let remaining = &self.chunk[self.offset..];
        let copied = output.len().min(remaining.len());
        output[..copied].copy_from_slice(&remaining[..copied]);
        self.offset += copied;
        Ok(copied)
    }
}

fn fill(reader: &mut impl Read, mut output: &mut [u8]) -> io::Result<usize> {
    let capacity = output.len();
    while !output.is_empty() {
        match reader.read(output) {
            Ok(0) => break,
            Ok(count) => output = &mut output[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(capacity - output.len())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
