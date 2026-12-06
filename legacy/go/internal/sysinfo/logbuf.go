package sysinfo

import (
	"context"
	"fmt"
	"log/slog"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

type LogLine struct {
	Seq   uint64    `json:"seq"`
	Time  time.Time `json:"time"`
	Level string    `json:"level"`
	Msg   string    `json:"msg"`
	Attrs string    `json:"attrs,omitempty"`
}

// LogBuffer is a fixed-size ring of recent log lines with concurrent access.
// Used by the admin "system → logs" panel.
type LogBuffer struct {
	mu    sync.Mutex
	cap   int
	items []LogLine
	head  int // next write index
	count int // items currently stored
	seq   atomic.Uint64
}

func NewLogBuffer(capacity int) *LogBuffer {
	if capacity <= 0 {
		capacity = 500
	}
	return &LogBuffer{cap: capacity, items: make([]LogLine, capacity)}
}

func (b *LogBuffer) Append(l LogLine) {
	b.mu.Lock()
	b.items[b.head] = l
	b.head = (b.head + 1) % b.cap
	if b.count < b.cap {
		b.count++
	}
	b.mu.Unlock()
}

// Tail returns up to n newest entries, oldest-first.
func (b *LogBuffer) Tail(n int) []LogLine {
	b.mu.Lock()
	defer b.mu.Unlock()
	if n <= 0 || n > b.count {
		n = b.count
	}
	out := make([]LogLine, 0, n)
	start := (b.head - n + b.cap) % b.cap
	for i := 0; i < n; i++ {
		out = append(out, b.items[(start+i)%b.cap])
	}
	return out
}

// Since returns entries with Seq strictly greater than `since`, oldest-first.
// Used by the streaming endpoint to feed only new lines.
func (b *LogBuffer) Since(since uint64) []LogLine {
	b.mu.Lock()
	defer b.mu.Unlock()
	out := make([]LogLine, 0, b.count)
	for i := 0; i < b.count; i++ {
		idx := (b.head - b.count + i + b.cap) % b.cap
		if b.items[idx].Seq > since {
			out = append(out, b.items[idx])
		}
	}
	return out
}

// CaptureHandler is a slog.Handler that wraps another handler and copies
// every record into a LogBuffer. Use it as the program's root handler.
type CaptureHandler struct {
	inner slog.Handler
	buf   *LogBuffer
}

func NewCaptureHandler(inner slog.Handler, buf *LogBuffer) *CaptureHandler {
	return &CaptureHandler{inner: inner, buf: buf}
}

func (h *CaptureHandler) Enabled(ctx context.Context, l slog.Level) bool {
	return h.inner.Enabled(ctx, l)
}

func (h *CaptureHandler) Handle(ctx context.Context, r slog.Record) error {
	if h.buf != nil {
		var attrs strings.Builder
		first := true
		r.Attrs(func(a slog.Attr) bool {
			if !first {
				attrs.WriteByte(' ')
			}
			first = false
			fmt.Fprintf(&attrs, "%s=%v", a.Key, a.Value.Any())
			return true
		})
		h.buf.Append(LogLine{
			Seq:   h.buf.seq.Add(1),
			Time:  r.Time,
			Level: r.Level.String(),
			Msg:   r.Message,
			Attrs: attrs.String(),
		})
	}
	return h.inner.Handle(ctx, r)
}

func (h *CaptureHandler) WithAttrs(attrs []slog.Attr) slog.Handler {
	return &CaptureHandler{inner: h.inner.WithAttrs(attrs), buf: h.buf}
}

func (h *CaptureHandler) WithGroup(name string) slog.Handler {
	return &CaptureHandler{inner: h.inner.WithGroup(name), buf: h.buf}
}
