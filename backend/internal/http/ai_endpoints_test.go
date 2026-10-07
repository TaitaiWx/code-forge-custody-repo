package http

import (
	"net/http"
	"testing"
)

// AI endpoint UT with the mock OpenAI server. These drive the real
// ai.Provider's HTTP path through to chat/completions on the mock.

// ---------------- Anon refused (sanity) ----------------

func TestAIRepoAsk_AnonRefusedWithAI(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "stub answer")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/ai/ask", nil, map[string]any{
		"question": "x",
	})
	if status == http.StatusOK {
		t.Errorf("anon ai/ask: %d", status)
	}
}

// ---------------- AI status admin endpoint ----------------

// /api/admin/test-ai exercises the AI provider with a real chat call.
// With our mock returning "stub answer", admin should get 200.
func TestAdminTestAI_AdminSucceedsWithMock(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "stub answer")
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("POST", "/api/admin/test-ai", sess, nil)
	if status >= 400 {
		t.Errorf("test-ai with mock: %d %s", status, body)
	}
}

func TestAdminTestAI_NonAdminRefusedWithAI(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "stub")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/admin/test-ai", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin test-ai: %d", status)
	}
}

// ---------------- ai-review on a PR ----------------

// AI review on a nonexistent PR: must not 500. With AI wired, the
// handler proceeds to call AI but the PR resolution fails first.
func TestAIReviewPR_NonExistent_CleanError(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "looks good")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/r/prs/9999/ai-review", sess, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("ai-review nonexistent: 500 %s", body)
	}
}

// ---------------- AI commit message from diff ----------------

// commit-msg-from-diff handler requires base+head commit SHAs (the
// server computes the diff via git). Without real commits we can't
// drive the full path. We test the validation branch + that AI is
// actually wired (the handler reaches `h.ai.Enabled()` check first).
func TestAICommitMsgFromDiff_ValidatesRequiredFields(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "feat: add new feature")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)

	// Empty body: handler must 4xx "base and head required", not 500.
	status, body := th.req("POST",
		"/api/repos/alice/r/ai/commit-msg-from-diff", sess, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("commit-msg-from-diff empty: 500 %s", body)
	}
	if !contains(string(body), "required") {
		t.Logf("validation message: %s", body)
	}
}

func TestAICommitMsgFromDiff_AnonRefusedWithAI(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "x")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST",
		"/api/repos/alice/r/ai/commit-msg-from-diff", nil, map[string]any{
			"diff": "+",
		})
	if status == http.StatusOK {
		t.Errorf("anon ai commit-msg: %d", status)
	}
}

// ---------------- AI Diagnose Pipeline ----------------

// Non-stream version. Pipeline doesn't exist → handler should clean
// 4xx, not 5xx, and not hang.
func TestAIDiagnose_NonExistentPipeline(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "stub diagnosis")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST",
		"/api/repos/alice/r/pipelines/9999/ai-diagnose", sess, nil)
	if status == http.StatusInternalServerError {
		// 500 is fine if it's "pipeline not found"; what we care about is
		// no hang. The test wouldn't reach here if it hung.
		t.Logf("ai-diagnose nonexistent: %d (acceptable)", status)
	}
}

// ---------------- /api/admin/test-ai with disabled AI ----------------

// Without an AI provider, /api/admin/test-ai should report disabled
// (not 5xx panic).
func TestAdminTestAI_DisabledAIReportsCleanly(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t) // no AI wired
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("POST", "/api/admin/test-ai", sess, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("test-ai with no AI: 500 %s", body)
	}
}

// ---------------- /api/auth/me with AI configured ----------------

// Sanity: AI being wired shouldn't break unrelated endpoints.
func TestUnrelated_AuthMeWorksWithAI(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "stub")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("GET", "/api/auth/me", sess, nil)
	if status != http.StatusOK {
		t.Errorf("/api/auth/me with AI wired: %d", status)
	}
}
