package org

import (
	"context"
	"encoding/csv"
	"errors"
	"net/http"
	"strconv"
	"time"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) GetUsageHistory(w http.ResponseWriter, r *http.Request) {
	org, ok := h.loadOrgForAdmin(w, r)
	if !ok {
		return
	}
	if org.ParentID != nil {
		httpx.WriteError(w, http.StatusNotFound, "usage history is available on the top-level organization")
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	q := r.URL.Query()
	format := q.Get("format")
	if format != "" && format != "json" && format != "csv" {
		httpx.WriteError(w, http.StatusBadRequest, "format must be json or csv")
		return
	}
	tomorrow := time.Now().UTC().Truncate(24*time.Hour).AddDate(0, 0, 1)
	until, err := usageDate(q.Get("until"), tomorrow)
	if err != nil || until.After(tomorrow) {
		httpx.WriteError(w, http.StatusBadRequest, "until must be a UTC date at or before tomorrow")
		return
	}
	from, err := usageDate(q.Get("from"), until.AddDate(0, 0, -30))
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "from must be a UTC date in YYYY-MM-DD format")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 10*time.Second)
	defer cancel()
	report, err := h.Store.GetOrganizationUsageHistory(ctx, org.ID, from, until)
	switch {
	case errors.Is(err, store.ErrInvalidUsageRange):
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
	case errors.Is(err, store.ErrNotFound):
		httpx.WriteError(w, http.StatusNotFound, "organization not found")
	case err != nil:
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read organization usage history")
	case format == "csv":
		writeUsageCSV(w, report)
	default:
		httpx.WriteJSON(w, http.StatusOK, report)
	}
}

func usageDate(value string, fallback time.Time) (time.Time, error) {
	if value == "" {
		return fallback, nil
	}
	return time.Parse(time.DateOnly, value)
}

func writeUsageCSV(w http.ResponseWriter, report store.OrganizationUsageHistory) {
	w.Header().Set("Content-Type", "text/csv; charset=utf-8")
	w.Header().Set("Content-Disposition", `attachment; filename="forged-organization-usage.csv"`)
	cw := csv.NewWriter(w)
	_ = cw.Write([]string{
		"org_id", "date_utc", "storage_observed_at", "used_bytes", "quota_bytes", "git_bytes", "lfs_bytes",
		"release_bytes", "artifact_bytes", "cache_bytes", "package_bytes", "reserved_bytes",
		"ci_attempts_started", "ci_attempts_finished", "ci_interrupted_attempts", "ci_local_run_ms", "ci_runner_run_ms", "tracked_since",
	})
	number := func(value int64) string { return strconv.FormatInt(value, 10) }
	for _, d := range report.Days {
		row := make([]string, 18)
		row[0], row[1], row[17] = number(report.OrganizationID), d.Date, report.TrackedSince.Format(time.RFC3339Nano)
		if s := d.Storage; s != nil {
			copy(row[2:], []string{s.ObservedAt.Format(time.RFC3339Nano), number(s.UsedBytes), number(s.QuotaBytes),
				number(s.GitBytes), number(s.LFSBytes), number(s.ReleaseBytes), number(s.ArtifactBytes),
				number(s.CacheBytes), number(s.PackageBytes), number(s.ReservedBytes)})
		}
		if ci := d.CI; ci != nil {
			copy(row[12:], []string{number(ci.AttemptsStarted), number(ci.AttemptsFinished), number(ci.Interrupted),
				number(ci.LocalRunMillis), number(ci.RunnerRunMillis)})
		}
		if err := cw.Write(row); err != nil {
			return
		}
	}
	cw.Flush()
}
