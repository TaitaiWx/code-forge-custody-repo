package http

import (
	"encoding/json"
	"net/http"
	"testing"
)

func TestPasskeysRequireConfiguredBrowserOriginAndReauthentication(t *testing.T) {
	defaults := newTestHarness(t)
	status, body := defaults.req(http.MethodGet, "/api/auth/passkeys", nil, nil)
	if status != http.StatusOK || !containsPasskeyAvailability(t, body, false) {
		t.Fatalf("default passkey availability = %d %s", status, body)
	}

	h := newTestHarnessWithDSN(t, "", func(deps *Deps) { deps.PublicURL = "http://localhost:18080" })
	h.createUser("passkey-owner", "passkey-test-password", false)
	owner := h.loginAs("passkey-owner", "passkey-test-password")
	status, body = h.req(http.MethodGet, "/api/auth/passkeys", nil, nil)
	if status != http.StatusOK || !containsPasskeyAvailability(t, body, true) {
		t.Fatalf("configured passkey availability = %d %s", status, body)
	}
	status, body = h.req(http.MethodPost, "/api/account/passkeys/register/begin", owner,
		map[string]string{"name": "Test key", "password": "wrong-password"})
	if status != http.StatusForbidden {
		t.Fatalf("registration with incorrect password = %d %s", status, body)
	}
	status, body = h.req(http.MethodPost, "/api/account/passkeys/register/begin", owner,
		map[string]string{"name": "Test key", "password": "passkey-test-password"})
	if status != http.StatusOK {
		t.Fatalf("start authenticated registration = %d %s", status, body)
	}
}

func containsPasskeyAvailability(t *testing.T, body []byte, want bool) bool {
	t.Helper()
	var response struct {
		Available *bool `json:"available"`
	}
	return json.Unmarshal(body, &response) == nil && response.Available != nil && *response.Available == want
}
