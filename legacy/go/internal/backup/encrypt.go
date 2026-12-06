package backup

import (
	"bufio"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"

	"golang.org/x/crypto/argon2"
)

// Encryption format (best-effort, no spec'd container — just enough to be
// auditable):
//
//   8 bytes  magic     "FORGEDB1"
//   1 byte   version   0x02 (0x01 is accepted for existing backups)
//   16 bytes salt      (Argon2id KDF salt)
//   ... encrypted chunks
//
// Chunk format: 4-byte BE length || nonce-12 || ciphertext-with-tag.
// Chunk size = 1 MiB plaintext. Version 2 authenticates each chunk's position
// and requires a final authenticated empty chunk to detect truncation.
//
// This isn't age/openssl-compatible — `forged restore` (and the admin
// backup verify) decrypt transparently given FORGED_BACKUP_PASSPHRASE. KDF parameters are
// hard-coded conservative defaults; tweak if 4 GiB is your average backup.

const (
	magic        = "FORGEDB1"
	legacyFormat = byte(0x01)
	streamFormat = byte(0x02)
	saltLen      = 16
	keyLen       = 32      // AES-256
	chunkSize    = 1 << 20 // 1 MiB
	nonceLen     = 12
	argonTime    = 1
	argonMemory  = 64 * 1024 // 64 MiB
	argonThreads = 4
)

// EncryptFile encrypts `src` to `dst` using a passphrase-derived key.
// Returns the path written, which is `dst`. Removes `src` on success.
func EncryptFile(src, dst, passphrase string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()

	out, err := os.CreateTemp(filepath.Dir(dst), ".forged-encrypted-*")
	if err != nil {
		return err
	}
	defer func() {
		out.Close()
		_ = os.Remove(out.Name())
	}()
	if err := EncryptStream(out, in, passphrase); err != nil {
		return err
	}
	if err := out.Sync(); err != nil {
		return err
	}
	if err := out.Close(); err != nil {
		return err
	}
	if err := os.Rename(out.Name(), dst); err != nil {
		return err
	}
	_ = os.Remove(src)
	return nil
}

// EncryptStream copies and encrypts src with bounded memory. Callers should
// publish the destination only when the copy and the producer both succeed.
func EncryptStream(dst io.Writer, src io.Reader, passphrase string) error {
	if passphrase == "" {
		return errors.New("encrypt: empty passphrase")
	}
	header := make([]byte, len(magic)+1+saltLen)
	copy(header, magic)
	header[len(magic)] = streamFormat
	salt := header[len(magic)+1:]
	if _, err := rand.Read(salt); err != nil {
		return err
	}
	key := argon2.IDKey([]byte(passphrase), salt, argonTime, argonMemory, argonThreads, keyLen)
	block, err := aes.NewCipher(key)
	if err != nil {
		return err
	}
	aead, err := cipher.NewGCM(block)
	if err != nil {
		return err
	}

	if _, err := dst.Write(header); err != nil {
		return err
	}

	buf := make([]byte, chunkSize)
	for index := uint64(0); ; index++ {
		n, err := io.ReadFull(src, buf)
		if err != nil && err != io.EOF && err != io.ErrUnexpectedEOF {
			return err
		}
		if err := writeEncryptedChunk(dst, aead, index, buf[:n]); err != nil {
			return err
		}
		if n == 0 {
			return nil
		}
	}
}

// EncryptFromWriter streams a producer into an encrypted destination without
// writing a plaintext intermediate file.
func EncryptFromWriter(dst io.Writer, passphrase string, produce func(io.Writer) error) error {
	reader, writer := io.Pipe()
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = writer.CloseWithError(produce(writer))
	}()
	err := EncryptStream(dst, reader, passphrase)
	_ = reader.Close()
	<-done
	return err
}

func writeEncryptedChunk(dst io.Writer, aead cipher.AEAD, index uint64, plaintext []byte) error {
	var prefix [4 + nonceLen]byte
	nonce := prefix[4:]
	if _, err := rand.Read(nonce); err != nil {
		return err
	}
	var position [8]byte
	binary.BigEndian.PutUint64(position[:], index)
	ct := aead.Seal(nil, nonce, plaintext, position[:])
	binary.BigEndian.PutUint32(prefix[:4], uint32(len(ct)))
	if _, err := dst.Write(prefix[:]); err != nil {
		return err
	}
	_, err := dst.Write(ct)
	return err
}

// ErrWrongPassphrase is returned when the first ciphertext chunk fails AEAD
// authentication — in practice always a wrong FORGED_BACKUP_PASSPHRASE.
var ErrWrongPassphrase = errors.New("cannot decrypt backup: wrong passphrase (or corrupted archive)")

// ErrNotEncrypted is returned by NewDecryptReader when the stream does not
// start with the forged encryption header.
var ErrNotEncrypted = errors.New("not a forged-encrypted backup (magic mismatch)")

// NewDecryptReader returns a streaming reader that yields the plaintext of a
// stream produced by EncryptFile. The header is validated (and the key
// derived) eagerly; chunk authentication errors surface from Read. A wrong
// passphrase fails on the first chunk with ErrWrongPassphrase.
func NewDecryptReader(r io.Reader, passphrase string) (io.Reader, error) {
	if passphrase == "" {
		return nil, errors.New("decrypt: empty passphrase (set FORGED_BACKUP_PASSPHRASE)")
	}
	hdr := make([]byte, len(magic)+1+saltLen)
	if _, err := io.ReadFull(r, hdr); err != nil {
		if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
			return nil, ErrNotEncrypted
		}
		return nil, err
	}
	if string(hdr[:len(magic)]) != magic {
		return nil, ErrNotEncrypted
	}
	format := hdr[len(magic)]
	if format != legacyFormat && format != streamFormat {
		return nil, fmt.Errorf("unsupported encrypted backup version: %d", hdr[len(magic)])
	}
	salt := hdr[len(magic)+1:]
	key := argon2.IDKey([]byte(passphrase), salt, argonTime, argonMemory, argonThreads, keyLen)
	block, err := aes.NewCipher(key)
	if err != nil {
		return nil, err
	}
	aead, err := cipher.NewGCM(block)
	if err != nil {
		return nil, err
	}
	return &decryptReader{src: r, aead: aead, format: format}, nil
}

type decryptReader struct {
	src    io.Reader
	aead   cipher.AEAD
	format byte
	buf    []byte // decrypted bytes not yet returned
	chunks uint64
	err    error
}

func (d *decryptReader) Read(p []byte) (int, error) {
	for len(d.buf) == 0 {
		if d.err != nil {
			return 0, d.err
		}
		d.err = d.next()
	}
	n := copy(p, d.buf)
	d.buf = d.buf[n:]
	return n, nil
}

// next decrypts one chunk into d.buf. Returns io.EOF at a clean chunk boundary.
func (d *decryptReader) next() error {
	var lenBuf [4]byte
	if _, err := io.ReadFull(d.src, lenBuf[:]); err != nil {
		if err == io.EOF && d.format == legacyFormat {
			return io.EOF
		}
		if err == io.EOF {
			return errors.New("decrypt: missing final chunk (truncated archive)")
		}
		return fmt.Errorf("decrypt: truncated chunk header: %w", err)
	}
	l := binary.BigEndian.Uint32(lenBuf[:])
	overhead := uint32(d.aead.Overhead())
	if l < overhead || l > chunkSize+overhead {
		return errors.New("decrypt: chunk length out of range (corrupted archive)")
	}
	nonce := make([]byte, nonceLen)
	if _, err := io.ReadFull(d.src, nonce); err != nil {
		return fmt.Errorf("decrypt: truncated chunk: %w", err)
	}
	ct := make([]byte, l)
	if _, err := io.ReadFull(d.src, ct); err != nil {
		return fmt.Errorf("decrypt: truncated chunk: %w", err)
	}
	var position [8]byte
	var additionalData []byte
	if d.format == streamFormat {
		binary.BigEndian.PutUint64(position[:], d.chunks)
		additionalData = position[:]
	}
	pt, err := d.aead.Open(nil, nonce, ct, additionalData)
	if err != nil {
		if d.chunks == 0 {
			return ErrWrongPassphrase
		}
		return fmt.Errorf("decrypt chunk %d: %w (corrupted archive?)", d.chunks, err)
	}
	if d.format == streamFormat && len(pt) == 0 {
		if _, err := io.ReadFull(d.src, lenBuf[:1]); err != io.EOF {
			return errors.New("decrypt: unexpected data after final chunk")
		}
		return io.EOF
	}
	d.chunks++
	d.buf = pt
	return nil
}

// OpenArchive opens a backup archive or PostgreSQL dump for reading its payload,
// transparently decrypting it when it carries the forged encryption header
// (.tar.gz.enc). Encryption is detected by magic bytes, not the extension.
func OpenArchive(path, passphrase string) (io.ReadCloser, bool, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, false, err
	}
	r, encrypted, err := ArchiveReader(f, passphrase)
	if err != nil {
		f.Close()
		return nil, encrypted, fmt.Errorf("%s: %w", filepath.Base(path), err)
	}
	return readCloser{Reader: r, Closer: f}, encrypted, nil
}

// ArchiveReader decrypts a recognized backup stream and preserves plain input.
func ArchiveReader(src io.Reader, passphrase string) (io.Reader, bool, error) {
	r := bufio.NewReader(src)
	if prefix, _ := r.Peek(len(magic)); string(prefix) != magic {
		return r, false, nil
	}
	if passphrase == "" {
		return nil, true, errors.New("encrypted backup: set FORGED_BACKUP_PASSPHRASE (or pass --passphrase-file)")
	}
	decrypt, err := NewDecryptReader(r, passphrase)
	return decrypt, true, err
}

type readCloser struct {
	io.Reader
	io.Closer
}

// DecryptFile reverses EncryptFile.
func DecryptFile(src, dst, passphrase string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	r, err := NewDecryptReader(in, passphrase)
	if err != nil {
		return err
	}
	out, err := os.Create(dst + ".tmp")
	if err != nil {
		return err
	}
	defer func() {
		out.Close()
		_ = os.Remove(dst + ".tmp")
	}()
	if _, err := io.Copy(out, r); err != nil {
		return err
	}
	if err := out.Close(); err != nil {
		return err
	}
	return os.Rename(dst+".tmp", dst)
}

// IsEncrypted peeks at the file header to detect an encrypted backup.
func IsEncrypted(path string) bool {
	f, err := os.Open(path)
	if err != nil {
		return false
	}
	defer f.Close()
	buf := make([]byte, len(magic))
	if _, err := io.ReadFull(f, buf); err != nil {
		return false
	}
	return string(buf) == magic
}
