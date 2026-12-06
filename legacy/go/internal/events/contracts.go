package events

import "context"

// Sink is the minimal "fire-an-event" contract. http handlers depend on
// this instead of *Emitter so they can be unit-tested with a recording
// fake — and so a future change to Emitter (different transport, fan-out
// to multiple sinks, in-process pub/sub for AI features) doesn't ripple
// through every handler.
//
// *Emitter satisfies Sink. The compile-time check below catches drift.
//
// Design note: Emit is intentionally fire-and-forget. The Emitter
// implementation queues the delivery and runs it asynchronously; callers
// never wait. This matches how every handler currently uses it
// (`go h.events.Emit(...)` — the goroutine wrapper becomes unnecessary
// once callers depend on Sink, but we keep the goroutines for now to
// preserve exact production behavior).
type Sink interface {
	Emit(ctx context.Context, repoID int64, event string, payload any)
}

// Compile-time assertion: *Emitter satisfies Sink.
var _ Sink = (*Emitter)(nil)
