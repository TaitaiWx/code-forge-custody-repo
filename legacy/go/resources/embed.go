// Package resources exposes shared build assets to the Go compatibility binaries.
package resources

import "embed"

//go:embed migrations/*.sql migrations/postgres/*.sql
var Migrations embed.FS

//go:embed api/openapi.json
var OpenAPI string

//go:embed api/swagger.html
var SwaggerUI string

//go:embed systemd/forged.service
var SystemdUnit string
