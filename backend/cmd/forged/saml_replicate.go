package main

import (
	"crypto/rand"
	"crypto/rsa"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"flag"
	"fmt"
	"math/big"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/config"
)

// =============================================================================
// `forged saml-keygen` — generate self-signed SP cert + RSA key for SAML.
//
// Output: <out-dir>/saml.crt + saml.key (PEM, mode 0600 for key).
// Plug the paths into FORGED_SAML_<NAME>_CERT_PATH / _KEY_PATH.
// =============================================================================

func runSAMLKeygen(args []string) error {
	fs := flag.NewFlagSet("saml-keygen", flag.ExitOnError)
	out := fs.String("out", ".", "output dir")
	cn := fs.String("cn", "forged-sp", "subject CommonName")
	years := fs.Int("years", 5, "validity duration in years")
	_ = fs.Parse(args)

	if err := os.MkdirAll(*out, 0o755); err != nil {
		return err
	}
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		return fmt.Errorf("generate RSA key: %w", err)
	}
	tmpl := x509.Certificate{
		SerialNumber:          big.NewInt(time.Now().UnixNano()),
		Subject:               pkix.Name{CommonName: *cn, Organization: []string{"forged"}},
		NotBefore:             time.Now().Add(-1 * time.Hour),
		NotAfter:              time.Now().AddDate(*years, 0, 0),
		KeyUsage:              x509.KeyUsageDigitalSignature | x509.KeyUsageKeyEncipherment,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth, x509.ExtKeyUsageServerAuth},
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, &tmpl, &tmpl, &key.PublicKey, key)
	if err != nil {
		return fmt.Errorf("create cert: %w", err)
	}
	certPath := filepath.Join(*out, "saml.crt")
	keyPath := filepath.Join(*out, "saml.key")
	cf, err := os.Create(certPath)
	if err != nil {
		return err
	}
	if err := pem.Encode(cf, &pem.Block{Type: "CERTIFICATE", Bytes: der}); err != nil {
		cf.Close()
		return err
	}
	cf.Close()
	kf, err := os.OpenFile(keyPath, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	if err := pem.Encode(kf, &pem.Block{Type: "RSA PRIVATE KEY", Bytes: x509.MarshalPKCS1PrivateKey(key)}); err != nil {
		kf.Close()
		return err
	}
	kf.Close()
	fmt.Printf("✓ wrote %s\n✓ wrote %s\n", certPath, keyPath)
	fmt.Println("\nNext: configure your SAML provider:")
	fmt.Println("  FORGED_SAML_PROVIDERS=okta")
	fmt.Println("  FORGED_SAML_OKTA_DISPLAY=\"Okta SSO\"")
	fmt.Println("  FORGED_SAML_OKTA_METADATA_URL=https://your-org.okta.com/.../sso/saml/metadata")
	fmt.Printf("  FORGED_SAML_OKTA_CERT_PATH=%s\n", certPath)
	fmt.Printf("  FORGED_SAML_OKTA_KEY_PATH=%s\n", keyPath)
	fmt.Println("\nThen import SP metadata into your IdP:")
	fmt.Println("  https://<your-forge>/api/auth/saml/okta/metadata")
	return nil
}

// =============================================================================
// `forged replicate` — Litestream wrapper.
//
// Auto-generates a litestream config from forged's data dir + the supplied
// replica URL, then exec's `litestream replicate -config /tmp/forged-litestream.yml`.
// Litestream binary must be on PATH (apt install litestream / brew install ...).
// =============================================================================

func runReplicate(args []string) error {
	fs := flag.NewFlagSet("replicate", flag.ExitOnError)
	dataDir := fs.String("data-dir", "", "forged data dir (default $FORGED_DATA_DIR or .)")
	configOnly := fs.Bool("config-only", false, "print generated litestream config + exit")
	_ = fs.Parse(args)

	if fs.NArg() < 1 {
		return fmt.Errorf("usage: forged replicate [--data-dir=...] <replica-url>\n" +
			"  examples:\n" +
			"    forged replicate s3://my-bucket/forged.db\n" +
			"    forged replicate sftp://backup@nas:/forged.db\n" +
			"    forged replicate file:///mnt/backup/forged.db")
	}
	target := fs.Arg(0)
	cfg := config.FromEnv()
	dd := *dataDir
	if dd == "" {
		dd = cfg.DataDir
	}
	if dd == "" || dd == "." {
		// Prefer current working dir.
		dd, _ = os.Getwd()
	}
	dbPath := filepath.Join(dd, "forged.db")
	if _, err := os.Stat(dbPath); err != nil {
		return fmt.Errorf("forged.db not found at %s: %w", dbPath, err)
	}

	yaml := buildLitestreamConfig(dbPath, target)
	if *configOnly {
		fmt.Print(yaml)
		return nil
	}
	if _, err := exec.LookPath("litestream"); err != nil {
		return fmt.Errorf("litestream binary not found in PATH.\nInstall:\n  apt install litestream  # debian/ubuntu\n  brew install benbjohnson/litestream/litestream  # macos\n  https://litestream.io/install/")
	}
	tmp, err := os.CreateTemp("", "forged-litestream-*.yml")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if _, err := tmp.WriteString(yaml); err != nil {
		tmp.Close()
		return err
	}
	tmp.Close()
	fmt.Printf("==> replicating %s → %s\n", dbPath, target)
	fmt.Printf("    litestream config: %s\n\n", tmp.Name())
	c := exec.Command("litestream", "replicate", "-config", tmp.Name())
	c.Stdout = os.Stdout
	c.Stderr = os.Stderr
	return c.Run()
}

func buildLitestreamConfig(dbPath, target string) string {
	var b strings.Builder
	b.WriteString("# Generated by `forged replicate` — see docs/HA.md\n")
	b.WriteString("dbs:\n")
	b.WriteString(fmt.Sprintf("  - path: %s\n", dbPath))
	b.WriteString("    replicas:\n")
	switch {
	case strings.HasPrefix(target, "s3://"):
		// s3://bucket/path → bucket + path
		rest := strings.TrimPrefix(target, "s3://")
		parts := strings.SplitN(rest, "/", 2)
		bucket := parts[0]
		path := ""
		if len(parts) > 1 {
			path = parts[1]
		}
		b.WriteString("      - type: s3\n")
		b.WriteString(fmt.Sprintf("        bucket: %s\n", bucket))
		b.WriteString(fmt.Sprintf("        path: %s\n", path))
		b.WriteString("        # Reads AWS_REGION + AWS_ACCESS_KEY_ID/_SECRET_ACCESS_KEY from env.\n")
	case strings.HasPrefix(target, "sftp://"):
		b.WriteString(fmt.Sprintf("      - url: %s\n", target))
	case strings.HasPrefix(target, "file://"):
		b.WriteString("      - type: file\n")
		b.WriteString(fmt.Sprintf("        path: %s\n", strings.TrimPrefix(target, "file://")))
	default:
		// Fallback: assume URL litestream supports.
		b.WriteString(fmt.Sprintf("      - url: %s\n", target))
	}
	b.WriteString("        snapshot-interval: 24h\n")
	b.WriteString("        retention: 720h  # 30 days\n")
	return b.String()
}
