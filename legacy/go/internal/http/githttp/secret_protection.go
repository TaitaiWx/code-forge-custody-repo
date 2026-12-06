package githttp

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/secretscan"
)

func (h *Handler) ScanPush(w http.ResponseWriter, r *http.Request) {
	if h.InternalToken == "" || r.Header.Get("X-Forged-Internal-Token") != h.InternalToken {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	repoID, err := strconv.ParseInt(r.Header.Get("X-Forged-Repo-ID"), 10, 64)
	if err != nil || repoID <= 0 {
		http.Error(w, "invalid repository", http.StatusBadRequest)
		return
	}
	repo, err := h.Store.GetRepoByID(r.Context(), repoID)
	if err != nil {
		http.Error(w, "repository unavailable", http.StatusServiceUnavailable)
		return
	}
	tips, err := secretScanTips(http.MaxBytesReader(w, r.Body, 512<<10))
	if err != nil {
		http.Error(w, "invalid or oversized Git update list", http.StatusBadRequest)
		return
	}
	msg, err := h.ScanSecretPush(r.Context(), repoID, h.Git.Path(repo.OwnerUsername, repo.Name),
		r.Header.Get("X-Forged-Pusher"), "push", r.Header.Get("X-Forged-Git-Quarantine"), tips)
	switch {
	case errors.Is(err, httpx.ErrPushSecretDetected):
		http.Error(w, err.Error(), http.StatusUnprocessableEntity)
	case err != nil:
		http.Error(w, "Forge secret protection: scan incomplete", http.StatusServiceUnavailable)
	case msg != "":
		_, _ = fmt.Fprintln(w, msg)
	default:
		w.WriteHeader(http.StatusNoContent)
	}
}

func secretScanTips(body io.Reader) ([]string, error) {
	tips := []string{}
	seen := map[string]bool{}
	scanner := bufio.NewScanner(body)
	for scanner.Scan() {
		fields := strings.SplitN(scanner.Text(), " ", 3)
		if len(fields) != 3 || !secretscan.ObjectID(fields[0]) || !secretscan.ObjectID(fields[1]) {
			return nil, errors.New("invalid Git update")
		}
		oid := fields[1]
		if strings.Trim(oid, "0") == "" || seen[oid] {
			continue
		}
		seen[oid] = true
		tips = append(tips, oid)
	}
	return tips, scanner.Err()
}
