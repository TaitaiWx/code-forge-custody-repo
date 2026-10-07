package backup

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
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
//   1 byte   version   0x01
//   16 bytes salt      (Argon2id KDF salt)
//   12 bytes nonce     (AES-GCM nonce, but we use a chunked stream below)
//   ... ciphertext-with-AEAD-tags-per-chunk
//
// Chunk format: 4-byte BE length || nonce-12 || ciphertext-with-tag.
// Chunk size = 1 MiB plaintext.
//
// This isn't age/openssl-compatible — `forged restore` (and the admin
// backup verify) decrypt transparently given FORGED_BACKUP_PASSPHRASE. KDF parameters are
// hard-coded conservative defaults; tweak if 4 GiB is your average backup.

const (
	magic        = "FORGEDB1"
	version      = byte(0x01)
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
	if passphrase == "" {
		return errors.New("encrypt: empty passphrase")
	}
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()

	out, err := os.Create(dst + ".tmp")
	if err != nil {
		return err
	}
	defer func() {
		out.Close()
		_ = os.Remove(dst + ".tmp")
	}()

	salt := make([]byte, saltLen)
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

	// Header.
	if _, err := out.Write([]byte(magic)); err != nil {
		return err
	}
	if _, err := out.Write([]byte{version}); err != nil {
		return err
	}
	if _, err := out.Write(salt); err != nil {
		return err
	}

	// Stream chunks.
	buf := make([]byte, chunkSize)
	for {
		n, rerr := io.ReadFull(in, buf)
		if n == 0 {
			if rerr == io.EOF {
				break
			}
			return rerr
		}
		nonce := make([]byte, nonceLen)
		if _, err := rand.Read(nonce); err != nil {
			return err
		}
		ct := aead.Seal(nil, nonce, buf[:n], nil)
		var lenBuf [4]byte
		l := uint32(len(ct))
		lenBuf[0] = byte(l >> 24)
		lenBuf[1] = byte(l >> 16)
		lenBuf[2] = byte(l >> 8)
		lenBuf[3] = byte(l)
		if _, err := out.Write(lenBuf[:]); err != nil {
			return err
		}
		if _, err := out.Write(nonce); err != nil {
			return err
		}
		if _, err := out.Write(ct); err != nil {
			return err
		}
		if rerr == io.EOF || rerr == io.ErrUnexpectedEOF {
			break
		}
	}
	if err := out.Sync(); err != nil {
		return err
	}
	if err := out.Close(); err != nil {
		return err
	}
	if err := os.Rename(dst+".tmp", dst); err != nil {
		return err
	}
	_ = os.Remove(src)
	return nil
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
	if hdr[len(magic)] != version {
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
	return &decryptReader{src: r, aead: aead}, nil
}

type decryptReader struct {
	src    io.Reader
	aead   cipher.AEAD
	buf    []byte // decrypted bytes not yet returned
	chunks int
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
		if err == io.EOF {
			return io.EOF
		}
		return fmt.Errorf("decrypt: truncated chunk header: %w", err)
	}
	l := uint32(lenBuf[0])<<24 | uint32(lenBuf[1])<<16 | uint32(lenBuf[2])<<8 | uint32(lenBuf[3])
	if l > chunkSize+uint32(d.aead.Overhead()) {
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
	pt, err := d.aead.Open(nil, nonce, ct, nil)
	if err != nil {
		if d.chunks == 0 {
			return ErrWrongPassphrase
		}
		return fmt.Errorf("decrypt chunk %d: %w (corrupted archive?)", d.chunks, err)
	}
	d.chunks++
	d.buf = pt
	return nil
}

// OpenArchive opens a backup archive for reading its tar.gz payload,
// transparently decrypting it when it carries the forged encryption header
// (.tar.gz.enc). Encryption is detected by magic bytes, not the extension.
func OpenArchive(path, passphrase string) (io.ReadCloser, bool, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, false, err
	}
	if !IsEncrypted(path) {
		return f, false, nil
	}
	if passphrase == "" {
		f.Close()
		return nil, true, fmt.Errorf("%s is encrypted: set FORGED_BACKUP_PASSPHRASE (or pass --passphrase-file)", filepath.Base(path))
	}
	r, err := NewDecryptReader(f, passphrase)
	if err != nil {
		f.Close()
		return nil, true, err
	}
	return readCloser{Reader: r, Closer: f}, true, nil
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
