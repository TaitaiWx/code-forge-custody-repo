package backup

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"errors"
	"fmt"
	"io"
	"os"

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
// This isn't age/openssl-compatible — but anyone who can run forged can
// `forged backup decrypt <passphrase>` to extract. KDF parameters are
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

// DecryptFile reverses EncryptFile.
func DecryptFile(src, dst, passphrase string) error {
	if passphrase == "" {
		return errors.New("decrypt: empty passphrase")
	}
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()

	hdr := make([]byte, len(magic)+1+saltLen)
	if _, err := io.ReadFull(in, hdr); err != nil {
		return err
	}
	if string(hdr[:len(magic)]) != magic {
		return fmt.Errorf("not a forged-encrypted backup (magic mismatch)")
	}
	if hdr[len(magic)] != version {
		return fmt.Errorf("unsupported encrypted backup version: %d", hdr[len(magic)])
	}
	salt := hdr[len(magic)+1:]
	key := argon2.IDKey([]byte(passphrase), salt, argonTime, argonMemory, argonThreads, keyLen)
	block, err := aes.NewCipher(key)
	if err != nil {
		return err
	}
	aead, err := cipher.NewGCM(block)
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
	for {
		var lenBuf [4]byte
		if _, err := io.ReadFull(in, lenBuf[:]); err != nil {
			if err == io.EOF {
				break
			}
			return err
		}
		l := uint32(lenBuf[0])<<24 | uint32(lenBuf[1])<<16 | uint32(lenBuf[2])<<8 | uint32(lenBuf[3])
		nonce := make([]byte, nonceLen)
		if _, err := io.ReadFull(in, nonce); err != nil {
			return err
		}
		ct := make([]byte, l)
		if _, err := io.ReadFull(in, ct); err != nil {
			return err
		}
		pt, err := aead.Open(nil, nonce, ct, nil)
		if err != nil {
			return fmt.Errorf("decrypt chunk: %w (wrong passphrase?)", err)
		}
		if _, err := out.Write(pt); err != nil {
			return err
		}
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
