package events

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"testing"
)

// Events package UT. The `subscribes` matcher decides whether a webhook
// fires for a given event; the `SignatureValid` helper is what downstream
// systems use to verify the integrity of a delivery. Both are pure
// functions — easy to test, high consequence if wrong.

// subscribes: explicit match, hierarchical match ("pr" matches "pr.opened"),
// wildcard "*", empty / whitespace pieces, and absent subscription.
func TestSubscribes_ExactMatch(t *testing.T) {
	if !subscribes("push", "push") {
		t.Error("exact match failed")
	}
}

func TestSubscribes_HierarchicalMatch(t *testing.T) {
	// "pr" subscription should fire for "pr.opened", "pr.merged", etc.
	cases := []string{"pr.opened", "pr.closed", "pr.merged", "pr.review.submitted"}
	for _, ev := range cases {
		if !subscribes("pr", ev) {
			t.Errorf("hierarchical: 'pr' should match %q", ev)
		}
	}
}

func TestSubscribes_DoesNotMatchUnrelated(t *testing.T) {
	if subscribes("push", "pr.opened") {
		t.Error("'push' should not match 'pr.opened'")
	}
	if subscribes("pr", "push") {
		t.Error("'pr' should not match 'push'")
	}
}

// Prefix-but-not-period: "pr" should match "pr.opened" via the dot, but
// must NOT accidentally match "pretty" or "pre.cancel".
func TestSubscribes_NoPrefixBleed(t *testing.T) {
	if subscribes("pr", "pretty") {
		t.Error("'pr' should not match 'pretty' (no dot boundary)")
	}
	if subscribes("pus", "push") {
		t.Error("'pus' should not match 'push' (different tokens)")
	}
}

func TestSubscribes_Wildcard(t *testing.T) {
	if !subscribes("*", "anything.at.all") {
		t.Error("'*' should match anything")
	}
	if !subscribes("push,*", "pr.opened") {
		t.Error("'*' in a list should still match")
	}
}

func TestSubscribes_MultiList(t *testing.T) {
	if !subscribes("push,pr,issue", "pr.opened") {
		t.Error("multi-list should match middle item")
	}
	if subscribes("push,pr,issue", "release.published") {
		t.Error("multi-list shouldn't match unlisted event")
	}
}

func TestSubscribes_TrimsWhitespace(t *testing.T) {
	if !subscribes(" push , pr ", "push") {
		t.Error("whitespace in list should be trimmed")
	}
	if !subscribes(" push , pr ", "pr.opened") {
		t.Error("whitespace in list should be trimmed (hierarchical)")
	}
}

func TestSubscribes_EmptySubscription(t *testing.T) {
	if subscribes("", "anything") {
		t.Error("empty subscription should match nothing")
	}
	if subscribes(",,,", "anything") {
		t.Error("comma-soup subscription should match nothing")
	}
}

// ---------------- SignatureValid ----------------

// Helper: compute an HMAC-SHA256 header the way the emitter does it.
func mkSig(secret string, body []byte) string {
	mac := hmac.New(sha256.New, []byte(secret))
	mac.Write(body)
	return "sha256=" + hex.EncodeToString(mac.Sum(nil))
}

func TestSignatureValid_CorrectHMACAccepted(t *testing.T) {
	secret := "shared-secret"
	body := []byte(`{"event":"push"}`)
	header := mkSig(secret, body)
	if !SignatureValid(secret, header, body) {
		t.Error("correct HMAC was rejected")
	}
}

func TestSignatureValid_TamperedBodyRejected(t *testing.T) {
	secret := "shared-secret"
	original := []byte(`{"event":"push"}`)
	tampered := []byte(`{"event":"merge"}`)
	header := mkSig(secret, original)
	if SignatureValid(secret, header, tampered) {
		t.Error("tampered body accepted — signature check is broken")
	}
}

func TestSignatureValid_WrongSecretRejected(t *testing.T) {
	body := []byte(`{"event":"push"}`)
	header := mkSig("real-secret", body)
	if SignatureValid("attacker-secret", header, body) {
		t.Error("wrong secret was accepted")
	}
}

func TestSignatureValid_MissingPrefixRejected(t *testing.T) {
	body := []byte(`{}`)
	// Same hex but without the "sha256=" prefix.
	mac := hmac.New(sha256.New, []byte("s"))
	mac.Write(body)
	hex := hex.EncodeToString(mac.Sum(nil))
	if SignatureValid("s", hex, body) {
		t.Error("missing 'sha256=' prefix was accepted (header forgery vector)")
	}
}

func TestSignatureValid_GarbageHeaderRejected(t *testing.T) {
	if SignatureValid("s", "sha256=not-hex", []byte("body")) {
		t.Error("garbage hex accepted")
	}
	if SignatureValid("s", "", []byte("body")) {
		t.Error("empty header accepted")
	}
}

// Length-attack defensive: HMAC compare must be constant-time. We can't
// directly assert timing, but we can assert that a header of wrong length
// is rejected without crashing.
func TestSignatureValid_DoesNotPanicOnWeirdInput(t *testing.T) {
	cases := []string{
		"sha256=",
		"sha256=" + string(make([]byte, 0)),
		"sha256=zzzz",
		"sha512=" + hex.EncodeToString(make([]byte, 32)),
	}
	for _, c := range cases {
		_ = SignatureValid("s", c, []byte("b"))
	}
}
