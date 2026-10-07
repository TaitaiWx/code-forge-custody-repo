package http

import (
	"net/http"
	"strconv"
	"strings"
	"testing"
)

// Round 26: issue boards (kanban) handler UT. Previously all 0%-
// covered in api_issue_boards.go. Each test pins one contract a
// customer's "Boards" UI surface depends on.

// ---------------- Create board ----------------

func TestCreateBoard_OwnerSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b1", "is_private": false,
	}, nil)

	var out map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/b1/boards", sess, map[string]any{
		"name": "Roadmap", "description": "Q1 plan",
	}, &out)
	if status != http.StatusCreated {
		t.Fatalf("create board: %d %v", status, out)
	}
	if name, _ := out["Name"].(string); name != "Roadmap" {
		// Try lowercase too (the store may marshal struct field as snake_case).
		if name2, _ := out["name"].(string); name2 != "Roadmap" {
			t.Errorf("board name mismatch: %v", out)
		}
	}
}

func TestCreateBoard_EmptyNameRejected(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b2", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/b2/boards", sess, map[string]any{
		"name": "",
	})
	if status != http.StatusBadRequest {
		t.Errorf("empty name: %d", status)
	}
}

func TestCreateBoard_BadJSONRejected(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b3", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/b3/boards", sess, "garbage")
	if status != http.StatusBadRequest {
		t.Errorf("bad JSON: %d", status)
	}
}

func TestCreateBoard_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "b4", "is_private": false,
	}, nil)
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("POST", "/api/repos/alice/b4/boards", bobSess, map[string]any{
		"name": "Hijack",
	})
	if status == http.StatusCreated {
		t.Errorf("non-owner created board: %d", status)
	}
}

func TestCreateBoard_SeedDefaultCreatesColumns(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b5", "is_private": false,
	}, nil)
	var out map[string]any
	th.reqJSON("POST", "/api/repos/alice/b5/boards", sess, map[string]any{
		"name": "Seeded", "seed_default": true,
	}, &out)
	idF, _ := out["ID"].(float64)
	if idF == 0 {
		idF, _ = out["id"].(float64)
	}
	id := strconv.FormatInt(int64(idF), 10)

	// GET board → has 3 default columns.
	_, body := th.req("GET", "/api/repos/alice/b5/boards/"+id, sess, nil)
	for _, want := range []string{"Backlog", "Doing", "Done"} {
		if !strings.Contains(string(body), want) {
			t.Errorf("default column %q missing: %s", want, body)
		}
	}
}

// ---------------- List boards ----------------

func TestListBoards_AfterCreate(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b6", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/b6/boards", sess, map[string]any{
		"name": "VisibleBoard",
	}, nil)
	_, body := th.req("GET", "/api/repos/alice/b6/boards", sess, nil)
	if !strings.Contains(string(body), "VisibleBoard") {
		t.Errorf("list missing board: %s", body)
	}
}

// Boards endpoints are gated behind authentication (the boards UI
// is only accessible to signed-in users). Anon gets 401 even on a
// public repo. Pin this contract.
func TestListBoards_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b7", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/b7/boards", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon read boards: %d (expected refusal)", status)
	}
}

func TestListBoards_NonMemberOnPrivateRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "b8", "is_private": true,
	}, nil)
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("GET", "/api/repos/alice/b8/boards", bobSess, nil)
	if status == http.StatusOK {
		t.Errorf("non-member read private boards: %d", status)
	}
}

// ---------------- Get / Delete board ----------------

func TestGetBoard_UnknownID404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b9", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/b9/boards/99999", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("unknown board: %d", status)
	}
}

func TestGetBoard_BadID400(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b10", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/b10/boards/abc", sess, nil)
	if status != http.StatusBadRequest {
		t.Errorf("bad id: %d", status)
	}
}

func TestDeleteBoard_OwnerRoundTrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b11", "is_private": false,
	}, nil)
	var out map[string]any
	th.reqJSON("POST", "/api/repos/alice/b11/boards", sess, map[string]any{
		"name": "Disposable",
	}, &out)
	idF, _ := out["ID"].(float64)
	if idF == 0 {
		idF, _ = out["id"].(float64)
	}
	id := strconv.FormatInt(int64(idF), 10)
	status, _ := th.req("DELETE", "/api/repos/alice/b11/boards/"+id, sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete board: %d", status)
	}
	// GET after delete → 404.
	status, _ = th.req("GET", "/api/repos/alice/b11/boards/"+id, sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("get after delete: %d", status)
	}
}

func TestDeleteBoard_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "b12", "is_private": false,
	}, nil)
	var out map[string]any
	th.reqJSON("POST", "/api/repos/alice/b12/boards", aliceSess, map[string]any{
		"name": "Locked",
	}, &out)
	idF, _ := out["ID"].(float64)
	if idF == 0 {
		idF, _ = out["id"].(float64)
	}
	id := strconv.FormatInt(int64(idF), 10)

	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("DELETE", "/api/repos/alice/b12/boards/"+id, bobSess, nil)
	if status == http.StatusNoContent {
		t.Errorf("non-owner deleted board: %d", status)
	}
}

func TestDeleteBoard_UnknownID404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "b13", "is_private": false,
	}, nil)
	status, _ := th.req("DELETE", "/api/repos/alice/b13/boards/99999", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("delete unknown: %d", status)
	}
}

// ---------------- Columns ----------------

func TestAddBoardColumn_Roundtrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "bc1", "is_private": false,
	}, nil)
	var bout map[string]any
	th.reqJSON("POST", "/api/repos/alice/bc1/boards", sess, map[string]any{
		"name": "Board",
	}, &bout)
	bidF, _ := bout["ID"].(float64)
	if bidF == 0 {
		bidF, _ = bout["id"].(float64)
	}
	bid := strconv.FormatInt(int64(bidF), 10)

	var cout map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/bc1/boards/"+bid+"/columns", sess, map[string]any{
		"title": "In Review", "state": "open", "position": 1,
	}, &cout)
	if status != http.StatusCreated {
		t.Fatalf("add column: %d %v", status, cout)
	}
}

func TestAddBoardColumn_EmptyTitleRejected(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "bc2", "is_private": false,
	}, nil)
	var bout map[string]any
	th.reqJSON("POST", "/api/repos/alice/bc2/boards", sess, map[string]any{
		"name": "B",
	}, &bout)
	bidF, _ := bout["ID"].(float64)
	if bidF == 0 {
		bidF, _ = bout["id"].(float64)
	}
	bid := strconv.FormatInt(int64(bidF), 10)
	status, _ := th.req("POST", "/api/repos/alice/bc2/boards/"+bid+"/columns", sess, map[string]any{
		"title": "",
	})
	if status != http.StatusBadRequest {
		t.Errorf("empty title: %d", status)
	}
}

func TestAddBoardColumn_BadJSON(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "bc3", "is_private": false,
	}, nil)
	var bout map[string]any
	th.reqJSON("POST", "/api/repos/alice/bc3/boards", sess, map[string]any{"name": "B"}, &bout)
	bidF, _ := bout["ID"].(float64)
	if bidF == 0 {
		bidF, _ = bout["id"].(float64)
	}
	bid := strconv.FormatInt(int64(bidF), 10)
	status, _ := th.req("POST", "/api/repos/alice/bc3/boards/"+bid+"/columns", sess, "garbage")
	if status != http.StatusBadRequest {
		t.Errorf("bad json: %d", status)
	}
}

func TestDeleteBoardColumn_UnknownID404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "bc4", "is_private": false,
	}, nil)
	var bout map[string]any
	th.reqJSON("POST", "/api/repos/alice/bc4/boards", sess, map[string]any{"name": "B"}, &bout)
	bidF, _ := bout["ID"].(float64)
	if bidF == 0 {
		bidF, _ = bout["id"].(float64)
	}
	bid := strconv.FormatInt(int64(bidF), 10)
	status, _ := th.req("DELETE",
		"/api/repos/alice/bc4/boards/"+bid+"/columns/99999", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("delete unknown column: %d", status)
	}
}

// ---------------- Cards ----------------

func TestPlaceCard_MissingFields400(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "bc5", "is_private": false,
	}, nil)
	var bout map[string]any
	th.reqJSON("POST", "/api/repos/alice/bc5/boards", sess, map[string]any{"name": "B"}, &bout)
	bidF, _ := bout["ID"].(float64)
	if bidF == 0 {
		bidF, _ = bout["id"].(float64)
	}
	bid := strconv.FormatInt(int64(bidF), 10)
	status, _ := th.req("POST", "/api/repos/alice/bc5/boards/"+bid+"/cards", sess, map[string]any{
		"column_id": 0, "issue_id": 0,
	})
	if status != http.StatusBadRequest {
		t.Errorf("missing fields: %d", status)
	}
}

func TestPlaceCard_BadJSON(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "bc6", "is_private": false,
	}, nil)
	var bout map[string]any
	th.reqJSON("POST", "/api/repos/alice/bc6/boards", sess, map[string]any{"name": "B"}, &bout)
	bidF, _ := bout["ID"].(float64)
	if bidF == 0 {
		bidF, _ = bout["id"].(float64)
	}
	bid := strconv.FormatInt(int64(bidF), 10)
	status, _ := th.req("POST", "/api/repos/alice/bc6/boards/"+bid+"/cards", sess, "garbage")
	if status != http.StatusBadRequest {
		t.Errorf("bad json: %d", status)
	}
}

func TestRemoveCard_UnknownID404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "bc7", "is_private": false,
	}, nil)
	var bout map[string]any
	th.reqJSON("POST", "/api/repos/alice/bc7/boards", sess, map[string]any{"name": "B"}, &bout)
	bidF, _ := bout["ID"].(float64)
	if bidF == 0 {
		bidF, _ = bout["id"].(float64)
	}
	bid := strconv.FormatInt(int64(bidF), 10)
	status, _ := th.req("DELETE",
		"/api/repos/alice/bc7/boards/"+bid+"/cards/99999", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("remove unknown card: %d", status)
	}
}

func TestRemoveCard_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("DELETE",
		"/api/repos/alice/x/boards/1/cards/1", nil, nil)
	if status == http.StatusNoContent {
		t.Errorf("anon remove card: %d", status)
	}
}
