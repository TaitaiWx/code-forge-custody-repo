package store

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
)

type pushEventContextKey struct{}

// WithPushEvent scopes database effects to a replayable Git ref update.
// Ordinary manual and scheduled operations leave their event key NULL.
func WithPushEvent(ctx context.Context, event, scope string) context.Context {
	return context.WithValue(ctx, pushEventContextKey{}, event+"\x00"+scope)
}

// WithPushEventScope distinguishes effects such as runs for different PR targets.
func WithPushEventScope(ctx context.Context, scope string) context.Context {
	event, ok := ctx.Value(pushEventContextKey{}).(string)
	if !ok {
		return ctx
	}
	return WithPushEvent(ctx, event, scope)
}

func pushEventKey(ctx context.Context, scope string) any {
	event, ok := ctx.Value(pushEventContextKey{}).(string)
	if !ok {
		return nil
	}
	key := sha256.Sum256([]byte(event + "\x00" + scope))
	return hex.EncodeToString(key[:])
}
