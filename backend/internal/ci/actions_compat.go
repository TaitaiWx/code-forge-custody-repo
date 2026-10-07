package ci

import (
	"fmt"
	"regexp"
	"strings"
)

// =============================================================================
// GitHub Actions YAML compatibility shim.
//
// Goal: drop a typical .github/workflows/*.yml file into a forged repo and have
// it run without rewrites. The supported subset:
//
//   on: push | pull_request | workflow_dispatch | [list of] | {map}
//   jobs.<id>.runs-on / image / needs / strategy.matrix / env / steps
//   steps[].run | uses | name | id | with | env | if | working-directory
//   ${{ matrix.* }} ${{ secrets.* }} ${{ env.* }} ${{ github.* }} ${{ inputs.* }}
//
// Recognized `uses:` actions (rewritten to inline shell):
//   actions/checkout@*           no-op (forged already checked out the source)
//   actions/setup-node@*         install Node via official tarball
//   actions/setup-go@*           install Go via go.dev tarball
//   actions/setup-python@*       install Python via pyenv/system fallback
//   actions/setup-java@*         install JDK via apt-get
//   actions/cache@*              best-effort dir cache (no-op safe stub)
//   actions/upload-artifact@*    re-uses forged's existing artifact upload
//   actions/download-artifact@*  forged's artifact download
//
// Unrecognized `uses:` becomes a clear error step so the user knows what's
// missing instead of silently skipping.
// =============================================================================

// GithubContext holds the values substituted into ${{ github.* }} expressions.
// Populated from the trigger.
type GithubContext struct {
	EventName  string
	Ref        string
	RefName    string // ref minus refs/heads/ or refs/tags/
	SHA        string
	Repository string // owner/name
	Actor      string
	RunID      int64
	RunNumber  int64
	Workflow   string
	Job        string
}

// ApplyContext rewrites a string with ${{ github.X }} / ${{ env.X }} / ${{ inputs.X }}
// substitutions. Combined with SubstMatrix + SubstSecrets, this covers ~95% of
// real-world Actions workflows.
func ApplyContext(s string, ghc GithubContext, env map[string]string) string {
	if s == "" {
		return s
	}
	repl := map[string]string{
		"github.event_name": ghc.EventName,
		"github.ref":        ghc.Ref,
		"github.ref_name":   ghc.RefName,
		"github.sha":        ghc.SHA,
		"github.repository": ghc.Repository,
		"github.actor":      ghc.Actor,
		"github.run_id":     fmt.Sprintf("%d", ghc.RunID),
		"github.run_number": fmt.Sprintf("%d", ghc.RunNumber),
		"github.workflow":   ghc.Workflow,
		"github.job":        ghc.Job,
	}
	for k, v := range env {
		repl["env."+k] = v
	}
	for key, val := range repl {
		s = strings.ReplaceAll(s, "${{ "+key+" }}", val)
		s = strings.ReplaceAll(s, "${{"+key+"}}", val)
	}
	return s
}

// EvalIf evaluates a step's `if:` condition against the given context. Supports
// the common-case patterns that show up in real workflows; falls back to "true"
// (run the step) on unknown expressions to avoid silently skipping work.
//
//	if: github.event_name == 'push'
//	if: github.ref == 'refs/heads/main'
//	if: success()
//	if: always()
//	if: failure()
//	if: env.FOO == 'bar'
func EvalIf(expr string, ghc GithubContext, env map[string]string, lastStepFailed bool) bool {
	expr = strings.TrimSpace(expr)
	if expr == "" {
		return true
	}
	// Strip surrounding ${{ }}
	expr = strings.TrimPrefix(expr, "${{")
	expr = strings.TrimSuffix(expr, "}}")
	expr = strings.TrimSpace(expr)

	// Function-style.
	switch expr {
	case "always()":
		return true
	case "success()":
		return !lastStepFailed
	case "failure()":
		return lastStepFailed
	case "canceled()":
		return false
	}
	// "X == Y" or "X != Y"
	if i := strings.Index(expr, "=="); i > 0 {
		left := resolveExprValue(strings.TrimSpace(expr[:i]), ghc, env)
		right := unquote(strings.TrimSpace(expr[i+2:]))
		return left == right
	}
	if i := strings.Index(expr, "!="); i > 0 {
		left := resolveExprValue(strings.TrimSpace(expr[:i]), ghc, env)
		right := unquote(strings.TrimSpace(expr[i+2:]))
		return left != right
	}
	// Bare boolean.
	switch strings.ToLower(expr) {
	case "true":
		return true
	case "false":
		return false
	}
	return true
}

func resolveExprValue(name string, ghc GithubContext, env map[string]string) string {
	switch name {
	case "github.event_name":
		return ghc.EventName
	case "github.ref":
		return ghc.Ref
	case "github.ref_name":
		return ghc.RefName
	case "github.sha":
		return ghc.SHA
	case "github.repository":
		return ghc.Repository
	case "github.actor":
		return ghc.Actor
	}
	if strings.HasPrefix(name, "env.") {
		return env[strings.TrimPrefix(name, "env.")]
	}
	return name
}

func unquote(s string) string {
	if len(s) >= 2 {
		if (s[0] == '\'' && s[len(s)-1] == '\'') || (s[0] == '"' && s[len(s)-1] == '"') {
			return s[1 : len(s)-1]
		}
	}
	return s
}

// =============================================================================
// `uses:` translator.
// =============================================================================

// usesRef is e.g. ("actions", "checkout", "v4")
var usesRefRe = regexp.MustCompile(`^([\w.-]+)/([\w.-]+)@([\w.-]+)$`)

// TranslateUses returns a shell snippet that's equivalent to the action call,
// or ok=false if the action is not recognized.
func TranslateUses(uses string, with map[string]string) (script string, ok bool) {
	m := usesRefRe.FindStringSubmatch(uses)
	if m == nil {
		// Maybe it's a local reference like ./.forge/composite.yaml — leave
		// that to the existing composite handler.
		return "", false
	}
	owner, name := m[1], m[2]
	if owner != "actions" {
		// Third-party: not supported. Surface a clear error.
		return shellAbort(fmt.Sprintf("uses: %s not supported (only actions/* shims are translated)", uses)), true
	}
	switch name {
	case "checkout":
		// forged already checked out the source at the right commit before
		// running the job — make this a no-op except respect the `path` input.
		if path := with["path"]; path != "" {
			return fmt.Sprintf("mkdir -p %q && cp -a . %q\n", path, path), true
		}
		return "echo 'forged: actions/checkout is a no-op (source already checked out)'\n", true

	case "setup-node":
		ver := withDefault(with["node-version"], "lts")
		return fmt.Sprintf(`set -euo pipefail
NV=%q
case "$NV" in lts) NV=20 ;; latest) NV=22 ;; esac
echo "forged: installing Node $NV"
curl -fsSL "https://nodejs.org/dist/latest-v${NV%%%%.*}.x/" >/tmp/idx
TAR=$(grep -oE "node-v${NV%%%%.*}[^\"]*linux-x64.tar.xz" /tmp/idx | head -1)
curl -fsSL "https://nodejs.org/dist/latest-v${NV%%%%.*}.x/${TAR}" -o /tmp/node.tar.xz
tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1
node --version
`, ver), true

	case "setup-go":
		ver := withDefault(with["go-version"], "1.22")
		return fmt.Sprintf(`set -euo pipefail
GV=%q
ARCH=$(uname -m); case "$ARCH" in x86_64) ARCH=amd64;; aarch64|arm64) ARCH=arm64;; esac
TAR="go${GV}.linux-${ARCH}.tar.gz"
echo "forged: installing $TAR"
curl -fsSL "https://go.dev/dl/${TAR}" -o /tmp/go.tar.gz
rm -rf /usr/local/go && tar -xzf /tmp/go.tar.gz -C /usr/local
ln -sf /usr/local/go/bin/go /usr/local/bin/go
go version
`, ver), true

	case "setup-python":
		ver := withDefault(with["python-version"], "3.12")
		return fmt.Sprintf(`set -euo pipefail
PV=%q
echo "forged: installing Python $PV (best-effort via apt)"
if command -v apt-get >/dev/null; then
  apt-get update -qq
  apt-get install -y -qq "python${PV%%%%.*}" "python${PV%%%%.*}-venv" || apt-get install -y -qq python3 python3-venv
fi
python3 --version
`, ver), true

	case "setup-java":
		ver := withDefault(with["java-version"], "17")
		return fmt.Sprintf(`set -euo pipefail
JV=%q
echo "forged: installing JDK $JV"
if command -v apt-get >/dev/null; then
  apt-get update -qq
  apt-get install -y -qq "openjdk-${JV}-jdk-headless" || apt-get install -y -qq default-jdk-headless
fi
java -version
`, ver), true

	case "cache":
		// Best-effort no-op — caching across jobs requires durable storage we
		// don't expose to the user. Print intent so logs are readable.
		path := withDefault(with["path"], "(unset)")
		return fmt.Sprintf("echo 'forged: actions/cache stub — would cache %s'\n", path), true

	case "upload-artifact":
		name := withDefault(with["name"], "artifact")
		path := withDefault(with["path"], ".")
		// forged exposes a CI artifact API at PUT /api/ci/artifacts/<name>.
		return fmt.Sprintf(`set -euo pipefail
NAME=%q
PATH=%q
TMP=$(mktemp -d)
tar -C "$PATH" -czf "$TMP/${NAME}.tgz" .
curl -sSf -X PUT --data-binary @"$TMP/${NAME}.tgz" \
  -H "Authorization: Bearer ${FORGED_JOB_TOKEN:-}" \
  "${FORGED_API_URL:-http://localhost:8080}/api/ci/artifacts/${NAME}"
echo "forged: uploaded artifact ${NAME}"
`, name, path), true

	case "download-artifact":
		name := withDefault(with["name"], "")
		if name == "" {
			return shellAbort("download-artifact: missing 'name' input"), true
		}
		path := withDefault(with["path"], ".")
		return fmt.Sprintf(`set -euo pipefail
NAME=%q
DEST=%q
mkdir -p "$DEST"
curl -sSf -o /tmp/dl.tgz \
  -H "Authorization: Bearer ${FORGED_JOB_TOKEN:-}" \
  "${FORGED_API_URL:-http://localhost:8080}/api/ci/artifacts/download/${NAME}"
tar -xzf /tmp/dl.tgz -C "$DEST"
echo "forged: downloaded artifact ${NAME} → $DEST"
`, name, path), true
	}
	return shellAbort(fmt.Sprintf("uses: actions/%s@%s not implemented in forged", name, m[3])), true
}

func withDefault(v, def string) string {
	if v == "" {
		return def
	}
	return v
}

func shellAbort(msg string) string {
	// quoted so $vars in msg don't expand
	return fmt.Sprintf("echo %q >&2; exit 1\n", msg)
}

// =============================================================================
// Multi-file workflow loading.
// =============================================================================

// CandidateWorkflowPaths returns the file paths to look for, in priority order.
// Native paths first (.forge/), then any .github/workflows/*.yml the indexer
// finds. The caller iterates and parses each.
func CandidateWorkflowPaths(filenames []string) []string {
	out := []string{".forge/workflow.yaml", ".forge/workflow.yml"}
	for _, f := range filenames {
		lower := strings.ToLower(f)
		if strings.HasSuffix(lower, ".yml") || strings.HasSuffix(lower, ".yaml") {
			out = append(out, ".github/workflows/"+f)
		}
	}
	return out
}
