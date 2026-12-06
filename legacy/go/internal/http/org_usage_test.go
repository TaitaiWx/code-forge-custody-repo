package http

import (
	"encoding/csv"
	"encoding/json"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"
)

func TestOrganizationUsageHistoryAccessAndCSV(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	ctx := t.Context()
	const password = "forgedtest1234"
	ownerID := h.createUser("usage-owner", password, false)
	memberID := h.createUser("usage-member", password, false)
	h.createUser("usage-outsider", password, false)
	owner := h.loginAs("usage-owner", password)
	member := h.loginAs("usage-member", password)
	outsider := h.loginAs("usage-outsider", password)
	org, err := h.store.CreateOrg(ctx, "usage-team", "", ownerID)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddOrgMember(ctx, org.ID, memberID, "member"); err != nil {
		t.Fatal(err)
	}
	child, err := h.store.CreateSubgroup(ctx, org.ID, "usage-subgroup", "", ownerID)
	if err != nil {
		t.Fatal(err)
	}
	date := time.Now().UTC().Format(time.DateOnly)
	const usagePath = "/api/orgs/usage-team/usage"
	query := "?from=" + date
	for _, sess := range []*session{member, outsider} {
		if status, body := h.req(http.MethodGet, usagePath+query, sess, nil); status != http.StatusForbidden {
			t.Errorf("non-admin usage = %d %s", status, body)
		}
	}
	if status, body := h.req(http.MethodGet, "/api/orgs/"+child.Name+"/usage"+query, owner, nil); status != 404 {
		t.Errorf("subgroup usage = %d %s", status, body)
	}
	for _, q := range []string{"?from=2020-02-30", "?from=2020-01-01&until=2022-01-01", "?format=invalid"} {
		if status, body := h.req(http.MethodGet, usagePath+q, owner, nil); status != http.StatusBadRequest {
			t.Errorf("invalid query %q = %d %s", q, status, body)
		}
	}
	status, body := h.req(http.MethodGet, usagePath+query, owner, nil)
	var payload struct {
		OrgID int64 `json:"org_id"`
		Days  []struct {
			Date    string          `json:"date"`
			Storage json.RawMessage `json:"storage"`
		} `json:"days"`
	}
	if err := json.Unmarshal(body, &payload); status != 200 || err != nil || payload.OrgID != org.ID ||
		len(payload.Days) != 1 || payload.Days[0].Date != date || string(payload.Days[0].Storage) != "null" {
		t.Fatalf("usage with missing sample = %d %s (%v)", status, body, err)
	}
	status, body = h.req(http.MethodGet, usagePath+query+"&format=csv", owner, nil)
	rows, err := csv.NewReader(strings.NewReader(string(body))).ReadAll()
	if status != 200 || err != nil || len(rows) != 2 || rows[0][0] != "org_id" || rows[1][1] != date || rows[1][2] != "" {
		t.Fatalf("usage CSV = %d %s (%v)", status, body, err)
	}
}
