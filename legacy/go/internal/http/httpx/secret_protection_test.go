package httpx

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/secretscan"
)

func TestSecretScannerWaitsForCapacity(t *testing.T) {
	release := occupySecretScanSlots(t)
	ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
	defer cancel()
	done := make(chan error, 1)
	go func() {
		_, err := boundedSecretScan(ctx, func(context.Context) (secretscan.Result, error) {
			return secretscan.Result{Complete: true}, nil
		})
		done <- err
	}()
	select {
	case err := <-done:
		t.Fatalf("scan finished while all slots were occupied: %v", err)
	case <-time.After(30 * time.Millisecond):
	}
	release()
	select {
	case err := <-done:
		if err != nil {
			t.Fatalf("scan failed after a slot became available: %v", err)
		}
	case <-ctx.Done():
		t.Fatal("scan did not resume")
	}
}

func TestSecretScannerStopsWaitingOnCancellation(t *testing.T) {
	occupySecretScanSlots(t)
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Millisecond)
	defer cancel()
	_, err := boundedSecretScan(ctx, func(context.Context) (secretscan.Result, error) {
		t.Error("scan started while all slots were occupied")
		return secretscan.Result{}, nil
	})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("scan returned %v, want DeadlineExceeded", err)
	}
}

func TestSecretScannerRejectsWhenWaitQueueIsFull(t *testing.T) {
	occupySecretScanSlots(t)
	for range cap(secretScanWaiters) {
		secretScanWaiters <- struct{}{}
	}
	t.Cleanup(func() {
		for range cap(secretScanWaiters) {
			<-secretScanWaiters
		}
	})
	_, err := boundedSecretScan(t.Context(), func(context.Context) (secretscan.Result, error) {
		t.Error("scan started while all slots and wait positions were occupied")
		return secretscan.Result{}, nil
	})
	if !errors.Is(err, ErrSecretScanUnavailable) {
		t.Fatalf("scan returned %v, want ErrSecretScanUnavailable", err)
	}
}

func occupySecretScanSlots(t *testing.T) func() {
	t.Helper()
	for range cap(secretScanSlots) {
		secretScanSlots <- struct{}{}
	}
	held := cap(secretScanSlots)
	release := func() {
		<-secretScanSlots
		held--
	}
	t.Cleanup(func() {
		for held > 0 {
			release()
		}
	})
	return release
}
