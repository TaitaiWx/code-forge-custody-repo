// Package metrics holds process-wide counters and gauges for events that
// happen outside the HTTP layer (backup scheduler, storage worker, login
// flow). Producers call the small hook functions below; the /metrics handler
// in internal/http reads them. No dependencies, safe for concurrent use.
package metrics

import (
	"sync/atomic"
	"time"
)

var (
	lastBackupUnix     atomic.Int64
	backupMirrorFailed atomic.Uint64
	loginFailed        atomic.Uint64
)

// BackupSucceeded records that a backup archive was written at t.
// Keeps the newest timestamp if calls race.
func BackupSucceeded(t time.Time) {
	ts := t.Unix()
	for {
		cur := lastBackupUnix.Load()
		if ts <= cur || lastBackupUnix.CompareAndSwap(cur, ts) {
			return
		}
	}
}

// LastBackupUnix returns the unix time of the newest backup recorded via
// BackupSucceeded in this process, or 0 if none.
func LastBackupUnix() int64 { return lastBackupUnix.Load() }

// BackupMirrorFailed counts one failed off-site mirror upload.
func BackupMirrorFailed() { backupMirrorFailed.Add(1) }

// BackupMirrorFailedTotal returns the number of failed mirror uploads.
func BackupMirrorFailedTotal() uint64 { return backupMirrorFailed.Load() }

// LoginFailed counts one rejected interactive login attempt.
func LoginFailed() { loginFailed.Add(1) }

// LoginFailedTotal returns the number of rejected login attempts.
func LoginFailedTotal() uint64 { return loginFailed.Load() }
