// Package version exposes the build-time version string so every
// component (HTTP /api/health, /metrics, CLI `forged version`) reports
// the same value.
package version

// Version is overridden at build time via:
//
//	go build -ldflags '-X github.com/fengwenxuan/forged/internal/version.Version=v1.2.3'
//
// Defaults to "dev" so unreleased binaries are obvious.
var Version = "dev"
