package http

import (
	"net/http"
	"net/http/httptest"
	"testing"

	chimw "github.com/go-chi/chi/v5/middleware"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

func TestProxyHeadersUseConfiguredNetworkPeers(t *testing.T) {
	for _, tc := range []struct {
		name, peer, wantIP string
		wantForwarded      bool
	}{
		{"direct IPv6", "[2001:db8::5]:8765", "2001:db8::5", false},
		{"trusted peer and intermediate proxy", "192.0.2.4:8765", "203.0.113.7", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			h := http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
				if got := httpx.ClientIP(r); got != tc.wantIP {
					t.Errorf("client IP = %q, want %q", got, tc.wantIP)
				}
				if r.RemoteAddr != tc.peer {
					t.Errorf("physical peer = %q, want %q", r.RemoteAddr, tc.peer)
				}
				if got := auth.IsHTTPSRequest(r); got != tc.wantForwarded {
					t.Errorf("forwarded TLS = %t, want %t", got, tc.wantForwarded)
				}
				if got := r.Header.Get("X-Forwarded-Host") != ""; got != tc.wantForwarded {
					t.Errorf("forwarded host retained = %t, want %t", got, tc.wantForwarded)
				}
			})
			req := httptest.NewRequest(http.MethodGet, "/", nil)
			req.RemoteAddr = tc.peer
			req.Header.Set("X-Forwarded-For", "203.0.113.7, 192.0.2.3")
			req.Header.Set("X-Forwarded-Proto", "https")
			req.Header.Set("X-Forwarded-Host", "forge.example.test")
			chimw.ClientIPFromRemoteAddr(proxyHeaders([]string{"192.0.2.0/24"})(h)).ServeHTTP(httptest.NewRecorder(), req)
		})
	}
}
