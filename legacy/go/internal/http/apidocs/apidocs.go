// Package apidocs serves the hand-maintained OpenAPI document and a Swagger
// UI page that renders it. Both are public (no auth) for tooling.
package apidocs

import (
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/resources"
)

var openAPISpec = resources.OpenAPI

// Spec serves the OpenAPI document.
func Spec(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Write([]byte(strings.TrimSuffix(openAPISpec, "\n")))
}

// UI serves a Swagger UI page pointed at /api/openapi.json.
func UI(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Write([]byte(strings.TrimSuffix(resources.SwaggerUI, "\n")))
}
