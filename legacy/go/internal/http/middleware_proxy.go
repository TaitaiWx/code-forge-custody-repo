package http

import (
	"net/http"
	"net/netip"

	chimw "github.com/go-chi/chi/v5/middleware"
)

// proxyHeaders accepts forwarded metadata only from configured network peers.
// The TCP peer stays in RemoteAddr for callers that need the physical connection.
func proxyHeaders(trustedCIDRs []string) func(http.Handler) http.Handler {
	prefixes := make([]netip.Prefix, len(trustedCIDRs))
	for i, prefix := range trustedCIDRs {
		prefixes[i] = netip.MustParsePrefix(prefix)
	}
	return func(next http.Handler) http.Handler {
		forwarded := chimw.ClientIPFromXFF(trustedCIDRs...)(next)
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			peer := chimw.GetClientIPAddr(r.Context())
			for _, prefix := range prefixes {
				if prefix.Contains(peer.WithZone("")) {
					forwarded.ServeHTTP(w, r)
					return
				}
			}
			r.Header.Del("X-Forwarded-For")
			r.Header.Del("X-Forwarded-Host")
			r.Header.Del("X-Forwarded-Proto")
			next.ServeHTTP(w, r)
		})
	}
}
