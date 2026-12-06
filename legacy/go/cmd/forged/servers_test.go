package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/config"
)

func TestArgoCDRequiresExternalRunner(t *testing.T) {
	bindings := filepath.Join(t.TempDir(), "argocd.json")
	if err := os.WriteFile(bindings, []byte(`[{"repository_id":42,"repository":"team/app","environment":"prod","project":"team","namespace":"argocd","application":"app-prod"}]`), 0600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("FORGED_ARGOCD_URL", "https://argocd.example.test")
	t.Setenv("FORGED_ARGOCD_TOKEN", "unit-test-token")
	t.Setenv("FORGED_ARGOCD_BINDINGS", bindings)
	err := runServers(t.Context(), &config.Config{}, nil)
	if err == nil || !strings.Contains(err.Error(), "FORGED_CI_REQUIRE_EXTERNAL_RUNNER=1") {
		t.Fatalf("configured Argo CD without isolated CI returned %v", err)
	}
}
