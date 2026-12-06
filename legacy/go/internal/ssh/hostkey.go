package ssh

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/pem"
	"fmt"
	"os"
	"path/filepath"

	xssh "golang.org/x/crypto/ssh"
)

// HostFingerprint reads the on-disk host key and returns the SHA-256
// fingerprint in OpenSSH format (matches what `ssh-keygen -lf <pub> -E sha256`
// produces, e.g. "SHA256:abc...="). Returns "" if the key can't be read.
func HostFingerprint(path string) (sha256Fp, openSSHPub string, err error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return "", "", err
	}
	signer, err := xssh.ParsePrivateKey(data)
	if err != nil {
		return "", "", err
	}
	pub := signer.PublicKey()
	wire := pub.Marshal()
	sum := sha256.Sum256(wire)
	fp := "SHA256:" + base64.RawStdEncoding.EncodeToString(sum[:])
	authorized := string(xssh.MarshalAuthorizedKey(pub)) // includes trailing newline
	return fp, authorized, nil
}

// ensureHostKey makes sure an ed25519 SSH host key exists at the given path,
// generating one if needed.
func ensureHostKey(path string) error {
	if _, err := os.Stat(path); err == nil {
		return nil
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	_, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return fmt.Errorf("generate ed25519: %w", err)
	}
	pemBlock, err := xssh.MarshalPrivateKey(priv, "")
	if err != nil {
		return fmt.Errorf("marshal private key: %w", err)
	}
	encoded := pem.EncodeToMemory(pemBlock)
	if err := os.WriteFile(path, encoded, 0o600); err != nil {
		return fmt.Errorf("write host key: %w", err)
	}
	return nil
}
