// Package auditsink fans out audit events to configured downstream sinks
// (file rotation, syslog UDP, webhook). Any sink failure is logged but never
// blocks the audited action — sinks are best-effort for SIEM/compliance.
package auditsink

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

// Emitter holds a buffered channel + a worker goroutine. Calling Emit() never
// blocks longer than the channel send (drops if backed up; logs at WARN).
type Emitter struct {
	st    *store.Store
	queue chan store.AuditEvent
	stop  chan struct{}
	wg    sync.WaitGroup

	// File sink rotation state.
	rotateMu sync.Mutex
}

func New(st *store.Store) *Emitter {
	return &Emitter{
		st:    st,
		queue: make(chan store.AuditEvent, 256),
		stop:  make(chan struct{}),
	}
}

func (e *Emitter) Start(ctx context.Context) {
	e.wg.Add(1)
	go e.run(ctx)
	slog.Info("audit sink emitter started")
}

func (e *Emitter) Stop() {
	close(e.stop)
	e.wg.Wait()
}

// Emit hands an event off to the worker. Non-blocking. Caller still does
// store.RecordAudit independently — this just streams to sinks.
func (e *Emitter) Emit(ev store.AuditEvent) {
	select {
	case e.queue <- ev:
	default:
		slog.Warn("audit emitter: queue full, dropping event", "action", ev.Action)
	}
}

func (e *Emitter) run(ctx context.Context) {
	defer e.wg.Done()
	for {
		select {
		case <-ctx.Done():
			return
		case <-e.stop:
			return
		case ev := <-e.queue:
			e.fanOut(ctx, ev)
		}
	}
}

// fanOut: read sinks, dispatch to the matching ones in parallel.
func (e *Emitter) fanOut(ctx context.Context, ev store.AuditEvent) {
	sinks, err := e.st.ListAuditSinks(ctx)
	if err != nil || len(sinks) == 0 {
		return
	}
	// Rust setup can take ownership after this emitter has started. Check
	// the primary after loading sinks so a sink added after setup is skipped.
	if rust, err := e.st.AuditDeliveryUsesRust(ctx); err != nil || rust {
		return
	}
	for _, sink := range sinks {
		if !sink.Enabled {
			continue
		}
		if !store.AuditSinkMatches(sink.Filter, ev.Action) {
			continue
		}
		// Sequential is fine — typical site has 1-3 sinks; parallelism is more
		// risk than upside (a slow webhook would just take 5s either way).
		e.deliver(ctx, sink, ev)
	}
}

// deliver routes one event to one sink based on kind.
func (e *Emitter) deliver(ctx context.Context, sink store.AuditSink, ev store.AuditEvent) {
	body, _ := json.Marshal(ev)
	switch sink.Kind {
	case "file":
		if err := e.writeFile(sink.Target, body); err != nil {
			e.st.MarkAuditSinkErr(ctx, sink.ID, err.Error())
			slog.Warn("audit sink: file write failed", "id", sink.ID, "err", err)
			return
		}
	case "syslog":
		if err := writeSyslog(sink.Target, sink.Secret, ev); err != nil {
			e.st.MarkAuditSinkErr(ctx, sink.ID, err.Error())
			slog.Warn("audit sink: syslog send failed", "id", sink.ID, "err", err)
			return
		}
	case "webhook":
		if err := postWebhook(ctx, sink.Target, sink.Secret, body); err != nil {
			e.st.MarkAuditSinkErr(ctx, sink.ID, err.Error())
			slog.Warn("audit sink: webhook post failed", "id", sink.ID, "err", err)
			return
		}
	default:
		e.st.MarkAuditSinkErr(ctx, sink.ID, "unknown kind: "+sink.Kind)
		return
	}
	e.st.MarkAuditSinkOK(ctx, sink.ID)
}

// =============================================================================
// File sink: append to a path, rotate when > 10 MiB.
// =============================================================================

const fileRotateBytes = 10 * 1024 * 1024

func (e *Emitter) writeFile(path string, body []byte) error {
	e.rotateMu.Lock()
	defer e.rotateMu.Unlock()

	if err := os.MkdirAll(filepath.Dir(path), 0o750); err != nil {
		return err
	}
	if info, err := os.Stat(path); err == nil && info.Size() > fileRotateBytes {
		// Rotate: rename to <path>.<unix-ts>.gz on next write... actually keep
		// simple: just rename to .1, .2, ... up to .5.
		_ = rotateFile(path, 5)
	}
	f, err := os.OpenFile(path, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o640)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = f.Write(append(body, '\n'))
	return err
}

func rotateFile(path string, keep int) error {
	for i := keep - 1; i >= 1; i-- {
		_ = os.Rename(fmt.Sprintf("%s.%d", path, i), fmt.Sprintf("%s.%d", path, i+1))
	}
	return os.Rename(path, path+".1")
}

// =============================================================================
// Syslog sink: BSD-style RFC 3164 over UDP.
// =============================================================================
//
// Target syntax: "udp://host:514" (default port 514). Tag (optional) goes in
// the Secret field — appears in the syslog message as "forged[12345]: ...".

func writeSyslog(target, tag string, ev store.AuditEvent) error {
	target = strings.TrimPrefix(target, "udp://")
	if !strings.Contains(target, ":") {
		target += ":514"
	}
	conn, err := net.DialTimeout("udp", target, 3*time.Second)
	if err != nil {
		return err
	}
	defer conn.Close()
	if tag == "" {
		tag = "forged"
	}
	// Facility 16 (local0) + Severity 6 (info) = priority 134.
	pri := 134
	host, _ := os.Hostname()
	timestamp := ev.TS.Format("Jan _2 15:04:05")
	msg := fmt.Sprintf("<%d>%s %s %s[%d]: action=%s actor=%s target=%s/%d ip=%s detail=%s",
		pri, timestamp, host, tag, os.Getpid(),
		ev.Action, ev.ActorName, ev.TargetType, ev.TargetID, ev.IP, ev.Detail)
	_ = conn.SetWriteDeadline(time.Now().Add(2 * time.Second))
	_, err = conn.Write([]byte(msg))
	return err
}

// =============================================================================
// Webhook sink: POST JSON, optional HMAC-SHA256 in X-Forged-Audit-Signature.
// =============================================================================

func postWebhook(ctx context.Context, url, secret string, body []byte) error {
	rctx, cancel := context.WithTimeout(ctx, 8*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(rctx, "POST", url, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("User-Agent", "forged-audit-emitter")
	if secret != "" {
		mac := hmac.New(sha256.New, []byte(secret))
		_, _ = mac.Write(body)
		req.Header.Set("X-Forged-Audit-Signature", "sha256="+hex.EncodeToString(mac.Sum(nil)))
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 300 {
		var b bytes.Buffer
		_, _ = io.CopyN(&b, resp.Body, 200)
		return fmt.Errorf("HTTP %d: %s", resp.StatusCode, strings.TrimSpace(b.String()))
	}
	return nil
}
