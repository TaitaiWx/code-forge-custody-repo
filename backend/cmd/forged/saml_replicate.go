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
	"path/filepath"
	"time"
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
