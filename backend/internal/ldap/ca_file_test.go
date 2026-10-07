package ldap

import (
	"encoding/pem"
	"os"
	"path/filepath"
	"testing"

	"github.com/fengwenxuan/forged/internal/config"
)

// The private-CA path operators actually use: FORGED_LDAP_CA_FILE → config
// → ldap.Config.RootCAs. A directory signed by that CA must verify for both
// ldaps:// and StartTLS without InsecureSkipTLSVerify.
func TestAuthenticate_RootCAsFromConfigCAFile(t *testing.T) {
	for _, ldaps := range []bool{true, false} {
		d := newFakeDirectory(t, ldaps)
		caFile := filepath.Join(t.TempDir(), "ldap-ca.pem")
		pemBytes := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: d.tlsConf.Certificates[0].Certificate[0]})
		if err := os.WriteFile(caFile, pemBytes, 0o600); err != nil {
			t.Fatal(err)
		}
		t.Setenv("FORGED_LDAP_CA_FILE", caFile)
		pool, err := config.FromEnv().LDAPRootCAs()
		if err != nil || pool == nil {
			t.Fatalf("LDAPRootCAs: pool=%v err=%v", pool, err)
		}

		cfg := d.config()
		cfg.StartTLS = !ldaps
		cfg.InsecureSkipTLSVerify = false
		cfg.RootCAs = pool
		if _, err := Authenticate(cfg, "alice", "alice-pw"); err != nil {
			t.Errorf("ldaps=%v: authenticate with CA from file: %v", ldaps, err)
		}
	}
}
