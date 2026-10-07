// Command forge is the user-facing CLI for forged. Thin wrapper around the
// REST API + git: persists a per-host token in ~/.config/forge/config.json
// and exposes the day-to-day commands (clone, pr, ci status, repo, import-org)
// so power users don't have to curl + jq the API for routine work.
//
// Build:   cd backend && go build -o ../forge ./cmd/forge
// Install: go install github.com/fengwenxuan/forged/cmd/forge@latest
package main

import (
	"fmt"
	"os"
)

const usage = `forge — the forged code-platform CLI

USAGE
  forge <command> [args]

COMMANDS
  auth login [--host URL]       store a token for a forged host
  auth logout [--host URL]      forget the token for a host
  auth whoami                   print the username for the active host

  repo create <name> [--private] [--description S] [--owner ORG]
  repo list [--owner USER_OR_ORG]
  repo clone <owner>/<repo>     clone with credentials from the active host

  pr list <owner>/<repo> [--state open|closed|merged]
  pr view <owner>/<repo> <number>
  pr create <owner>/<repo> --title T [--head H] [--base B] [--body BODY]
  pr merge <owner>/<repo> <number> [--style ff|squash|rebase]

  ci status <owner>/<repo> [--ref REF]
  ci jobs <owner>/<repo> <pipeline-id>

  import-org <github-org> [--token TOK] [--target-namespace NS]
                          [--include-private] [--include-forks]
                          [--include-archived] [--name-prefix P]
                          [--dry-run]

  version                       print the CLI version

CONFIGURATION
  Config file: ~/.config/forge/config.json (overridable via FORGE_CONFIG).
  Active host: from --host on each command, else the first host in config,
  else $FORGE_HOST.
`

// version is overridden at build time:
//
//	go build -ldflags '-X main.version=v0.1.0' ./cmd/forge
var version = "dev"

func main() {
	if len(os.Args) < 2 {
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	switch os.Args[1] {
	case "help", "-h", "--help":
		fmt.Print(usage)
	case "version", "--version":
		fmt.Println("forge", version)
	case "auth":
		cmdAuth(os.Args[2:])
	case "repo":
		cmdRepo(os.Args[2:])
	case "pr":
		cmdPR(os.Args[2:])
	case "ci":
		cmdCI(os.Args[2:])
	case "import-org":
		cmdImportOrg(os.Args[2:])
	default:
		fmt.Fprintf(os.Stderr, "unknown command: %s\n\n%s", os.Args[1], usage)
		os.Exit(2)
	}
}

// die prints msg to stderr and exits 1. Used for all user-facing errors —
// we never panic on a fixable mistake (bad flag, missing arg, bad URL).
func die(format string, args ...any) {
	fmt.Fprintf(os.Stderr, "forge: "+format+"\n", args...)
	os.Exit(1)
}
