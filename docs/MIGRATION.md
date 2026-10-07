# Migrating from GitHub to forged

This is a hands-on, copy-paste recipe for moving a real multi-repo project
off GitHub onto a self-hosted forged instance. The walkthrough uses the
**`novel-isr`** org (10 repos: `novel-rating`, `isr-engine`, `isr-admin-snapshot`,
`novel-isr-ui`, `novel-isr-analytics`, `novel-isr-error-reporting`,
`novel-isr-libs`, …) as the worked example, but the steps are generic.

The migration is **non-destructive on the GitHub side**: nothing is deleted
upstream. You can run forged side-by-side with GitHub for as long as you want
before flipping the dependency URLs.

---

## What forged needs to be a real GitHub replacement

The three blockers most teams hit when self-hosting their own git platform —
and how forged solves them:

| Blocker on a vanilla Gitea/Gogs install | forged's answer |
|------|------|
| `pnpm install` can't resolve `https://<host>/owner/repo/tar.gz/<sha>` | `GET /:owner/:name/tar.gz/:ref` (+ `/archive/<ref>.tar.gz` GitHub-style, + `/zipball/:ref`) — see `internal/http/api_archive.go` |
| Moving 10 repos one-by-one through the web UI is hours of clicks | `POST /api/import-from-github` enumerates an entire org and runs N parallel imports — see `internal/http/api_import_org.go` |
| Old `package.json` URLs still point at `codeload.github.com` | one-line `sed` rewrite, no per-package edits needed (recipe below) |

---

## Prerequisites

1. forged running at a stable URL — call it `https://forge.example.com`.
2. An admin account on forged (you've already run `forged init`).
3. A GitHub Personal Access Token with `repo` scope (only needed if any of the
   source repos are private; public-only enumeration works token-less but is
   rate-limited to 60 requests/hour).

---

## Step 1 — Bulk-import the org

```bash
FORGED="https://forge.example.com"
PAT="forged_pat_xxx"          # your forged admin PAT
GH_TOKEN="ghp_xxx"            # GitHub PAT, optional

curl -fsS -X POST \
  -H "Authorization: Basic $(printf '%s' "admin:$PAT" | base64)" \
  -H "Content-Type: application/json" \
  "$FORGED/api/import-from-github" \
  -d @- <<JSON
{
  "org":              "novel-isr",
  "token":            "$GH_TOKEN",
  "target_namespace": "novel-isr",
  "include_private":  true,
  "include_forks":    false,
  "include_archived": false
}
JSON
```

What this does:

1. Hits the GitHub REST API and enumerates every repo under `novel-isr` (paginates
   automatically up to 10,000 repos).
2. For each repo not yet present in forged, creates an import row + spawns a
   `git clone --bare` against the GitHub clone URL. Concurrency capped at 4 to
   avoid burning rate limit and saturating the network.
3. Returns immediately with the list of queued imports + their IDs. Background
   workers do the actual git clones; check status with:

   ```bash
   curl -fsS -H "Authorization: Basic $(printf '%s' "admin:$PAT" | base64)" \
     "$FORGED/api/imports"
   ```

**Dry run** is recommended the first time. Add `"dry_run": true` to the body
to see exactly what would be queued without making any changes.

**Idempotent**: rerunning the bulk import after a partial failure skips repos
already imported (`"status": "exists"`).

---

## Step 2 — Verify each repo serves a tarball

Once `imports` shows `status: "success"` for everything, hit the tarball
endpoint to confirm it actually streams a usable archive:

```bash
HEAD_SHA=$(curl -fsS \
  -H "Authorization: Basic $(printf '%s' "admin:$PAT" | base64)" \
  "$FORGED/api/repos/novel-isr/isr-engine/branches" \
  | jq -r '.[] | select(.name=="main") | .commit')

curl -fsS \
  -u "admin:$PAT" \
  "$FORGED/novel-isr/isr-engine/tar.gz/$HEAD_SHA" \
  | tar -tz | head
```

You should see entries like:

```
isr-engine-b63dd80/
isr-engine-b63dd80/package.json
isr-engine-b63dd80/src/index.ts
...
```

The `<repo-name>-<short-sha>/` prefix matches GitHub's `codeload` convention
exactly, so any tool (pnpm, npm, yarn, pip-via-VCS, etc.) that knows how to
consume a GitHub tarball URL will consume a forged tarball URL without changes.

---

## Step 3 — Flip the dependency URLs

The novel-rating `package.json` currently has:

```json
"@novel-isr/admin-snapshot": "https://codeload.github.com/novel-isr/isr-admin-snapshot/tar.gz/b9444f1",
"@novel-isr/engine":         "https://codeload.github.com/novel-isr/isr-engine/tar.gz/b63dd80",
"@novel-isr/ui":             "https://codeload.github.com/novel-isr/novel-isr-ui/tar.gz/fe5949a"
```

The migration is a one-line search-replace:

```bash
# In each repo that depends on novel-isr packages:
find . -name 'package.json' -not -path '*/node_modules/*' -print0 \
  | xargs -0 sed -i.bak 's|https://codeload.github.com/novel-isr/|https://forge.example.com/novel-isr/|g'

# Verify it changed what you expected:
git diff --stat
```

Then refresh the lockfile:

```bash
rm pnpm-lock.yaml
pnpm install
```

pnpm will fetch each tarball from forged (passing through PAT credentials in
the URL if needed — `https://user:pat@forge.example.com/...`), verify the SHA
hasn't drifted, and rebuild `node_modules`.

---

## Step 4 — (Optional) point the npm registry at forged

If your packages were published to `npm.pkg.github.com`, you can re-publish
to forged's registry. Each repo's `package.json` typically has:

```json
"publishConfig": { "registry": "https://npm.pkg.github.com" }
```

Change to:

```json
"publishConfig": { "registry": "https://forge.example.com/api/registry/npm" }
```

Then `pnpm publish` lands the package under forged's npm registry. Consumers
can stay on the tarball URLs (no per-package version pinning needed for
internal monorepos) OR add a `.npmrc` pointing the `@novel-isr` scope at the
forged registry.

Tarball URLs work fine without this step — only do it if you want versioned
package metadata (Provenance, hashes, multiple versions per repo).

---

## Step 5 — Update CI

forged's CI runs the same workflow YAML format as GitHub Actions for the
subset documented in `docs/CI.md`. Your existing `.github/workflows/*.yml`
files can move to `.forge/workflow.yaml` with two adjustments:

1. **Hosted runner labels**: GitHub's `runs-on: ubuntu-latest` maps to forged's
   default Docker image. If you need self-hosted runners, use the
   `runs-on: [self-hosted, linux, x64]` form — forged dispatches matching jobs
   to whichever external runner you've registered (see `docs/RUNNERS.md`).
2. **Secrets**: re-add them under `/admin/<repo>/secrets` in the forged UI.

---

## Step 6 — Switch the developer push URL

The last step is telling people to push to forged instead of GitHub. There
are two clean options:

**Option A — fully cut over**

```bash
git remote set-url origin https://forge.example.com/novel-isr/novel-rating.git
git push
```

**Option B — dual-push during transition**

```bash
git remote set-url --add --push origin git@github.com:novel-isr/novel-rating.git
git remote set-url --add --push origin git@forge.example.com:novel-isr/novel-rating.git
# `git push` now goes to both.
```

Run Option B for a week or two so you can fall back to GitHub if a forged
hiccup happens, then drop the GitHub line.

---

## Troubleshooting

**`pnpm install` says "ENOENT: no such file or directory" inside a tarball**

The package.json on disk may be using an HTTP URL but pnpm sometimes prefers
the `git+https://` resolver for it. Force tarball resolution by writing the
URL with a `.tar.gz` suffix instead of just `/refs/heads/main`.

**`curl ... /tar.gz/<ref>` returns 404**

`<ref>` accepts: branch name, tag name, full SHA, short SHA (≥4 chars),
`HEAD`. If you used the full ref form (`refs/heads/main`), drop the prefix —
forged's archive endpoint matches GitHub's codeload behavior and rejects the
prefix form.

**Imports stay in `running` for > 30 minutes**

`forged init` defaults the per-import timeout to 30m. For a multi-GB repo
that's not enough; set `FORGED_IMPORT_TIMEOUT_MINUTES=120` and restart.

**Tarballs differ byte-for-byte between calls**

They shouldn't — `internal/git/archive.go` walks the tree in deterministic
lexicographic order. If you see drift, file a bug with the SHA + a `tar -tvf`
listing of two consecutive downloads; almost certainly a packfile-ordering
edge case in go-git we missed.
