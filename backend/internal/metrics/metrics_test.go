package metrics

import (
	"testing"
	"time"
)

func TestBackupSucceededKeepsNewest(t *testing.T) {
	now := time.Now()
	BackupSucceeded(now)
	BackupSucceeded(now.Add(-time.Hour)) // older: must not regress the gauge
	if got := LastBackupUnix(); got != now.Unix() {
		t.Fatalf("LastBackupUnix = %d, want %d", got, now.Unix())
	}
}

func TestCounters(t *testing.T) {
	m0, l0 := BackupMirrorFailedTotal(), LoginFailedTotal()
	BackupMirrorFailed()
	LoginFailed()
	LoginFailed()
	if BackupMirrorFailedTotal() != m0+1 || LoginFailedTotal() != l0+2 {
		t.Fatalf("counters: mirror=%d login=%d", BackupMirrorFailedTotal(), LoginFailedTotal())
	}
}
