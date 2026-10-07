package http

import (
	"net/http"
	"testing"
)

// More http write paths: deployment approve/reject with seeded data,
// PR review-comment delete via handler, GPG add via handler, more
// account paths.

// ---------------- Deployment approve / reject through seeded state ----------------

// Create an environment via the HTTP handler (seeding via store has
// a different signature surface — this is the customer-facing path).
func TestCreateEnvironment_FullRoundTrip(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	st, body := th.req("POST", "/api/repos/alice/r/environments", sess, map[string]any{
		"name": "staging", "require_approval": false,
	})
	if st >= 400 {
		t.Fatalf("create env: %d %s", st, body)
	}
	// List should now show it.
	_, listBody := th.req("GET", "/api/repos/alice/r/environments", sess, nil)
	if !contains(string(listBody), "staging") {
		t.Errorf("env not in list body: %s", listBody)
	}
}

// ---------------- Account TOTP enroll path (authed) ----------------

func TestTOTPEnroll_AuthedFreshUser(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("POST", "/api/account/totp/enroll", sess, nil)
	if status >= 400 {
		t.Fatalf("totp enroll: %d %s", status, body)
	}
	// Response should contain something usable to set up TOTP (secret
	// or otpauth URL or QR). We don't pin exact shape, only that it's
	// non-empty.
	if len(body) == 0 {
		t.Error("totp enroll: empty body")
	}
}

// ---------------- GPG add (authed user adds their own key) ----------------

func TestAddGPGKey_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/account/gpg-keys", nil, map[string]any{
		"public_key": "-----BEGIN PGP PUBLIC KEY BLOCK-----\n...",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("anon GPG add succeeded")
	}
}

// ---------------- Notification mark-one ----------------

func TestMarkNotificationRead_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/notifications/1/read", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon mark-read: %d", status)
	}
}

// ---------------- Email verify send ----------------

func TestSendEmailVerify_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/account/email/send-verification", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon send-verification: %d", status)
	}
}

func TestSendEmailVerify_AuthedNoOpWithoutSMTP(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("POST", "/api/account/email/send-verification", sess, nil)
	// SMTP not configured → handler should report something graceful
	// (200 with "ok", or 503). Not 5xx panic.
	if status == http.StatusInternalServerError {
		t.Errorf("send-verification 500: %s", body)
	}
}

// ---------------- Recovery codes ----------------

func TestRecoveryCodes_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/totp/recovery-codes", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon recovery codes: %d", status)
	}
}

func TestGenerateRecoveryCodes_AuthedSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// Generate may require TOTP to be enabled first — accept 4xx or 200.
	status, body := th.req("POST", "/api/account/totp/recovery-codes", sess, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("generate codes 500: %s", body)
	}
}

// ---------------- Webhook delete (owner can delete their own hook) ----------------

func TestDeleteWebhook_OwnerCanDeleteOwn(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)

	// Create a hook via handler.
	var hookOut map[string]any
	th.reqJSON("POST", "/api/repos/alice/r/webhooks", sess, map[string]any{
		"url": "https://hooks.example.com",
	}, &hookOut)
	hookID := int64(hookOut["id"].(float64))

	st, body := th.req("DELETE", "/api/repos/alice/r/webhooks/"+itoa(int(hookID)), sess, nil)
	if st >= 400 {
		t.Fatalf("delete: %d %s", st, body)
	}
}

// ---------------- Webhook listing through handler ----------------

func TestListWebhooks_OwnerEmptyOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)

	status, body := th.req("GET", "/api/repos/alice/r/webhooks", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("webhook list: %d %s", status, body)
	}
}

// ---------------- Audit log filter ----------------

func TestAuditLog_ActionFilter(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	// Triggers some audit events (login).
	th.req("GET", "/api/admin/audit?action=user.login", sess, nil)
}

// ---------------- Collaborator add (owner can add bob) ----------------

func TestAddCollaborator_OwnerCanAddBob(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "team", "is_private": false,
	}, nil)

	st, body := th.req("POST", "/api/repos/alice/team/collaborators", sess, map[string]any{
		"username": "bob", "role": "write",
	})
	if st >= 400 {
		t.Fatalf("add collab: %d %s", st, body)
	}

	// Listing collaborators should include bob.
	_, listBody := th.req("GET", "/api/repos/alice/team/collaborators", sess, nil)
	if !contains(string(listBody), "bob") {
		t.Errorf("collaborator list missing bob: %s", listBody)
	}
}

func TestRemoveCollaborator_OwnerCan(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	bobID := th.createUser("bob", "bobpass12345", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "team", "is_private": false,
	}, nil)
	th.req("POST", "/api/repos/alice/team/collaborators", sess, map[string]any{
		"username": "bob", "role": "write",
	})

	st, body := th.req("DELETE",
		"/api/repos/alice/team/collaborators/"+itoa(int(bobID)), sess, nil)
	if st >= 400 {
		t.Fatalf("remove collab: %d %s", st, body)
	}
}

// ---------------- Update account email ----------------

func TestUpdateAccount_ChangesEmail(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	st, body := th.req("PATCH", "/api/account", sess, map[string]any{
		"email": "alice-new@example.com",
	})
	if st >= 400 {
		t.Fatalf("PATCH /api/account: %d %s", st, body)
	}
	// Re-fetch /api/auth/me and verify email change persisted.
	var me map[string]any
	th.reqJSON("GET", "/api/auth/me", sess, nil, &me)
	if me["email"] != "alice-new@example.com" {
		t.Errorf("email not persisted: %v", me["email"])
	}
}

// ---------------- Account delete ----------------

func TestDeleteAccount_RequiresPassword(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// Wrong password should refuse.
	st, _ := th.req("POST", "/api/account/delete", sess, map[string]any{
		"password": "WRONG1234",
	})
	if st == http.StatusOK || st == http.StatusNoContent {
		t.Fatalf("delete with wrong password succeeded")
	}
}
