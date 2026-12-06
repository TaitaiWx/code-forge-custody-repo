package httpx

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"time"

	"github.com/fengwenxuan/forged/internal/secretscan"
	"github.com/fengwenxuan/forged/internal/store"
)

const SecretScanAuditAction = "repo.secret_scan"

var (
	ErrPushSecretDetected    = errors.New("secret push protection blocked the change")
	ErrSecretScanUnavailable = errors.New("secret push protection could not finish scanning")
	secretScanSlots          = make(chan struct{}, 4)
	secretScanWaiters        = make(chan struct{}, 8)
)

type SecretScanDetail struct {
	Outcome string `json:"outcome"`
	Origin  string `json:"origin"`
	Reason  string `json:"reason,omitempty"`
	secretscan.Result
	FindingCount int64 `json:"finding_count,omitempty"`
}

func (h *Server) ScanSecretPush(ctx context.Context, repoID int64, path, pusher, origin, quarantine string, tips []string) (string, error) {
	if len(tips) == 0 {
		return "", nil
	}
	return h.scanForRepo(ctx, repoID, pusher, origin, func(ctx context.Context) (secretscan.Result, error) {
		return secretscan.CheckPush(ctx, path, quarantine, tips)
	})
}

func (h *Server) CheckForkSecretContent(ctx context.Context, repoID int64, pusher, destination, source, tip string) error {
	_, err := h.scanForRepo(ctx, repoID, pusher, "fork", func(ctx context.Context) (secretscan.Result, error) {
		return secretscan.CheckFork(ctx, destination, source, tip)
	})
	return err
}

func (h *Server) scanForRepo(ctx context.Context, repoID int64, pusher, origin string,
	scan func(context.Context) (secretscan.Result, error)) (string, error) {
	mode, err := h.Store.RepoSecretProtection(ctx, repoID)
	if err != nil {
		return "", ErrSecretScanUnavailable
	}
	if mode == store.SecretProtectionDisabled {
		return "", nil
	}
	result, err := boundedSecretScan(ctx, scan)
	return h.handleSecretPushResult(ctx, repoID, pusher, origin, mode, result, err)
}

// CheckWebSecretContent rejects matching text before it is staged in the
// object database. The publisher subsequently scans the resulting Git objects.
func (h *Server) CheckWebSecretContent(ctx context.Context, repoID int64, pusher, content, message string) error {
	mode, err := h.Store.RepoSecretProtection(ctx, repoID)
	if err != nil {
		return ErrSecretScanUnavailable
	}
	if mode == store.SecretProtectionDisabled || (mode == store.SecretProtectionMonitor && h.PushJournal != nil) {
		return nil
	}
	scan, err := secretscan.CheckTexts(content, message)
	_, err = h.handleSecretPushResult(ctx, repoID, pusher, "web", mode, scan, err)
	return err
}

func (h *Server) ScanSecretHistory(ctx context.Context, repo *store.Repo, actor string) (secretscan.Result, error) {
	scan, err := boundedSecretScan(ctx, func(ctx context.Context) (secretscan.Result, error) {
		return secretscan.CheckHistory(ctx, h.Git.Path(repo.OwnerUsername, repo.Name))
	})
	h.recordSecretScan(ctx, repo.ID, actor, SecretScanDetail{
		Result: scan, Origin: "history", Outcome: "scanned", Reason: scanReason(err),
	})
	return scan, err
}

func (h *Server) AuditSecretHistory(ctx context.Context, scan store.SecretHistoryScan, findings []secretscan.Finding) {
	var actor string
	if user, err := h.Store.GetActiveUserByID(ctx, scan.ActorID); err == nil {
		actor = user.Username
	}
	h.recordSecretScan(ctx, scan.RepoID, actor, SecretScanDetail{
		Origin: "history", Outcome: "scanned", Reason: scan.Reason, FindingCount: scan.FindingCount,
		Result: secretscan.Result{Complete: scan.Status == "complete", Findings: findings},
	})
}

func boundedSecretScan(ctx context.Context, scan func(context.Context) (secretscan.Result, error)) (secretscan.Result, error) {
	ctx, cancel := context.WithTimeout(ctx, 12*time.Second)
	defer cancel()
	if err := acquireSecretScanSlot(ctx); err != nil {
		return secretscan.Result{}, err
	}
	defer func() { <-secretScanSlots }()
	if err := ctx.Err(); err != nil {
		return secretscan.Result{}, err
	}
	result, err := scan(ctx)
	if err != nil && ctx.Err() != nil {
		err = ctx.Err()
	}
	return result, err
}

func acquireSecretScanSlot(ctx context.Context) error {
	select {
	case secretScanSlots <- struct{}{}:
		return nil
	default:
	}
	// Keep burst traffic from immediately failing protected pushes, while
	// bounding the requests and quarantined Git objects waiting per process.
	select {
	case secretScanWaiters <- struct{}{}:
		defer func() { <-secretScanWaiters }()
	default:
		return ErrSecretScanUnavailable
	}
	wait, cancel := context.WithTimeout(ctx, 2*time.Second)
	defer cancel()
	select {
	case secretScanSlots <- struct{}{}:
		return nil
	case <-wait.Done():
		if err := ctx.Err(); err != nil {
			return err
		}
		return ErrSecretScanUnavailable
	}
}

func (h *Server) handleSecretPushResult(ctx context.Context, repoID int64, pusher, origin string,
	mode store.SecretProtectionMode, result secretscan.Result, scanErr error) (string, error) {
	if scanErr == nil && len(result.Findings) == 0 {
		return "", nil
	}
	outcome := "reported"
	if mode == store.SecretProtectionBlock {
		outcome = "blocked"
	}
	h.recordSecretScan(ctx, repoID, pusher, SecretScanDetail{
		Result: result, Origin: origin, Outcome: outcome, Reason: scanReason(scanErr),
	})
	if len(result.Findings) == 0 {
		if mode == store.SecretProtectionBlock {
			return "", ErrSecretScanUnavailable
		}
		return "Forge secret protection: scan incomplete", nil
	}
	match := result.Findings[0]
	message := fmt.Sprintf("%s in %s at line %d", match.Rule, match.Kind, match.Line)
	if match.Object != "" {
		message += " (object " + match.Object + ")"
	}
	if mode == store.SecretProtectionBlock {
		return "", fmt.Errorf("%w: %s", ErrPushSecretDetected, message)
	}
	return "Forge secret protection: " + message, nil
}

func scanReason(err error) string {
	switch {
	case err == nil:
		return ""
	case errors.Is(err, secretscan.ErrLimit):
		return "scan_limit"
	case errors.Is(err, context.DeadlineExceeded):
		return "timeout"
	default:
		return "unavailable"
	}
}

func (h *Server) recordSecretScan(ctx context.Context, repoID int64, pusher string, detail SecretScanDetail) {
	payload, err := json.Marshal(detail)
	if err != nil {
		return
	}
	event := store.AuditEvent{TS: time.Now().UTC(), Action: SecretScanAuditAction,
		TargetType: "repo", TargetID: repoID, Detail: string(payload)}
	if repo, err := h.Store.GetRepoByID(ctx, repoID); err == nil {
		event.TargetName = repo.OwnerUsername + "/" + repo.Name
	}
	if actor, err := h.Store.GetUserByUsername(ctx, pusher); err == nil {
		event.ActorID, event.ActorName = actor.ID, actor.Username
	}
	h.recordAudit(ctx, event)
}

func WriteSecretProtectionError(w http.ResponseWriter, err error) bool {
	switch {
	case errors.Is(err, ErrPushSecretDetected):
		WriteError(w, http.StatusUnprocessableEntity, err.Error())
	case errors.Is(err, ErrSecretScanUnavailable):
		WriteError(w, http.StatusServiceUnavailable, err.Error())
	default:
		return false
	}
	return true
}
