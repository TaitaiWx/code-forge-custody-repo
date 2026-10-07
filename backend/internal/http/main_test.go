package http

import (
	"os"
	"testing"
)

func TestMain(m *testing.M) {
	// Harness tests fire many requests from one loopback IP; rate limiting
	// would turn real failures into 429 noise. Set once for the whole
	// package (rather than t.Setenv per harness) so tests can run with
	// t.Parallel. Password hashing is switched to test parameters by the
	// storetest import.
	_ = os.Setenv("FORGED_DISABLE_RATE_LIMIT", "1")
	os.Exit(m.Run())
}
