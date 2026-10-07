package http

import (
	"fmt"
	"net/http"
	"sort"
	"strings"

	"github.com/go-chi/chi/v5"
)

// assertNoDuplicateRoutes walks the chi router tree and reports any
// (method, path) pair that has more than one handler registered.
//
// Why this exists: chi.Mux.handle() silently overwrites a previous handler
// for the same route — last registration wins. That's how a Phase-7
// customer-blocking bug landed: a public read endpoint was registered both
// inside and outside the RequireUser middleware group; the protected
// registration came later and won, so anonymous calls to what looked like a
// public route got 401. The customer left without saying why.
//
// We run this once at handler construction. A failure here panics at boot,
// which is the right blast radius — the entire route table is built before
// any request is served, so a misconfiguration crashes immediately rather
// than after the first user runs into it.
func assertNoDuplicateRoutes(h http.Handler) error {
	r, ok := h.(chi.Routes)
	if !ok {
		return nil
	}
	seen := map[string]int{}
	if err := chi.Walk(r, func(method, route string, _ http.Handler, _ ...func(http.Handler) http.Handler) error {
		key := method + " " + route
		seen[key]++
		return nil
	}); err != nil {
		return err
	}

	var dups []string
	for k, n := range seen {
		if n > 1 {
			dups = append(dups, fmt.Sprintf("  %dx %s", n, k))
		}
	}
	if len(dups) == 0 {
		return nil
	}
	sort.Strings(dups)
	return fmt.Errorf("%d duplicate (method, path) registration(s):\n%s",
		len(dups), strings.Join(dups, "\n"))
}
