// Package apidocs serves the hand-maintained OpenAPI document and a Swagger
// UI page that renders it. Both are public (no auth) for tooling.
package apidocs

import (
	_ "embed"
	"net/http"
	"strings"
)

// openAPISpec is the OpenAPI 3 document served at /api/openapi.json. Keep it
// valid JSON; openapi_test.go checks it parses and covers the AI endpoints.
//
//go:embed openapi.json
var openAPISpec string

//go:embed swagger.html
var swaggerUIHTML string

// Spec serves the OpenAPI document.
func Spec(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Write([]byte(strings.TrimSuffix(openAPISpec, "\n")))
}

// UI serves a Swagger UI page pointed at /api/openapi.json.
func UI(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Write([]byte(strings.TrimSuffix(swaggerUIHTML, "\n")))
}
