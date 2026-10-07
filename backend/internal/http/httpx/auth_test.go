package httpx

import (
	"net/http/httptest"
	"testing"
)

// Regression test for the Phase-7 customer-blocking bug:
// handleListReviews dereferenced auth.FromContext(r.Context()).ID without
// a nil guard. Anonymous callers hit it, the goroutine panicked, the
// recover middleware caught the panic but no response had been written,
// and curl reported "Empty reply from server".
//
// The fix was a `uidFromAuth(r)` helper that returns (0, false) when u is
// nil. This test pins that contract: calling uidFromAuth on a request with
// no authenticated user MUST return (0, false) instead of panicking.

func TestUIDFromAuth_NilUserReturnsZero(t *testing.T) {
	t.Parallel()
	r := httptest.NewRequest("GET", "/anything", nil)
	uid, isAdmin := UIDFromAuth(r)
	if uid != 0 {
		t.Errorf("uid = %d, want 0 (no auth context attached)", uid)
	}
	if isAdmin {
		t.Errorf("isAdmin = true, want false")
	}
}
