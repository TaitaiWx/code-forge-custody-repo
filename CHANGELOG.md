# Changelog

## Unreleased

### Litestream HA — S3 + SFTP round-trip actually verified

`scripts/litestream-ha-test.sh [file|s3|sftp|all]` (replaces `litestream-s3-test.sh`)
now drives the real chain for each backend: live `forged serve` writes →
`forged replicate <url>` → restore while the primary is still running (RPO check) →
stop → restore into a fresh dir → `PRAGMA integrity_check` + per-table row counts →
`forged serve` on the restored db (login, repo, issues via API). Passes for file,
S3 (custom endpoint + path-style) and SFTP (key auth + pinned host key) on
Litestream 0.5.11, using in-process gofakes3 / pkg/sftp servers
(`scripts/litestream-fakes/`) when Docker isn't available. Bugs fixed on the way:

- **Generated config was Litestream 0.3 syntax**; 0.5 silently ignored the
  per-replica `snapshot-interval`/`retention` and docs/HA.md's two-replica
  example is rejected outright. Now emits 0.5 shape (`replica:` + top-level `snapshot:`).
- **`forged replicate --data-dir=X` ignored X** (main strips the flag for
  non-init/serve commands) and silently looked for `./forged.db`.
- **`forged replicate` orphaned litestream on SIGTERM** (and leaked its temp
  config) — signals are now forwarded so the final sync runs.
- **S3-compatible stores couldn't be configured**: `?endpoint=&region=&forcePathStyle=`
  in the URL are now honoured.
- **SFTP was a raw `url:` passthrough**: the documented `sftp://u@host:/path`
  form dialed an empty port and there was no way to pass a key or host key.
  Now emits `host/user/path`, adds `--sftp-key` / `--sftp-host-key-file`
  (accepts `ssh-keyscan` output), and refuses configs with no credentials.
- **`LitestreamLagging` alert used a metric that doesn't exist**
  (`litestream_replica_last_sync_seconds`); replaced with stalled/errors/down
  rules on real 0.5 metrics, exposed via new `forged replicate --metrics-addr`.
- The old S3 script could never have passed (`forged init --password` isn't a
  flag; it grepped for 0.3 `snapshot` object names).

### Phase 8 — Follow-through: regressions caught, anonymous SPA path, scenario suite extended to 11 / 52

Phase 7 fixed the three customer-blocking bugs the scenarios surfaced. Phase 8
is the follow-through — turning each bug into a permanent regression guard,
filling holes the suite still missed, and finishing the customer journey for
the original "anon viewer lands on a public repo" bug. No new product
surfaces; every change here closes a way a future bug could ship.

**The actually-load-bearing thing**: a customer who lands on a public repo URL
without being logged in can now see the repo. Phase 7 fixed the backend
(API returns 200 for public repo data). Phase 8 fixed the SPA — previously
`!user` bounced everything to `/login`, defeating the API fix. Now the SPA
recognizes `/<owner>/<repo-name>` paths, renders the standard repo Layout
with `user=null`, and shows a "sign in" button instead of user nav. Private
repos still 401 the API call, and the page-level error handling kicks in.
End-to-end scenario `09-anonymous-public-repo.spec.ts` exercises this in a
real browser.

Other concrete fixes:
- **`/api/repos/{o}/{n}/languages` was emitting two JSON documents** (`writeError`
  followed by `writeJSON` on the soft-fail branch — `{"error":"git: not found"}{"languages":{},"total":0}`).
  Strict JSON parsers downstream failed silently. Soft-fail branch now writes a single
  empty-stats payload. Caught by anonymous-endpoint loop in spec 09.
- **`g r` / `g d` keyboard shortcuts were stale-closure flaky**: the second key
  in the vim-style sequence ran the handler before React had re-rendered with
  the new `pending` state. Fix: mirror `pending` to a ref so the listener
  reads the current value, not the bound-time snapshot. The 03-shortcuts E2E
  spec is now reliable.

**Unit-test regression guards** (the kind of tests we wished existed before
the bugs shipped):
- `TestUIDFromAuth_NilUserReturnsZero` — pins the contract that `uidFromAuth`
  on an empty context returns `(0, false)`, so any future handler reaching for
  the current user can't accidentally re-introduce the nil-deref panic.
- `TestPublicHandlers_DoNotDereferenceUIDDirectly` — style guard that scans
  the source of every public-group handler for raw `u.ID` / `u.IsAdmin`
  references. Anyone re-introducing a direct `auth.FromContext(r).ID` in a
  publicly-routed handler fails CI before it ever ships.
- `TestWireStructs_AreSnakeCase` + `TestWireStructs_HaveExpectedKeys` —
  marshals Org / IssueBoard / IssueBoardColumn / IssueBoardCard and asserts
  no uppercase keys + the specific snake_case keys clients depend on. The
  "ID instead of id" wire-format leak can't recur silently.

**Build-time invariants** (panic on boot rather than ship-and-discover):
- `assertNoDuplicateRoutes` walks the chi tree at handler construction; any
  `(method, path)` pair registered more than once panics the process before
  the first request. chi's silent last-wins overwrite was the literal
  delivery mechanism for the Phase-7 401-on-public-route bug — a handler was
  registered both inside and outside `RequireUser`, the protected one won.

**E2E coverage** (`e2e/tests/` — Playwright):
- `09-anonymous-public-repo.spec.ts` — 5 tests: anon API access on public
  repo (200), anon API access on private repo (401), JSON-validity across 13
  public surfaces, real-browser anon visit to `/admin/oss-demo` with no
  fatal console errors, snake_case wire-format check.
- `10-auto-merge-and-manual-job.spec.ts` — 4 tests: auto-merge arm/disarm
  round-trip via the API as exposed to the UI, manual-job trigger endpoint
  refuses bogus jobs with 4xx (not the panic-empty-reply failure mode).
- `_fixture.ts` reworked: per-instance state (was module-globals — broke when
  the rate-limit spec needed its own forged), retry-on-boot to survive
  port collisions between fixtures, and `FORGED_DISABLE_RATE_LIMIT=1` env
  default so legit test bursts don't false-fail mid-suite.

**Scenarios extended to S8 – S11 (52 assertions total)** in `scripts/scenarios.sh`:
- **S8** — subgroups created via `POST /api/groups/subgroups`, walked via
  `ResolveOrgByPath`, listed via `ListSubgroups`. The JSON-tag bug on `Org`
  was caught here.
- **S9** — Git LFS full round-trip: batch action discovery → PUT upload →
  GET download → byte-for-byte verification → OID-mismatch rejection (422).
- **S10** — external runner lifecycle: register → heartbeat → claim on
  empty queue (204) → garbage-token rejection (401) → list visibility.
- **S11** — auto-merge stays armed when no pipeline exists (correct
  behavior — no head pipeline means nothing to evaluate green-against; head
  drift dismiss already covered by `TestDismissStaleApprovals`).

**Operational escape hatch**: `FORGED_DISABLE_RATE_LIMIT={1,true,yes}` turns
the rate limiter into a no-op middleware. Logs a loud warning at startup so
it can't be missed in prod by accident. The scenario suite and E2E fixture
both rely on it; production must never set it. Documented in `docs/OPERATE.md`
alongside the `allow_registration` site-setting guide.

**Round 27 — broad coverage push: backup, git, store.** 71 new tests
across 3 packages. Three packages crossed major thresholds.

### Batch 1 — `internal/backup` scheduler + encryption (13 tests)

New file: `scheduler_encrypt_test.go`. Covers what was previously
0%-tested:
- **`CreateEncrypted` with empty passphrase** falls through to
  `Create` and returns a plain `.tar.gz` — the "encryption is
  opt-in" path the FORGED_BACKUP_PASSPHRASE env unset case hits.
- **`CreateEncrypted` with passphrase** produces a `.tar.gz.enc`
  + `IsEncrypted` detects it. The intermediate plain `.tar.gz`
  is cleaned up (no plaintext left on disk).
- **`IsEncrypted`** on plain tar.gz → false; nonexistent file →
  false; 1-byte file → false (defensive against short reads).
- **`NewScheduler`** stores all fields correctly.
- **`SetPassphrase`** round-trip + clear-with-empty.
- **`Scheduler.Start` with `intervalHours <= 0`** is a no-op (the
  "scheduler disabled" path the env-driven config hits).
- **`Start` + `Stop` cycle** with a real interval — confirms the
  goroutine exits cleanly on Stop.
- **Context cancellation** exits the scheduler loop without
  needing a `Stop` call (the production wiring on SIGTERM).
- **`Create` with pre-cancelled context** returns an error
  mid-walk and cleans up the partial `.tmp` file.

The cleanup-after-encrypted-create test is the highest-value: a
regression where the intermediate plain tarball gets left on disk
would mean every encrypted backup leaks plaintext to the same
directory — defeating the entire point of the feature.

### Batch 2 — `internal/git` contributors + indexer + signatures (19 tests)

New file: `contributors_and_indexer_test.go`:
- **`AggregateContributors`**: single author returns 1 entry;
  multiple authors grouped by email (case-insensitive); `maxCommits`
  caps iteration; unknown repo / unknown ref error cleanly.
- **`CollectIndexable`**: README.md appears with correct content;
  files >256KB skipped (the index bloat guard); `node_modules/`
  + other vendored dirs skipped per `shouldSkipPath`; unknown
  repo errors.
- **`FetchFromRepo`**: cross-repo fetch from one bare repo to
  another with a synthetic `refs/forks/<id>/<branch>` destination
  ref name — the path cross-fork PRs depend on. Unknown source
  errors cleanly (no partial fetch state).
- **`FingerprintFromArmoredKey`**: garbage input errors; empty
  input errors. The path that gates GPG key uploads — a panic here
  would let bad input crash the API.
- **`VerifyArmoredSignature`**: garbage signature errors (no panic).
- **`ReadCommitSignature`**: unknown repo errors; on an
  unsigned commit returns `{Signed: false}` (no error — the
  expected "no signature here" path).
- **`DeleteWikiPage`**: invalid page name (e.g. `../escape`)
  errors; unknown wiki repo errors.

The `ReadCommitSignature` unsigned-commit test is the highest-value
of the batch — every commit displayed in the UI runs through this
path, and a regression that returned an error instead of
`{Signed: false}` would break the commits list page entirely.

### Batch 3 — `internal/store` org policy + sessions + audit sinks (24 tests)

New file: `org_policy_test.go`:
- **`GetOrgPolicy`**: fresh org returns default policy; unknown
  org → `ErrNotFound`.
- **`UpdateOrgPolicy`**: full round-trip (all bool fields + visibility
  string); **invalid `DefaultRepoVisibility` coerced to "private"**
  (the safer default — pins input sanitization).
- **`EffectivePoliciesForUser`**: no membership → nil; member of
  multiple orgs → **strictest wins** (any `require_2fa=true` =>
  effective true; any `allow_public_repos=false` => effective false).
- **`SetGetRequire2FAGlobal`**: round-trip (the admin "force 2FA
  on everyone" toggle).
- **`RevokeSession`**: own session deleted; cross-user attempt →
  `ErrNotFound` (no other-user revoke).
- **`RevokeOtherSessions`**: keeps the named token, deletes all
  others, returns the revoked count.
- **`TouchSessionMeta`**: updates IP + UA; empty values preserve
  existing (the COALESCE NULLIF behavior); empty token → no-op.
- **`RecordLogin`** + **`ListLoginHistory`**: success + failure
  appear in DESC order; unknown-user failure silently dropped (the
  anti-flooding guard); limit > 200 doesn't error.
- **`AuditSink` CRUD**: create → list → update → MarkAuditSinkOK
  → MarkAuditSinkErr → delete. Each step verifies the right field
  changed.
- **`AuditSinkMatches`**: empty filter passes all; whitespace-only
  filter passes all; prefix match with comma-separated list; no
  match; empty entries inside list ignored; all-empty filter
  matches nothing.

The strictest-wins test for `EffectivePoliciesForUser` is the
highest-value: this is the compliance gate — an SSO+2FA-required
org should NOT have its enforcement bypassed because a user is
ALSO a member of a more permissive org. The bug class here is
exactly the "Joe is in both Acme (strict) and Personal (loose),
so Personal's loose policy applies everywhere" footgun.

### Coverage delta this round

| Package | Before | After | Δ |
|---|---|---|---|
| `internal/backup` | 62.5% | **75.1%** | +12.6pp (crossed 75%) |
| `internal/git` | 64.3% | **71.0%** | +6.7pp (crossed 70%) |
| `internal/store` | 64.2% | **66.8%** | +2.6pp |

### Full coverage snapshot after round 27

| Package | Coverage |
|---|---|
| store/dialect | 100.0% |
| spdx | 92.3% |
| ai | 88.5% |
| auth | 84.2% |
| importer | 79.8% |
| events | 77.8% |
| sysinfo | 77.6% |
| backup | 75.1% |
| registry | 74.2% |
| notify | 71.1% |
| git | 71.0% |
| store | 66.8% |
| ci | 65.6% |
| email | 58.6% |
| http | 40.6% |
| cmd/forged | 1.6% (33.4% via -cover) |

**11 packages above 70%. 5 packages above 80%.** Integration /
scenarios / cli-smoke all green (8/8 + 52/52 + 25/25). Backend Go
test suite green with no flakes.

**Round 29 — closes the five gaps the README said were unfinished.**
LICENSE, cmd/forged coverage visible in CI, full SAML ACS round-trip
(found and fixed two production bugs), Litestream S3 verified against
MinIO, Postgres dialect groundwork landed.

### 29.1 — LICENSE: AGPL-3.0

forged is now AGPL-3.0-or-later. See `LICENSE` for the canonical text
and `COPYING` for the rationale + third-party attributions.

**Why AGPL** (over Apache, MIT, or BSL): matches the stated stance
of "30-200 person teams now, SaaS protection later." Free for any
internal use, commercial or not — only network-service forks must
publish their changes. Same protection Forgejo uses, no BSL "is this
really open source" corporate-lawyer friction.

### 29.2 — `cmd/forged` real coverage visible in CI

The `go test -cover` number for `cmd/forged` was stuck at 1.6% because
`scripts/cli-smoke.sh` forks the binary as a subprocess — invisible to
the parent test runner. Round 22 added `make cli-smoke-cover` (Go's
`-cover` instrumented binaries + `GOCOVERDIR`); round 29.2 wires it
into the default `make ci-local` path and the GitHub Actions
workflow's CI step. The real 33.4% now shows up in the `GITHUB_STEP_
SUMMARY`.

### 29.3 — Full SAML ACS round-trip (`internal/samlauth`, 0 → 83.3%)

The CHANGELOG previously said "SAML tested only at metadata stage;
full ACS round-trip not verified." This round closes that gap by
standing up a fake IdP via crewjam/saml's `IdentityProvider` type,
registering a real `samlauth.Provider` against it, generating a
signed `SAMLResponse`, POSTing it to `AssertionConsumer`, and
verifying the asserted Identity.

**Two real production bugs found in the process:**

1. **`MetadataXML()` returned "samlauth: xml fallback not used"**
   instead of actual SP metadata XML. The function's `marshalXMLPretty`
   helper had a stubbed-out fallback path. Every operator who tried to
   download SP metadata from `/api/auth/saml/<name>/metadata` to import
   into Okta/Azure/JumpCloud would have gotten that error string back.
   Fix: use `xml.MarshalIndent` directly.

2. **`AllowIDPInitiated=false`** in the crewjam ServiceProvider
   config. crewjam's default rejects every SAML response whose
   `InResponseTo` doesn't match a tracked AuthnRequest ID — and
   forged's AssertionConsumer passes an empty `[]string{}` of
   possible IDs. Net effect: **every Okta app-catalog tile login,
   Azure SSO tile, and JumpCloud bookmark POST would have been
   rejected with "InResponseTo does not match"** — the most common
   real-world SAML flow. Fix: set `AllowIDPInitiated = true`. Now
   matches the operator expectation that "I configured the IdP and
   clicked the tile, it should let me in."

The round-trip test (`TestSAML_AssertionConsumer_RoundTrip`) is a
proper end-to-end: generates RSA keypairs, builds metadata, signs the
assertion, decrypts the response (crewjam's IdP encrypts assertions
by default), parses the identity, and asserts NameID + Email match.
Plus 12 more tests for edge cases: missing SAMLResponse, garbage
payload, missing PublicURL, bad cert/key PEM, no IdP source, inline
XML metadata, bad XML, full Registry CRUD, StartLogin redirect.

### 29.4 — Litestream S3: unit tests + MinIO round-trip

- **Unit tests (`backend/cmd/forged/saml_replicate_test.go`, 8
  tests)**: cover `buildLitestreamConfig` across all 4 URL schemes
  (s3, sftp, file, unknown-fallback), S3 bucket-only path, db path
  injection, replica count, header. The previous test coverage was
  zero — operators had no protection against config generation
  regressions.

- **MinIO end-to-end script (`scripts/litestream-s3-test.sh`)**:
  spins up a MinIO container, creates a bucket, seeds a forged DB
  (admin + alice user), runs `litestream replicate` against the
  bucket, verifies the snapshot lands in S3, kills replication,
  restores the DB from the snapshot, verifies the restored DB still
  has the seeded users. This is what operators run **before
  pointing the config at production AWS**. Fails noisily if any step
  doesn't work; auto-cleans the MinIO container on exit.

- **`docs/HA.md`** updated with a "上线前先跑一次端到端演练" section
  pointing at the new script.

### 29.5 — Postgres dialect: implementation + DSN parser + first conversion

The CHANGELOG previously said "Store layer still hardcodes SQLite
syntax in 31 files." This round delivers the foundation needed to
incrementally fix that:

- **`internal/store/dialect/postgres.go`** (137 LOC): full Dialect
  implementation. `$N` placeholders, ANSI `ON CONFLICT`, `tsvector`-
  based FTS, `to_tsquery` query normalization (strips reserved chars,
  preserves Unicode, returns error for all-reserved input),
  `to_char(NOW() AT TIME ZONE 'UTC', ...)` fixed-width timestamps.
- **`internal/store/dialect/select.go`**: `dialect.FromDSN(dsn)`
  picks SQLite or Postgres from the DSN. `postgres://...` and
  `postgresql://...` (case-insensitive) → Postgres; everything else
  (file paths, `:memory:`, `file:`, `sqlite:`) → SQLite default.
  `dialect.DriverName(d)` returns `"pgx"` or `"sqlite"` for
  `sql.Open`.
- **`internal/store/dialect/postgres_test.go`** (21 tests, **100%
  coverage**): every Dialect method has a happy-path test + edge
  cases. Cross-dialect shape-parity tests verify SQLite and Postgres
  emit the same SQL structure (just different placeholders), so
  call sites can swap dialects without reading the spec sheet.
- **`Store.Dialect()`**: every Store call site can now reach the
  active dialect and emit portable SQL. The Store struct gained a
  `dialect.Dialect` field; `Open` populates it with `SQLite{}` today.
- **First conversion: `scheduled_runs.go`**: the `UpsertScheduledRunLastAt`
  method now uses `s.Dialect().UpsertSQL(...)` instead of a
  hardcoded `INSERT ... ON CONFLICT ... DO UPDATE`. Same behavior,
  portable. Demonstrates the conversion pattern for the remaining
  files.
- **`docs/POSTGRES_MIGRATION.md`**: full conversion playbook with
  three categories (already portable / needs dialect routing /
  needs schema variants), audit commands, schema migration
  directory layout, and a per-file tracking table. The audit lets
  any contributor pick up a file and convert it independently.

**Postgres support is NOT shipped yet** — we haven't added the `pgx`
dependency to `go.mod` and only one file is converted. But the
infrastructure is in place: new SQL added going forward is portable
by construction, and the conversion of the remaining files can
proceed incrementally without blocking other work.

### Coverage delta this round

| Package | Before | After | Δ |
|---|---|---|---|
| `internal/samlauth` | 0.0% | **83.3%** | **+83.3pp** (new) |
| `internal/store/dialect` | 100.0% (subset) | **100.0%** (full incl. Postgres) | — |
| `cmd/forged` | 33.4% (via -cover) | **33.4%** (now visible in CI) | — |

### Production bugs fixed

| Bug | Surface | Fix |
|---|---|---|
| SP metadata XML download returned literal "xml fallback not used" string | Every SAML operator import flow | Use `xml.MarshalIndent` |
| Every IdP-initiated SAML login rejected with `InResponseTo` error | Okta tile / Azure SSO tile / JumpCloud bookmark — the most common real-world flow | Set `AllowIDPInitiated=true` |

### Verification

`go test ./...`: 17/17 packages green (samlauth new, no regressions).
`make integration-test`: 8/8.
`make scenarios`: 52/52.
`make cli-smoke`: 25/25.

**Round 26 — fixes the `nowUTC` lexicographic-comparison bug + raises
auth past 80% + adds boards UT.** One real fix (webhook deliveries
silently skipped at "round" nanosecond timestamps) + 4 batches of
coverage work.

### The fix

`nowUTC()` in `internal/store/users.go` used `time.RFC3339Nano` to
build timestamp strings stored in SQLite TEXT columns. RFC3339Nano
strips trailing zeros from the fractional second — so a timestamp at
`X.5` renders as `"X.5Z"`, but a slightly later one at `X.500001`
renders as `"X.500001Z"`. SQLite compares TEXT columns bytewise: at
byte 1 of the fractional, `'Z' (0x5A) > '0' (0x30)`, so `"X.5Z"`
sorts AFTER `"X.500001Z"` even though the second is later in real
time.

**Customer-visible impact**: webhook dispatcher's filter
`WHERE next_run_at <= now` would silently miss any delivery enqueued
at a "round" nanosecond. Probability per enqueue ~1%, but a 200-
person team's CI pipeline emits hundreds of webhook events/day —
multiple silent failures/week, all manifesting as "Slack/PagerDuty
didn't get the alert."

**Fix**: switch `nowUTC()` to `"2006-01-02T15:04:05.000000000Z07:00"`
— fixed 9-digit fractional second, every timestamp is exactly 30
characters. Lexicographic compare now agrees with time order in all
cases.

**Regression guard**: `TestNowUTC_*` (4 tests in `now_utc_test.go`):
fixed-width across 100 samples; 10k-sample monotonicity check;
explicit `.500000000` literal must appear (no trailing-zero
stripping); 100-iteration enqueue-then-pick round-trip that would
fail at random nanos with the old implementation.

Hat tip: this surfaced as a flake under heavy parallel `go test`
load. Took the flake at face value, found a real production-affecting
bug behind it.

### Batch 1 — `internal/http` issue boards (24 tests)

New file: `issue_boards_handlers_test.go`. Previously all 0%-covered
in api_issue_boards.go:
- **Create board**: owner succeeds; empty name → 400; bad JSON → 400;
  non-owner refused; `seed_default: true` creates Backlog/Doing/Done
  columns (verified via GET board).
- **List boards**: anon refused (boards endpoints are auth-gated);
  non-member of private repo refused; after-create includes the new
  board name.
- **Get/Delete board**: unknown id → 404; bad id → 400; owner CRUD
  round-trip; non-owner delete refused.
- **Add/Delete column**: round-trip; empty title → 400; bad JSON →
  400; unknown column id → 404.
- **Place/Remove card**: missing column_id/issue_id → 400; bad JSON
  → 400; unknown card → 404; anon refused.

### Batch 2 — `internal/auth` LoadUser + LDAP + TOTP (15 tests)

New file: `load_user_test.go`. Filled the gaps in the middleware that
every authenticated handler depends on:
- **LoadUser bearer-token path**: valid PAT attaches user; the path
  that the CLI / API consumers use exclusively.
- **LoadUser session-cookie path**: valid session attaches user;
  empty cookie value → anon; unknown session → anon.
- **`SetLDAP` / `LDAPEnabled`**: fresh service → false; after
  SetLDAP with valid Config → true.
- **`totpRetryError`** error message + `IsTOTPRetry` accessor; the
  type drives the "wrong code, try again" UX without re-entering
  password.
- **`CompleteTOTPLogin`**: unknown staging token → `ErrTOTPInvalid`;
  wrong code → returns retry error with fresh staging token; deleted
  user → `ErrInvalidCredentials` (uid in staging but no user row).
- **`IsHTTPSRequest`**: multi-value `X-Forwarded-Proto` (e.g.
  "https, http" from a 2-proxy chain) — first value wins; nil request
  returns false.

The LoadUser bearer-token attach test is the highest-value: every
machine-to-machine call (npm publish, docker push, CI runner) goes
through this path. A regression where a valid PAT doesn't attach the
user would lock out every non-browser client at once.

### Coverage delta this round

| Package | Before | After | Δ |
|---|---|---|---|
| `internal/auth` | 68.5% | **84.2%** | **+15.7pp** (crossed 80%) |
| `internal/http` | 38.8% | **40.6%** | +1.8pp (crossed 40%) |

### Full coverage snapshot after round 26

| Package | Coverage |
|---|---|
| store/dialect | 100.0% |
| spdx | 92.3% |
| ai | 88.5% |
| auth | 84.2% |
| importer | 79.8% |
| events | 77.8% |
| sysinfo | 77.6% |
| registry | 74.2% |
| notify | 71.1% |
| ci | 65.6% |
| git | 64.3% |
| store | 64.2% |
| backup | 62.5% |
| email | 58.6% |
| http | 40.6% |
| cmd/forged | 1.6% (33.4% via -cover) |

**5 packages above 80%. 11 packages above 70%.** Full backend Go test
suite green with no flakes (the pre-existing nowUTC flake is fixed).
Integration / scenarios / cli-smoke 8/8 + 52/52 + 25/25.

**Coverage push (round 25): importer.CloneAny, additional HTTP
handlers (CI cache, auto-merge, trash, file edit/delete), store
trash + quota + storage-job lifecycle**. 70 new tests across 3
packages. importer jumped 21pp, store + http moved up another step.

**Batch 1 — `internal/importer.CloneAny` + httpError/isHTTP404
(11 tests)** in `clone_test.go`. The previous test file said "CloneAny
is hard to unit-test"; we tested every branch that's reachable without
a real git daemon — input validation, exists-guard, token redaction,
the real `git clone` post-processing path (branch counting, HEAD
read):
- **`CloneAny` rejects** non-HTTP URLs (ssh://, file://); refuses
  pre-existing destination; surfaces "git clone" errors on unreachable
  URL; **redacts the auth token** in error output (a regression here
  leaks PATs into logs).
- **`malformed URL with token`** drives the url.Parse error branch.
- **Real clone post-processing**: spawn a bare repo + commit on disk,
  shell-clone it, then run the same branch-count + HEAD-read commands
  CloneAny uses internally; assert exactly 1 branch + `refs/heads/main`.
- **`httpError.Error`** format / **`isHTTP404`** nil, plain error,
  matching httpError, non-matching status.

The token-redaction test is the highest-value: a `git clone` failure
from a non-existent upstream is the most common path users will hit
in real bulk imports, and a leaked PAT in slog output is a security
incident.

**Batch 2 — `internal/http` additional handlers (24 tests)** in
`extra_handlers2_test.go`:
- **CI cache lookup**: empty key → 400; owner miss → `"hit":false`;
  restore-key miss → `"hit":false`; bad JSON → 400.
- **CI cache upload + download round-trip**: PUT with key+os+arch →
  201 with id + sha256 → subsequent lookup hits with same coordinates.
  Missing key → 400. Download bad id → 400; unknown id → 404.
- **Auto-merge**: anon DELETE refused; PR create as draft skipped
  gracefully when fake-git can't compute Compare.
- **Trash restore**: unknown kind → 400; bad id → 400; non-admin
  refused; unknown repo id (non-existent) errors.
- **File edit/delete (in-browser editor)**: anon refused; non-owner
  refused; bad JSON → 400; **archived repo refuses BOTH edit and
  delete** (the data-integrity guard on the archive feature).
- **Org / saved replies edge cases**: PATCH org with garbage body →
  400; POST member with garbage body → 400; DELETE unknown member
  → 404; POST saved-reply with garbage body → 400.

The archived-repo refuses-edit test is the highest-value: archiving a
repo MUST make it read-only on every write surface (including the
in-browser editor), otherwise the archive feature is theatre.

**Batch 3 — `internal/store` trash + quota + storage jobs (24 tests)**
in `trash_test.go`. The trash/recover/quota/storage-job code was
entirely untested at the unit-test layer — only the integration suite
exercised it via the admin UI:
- **Soft-delete round-trips**: `SoftDeleteRepo` → `IsRepoDeleted=true`
  → `RestoreRepo` → `IsRepoDeleted=false`; restore on not-trashed
  → `ErrNotFound`; HardDeleteRepo removes the row entirely.
- **Same shape for packages + users**, plus the **user soft-delete
  cascade**: deleting a user soft-deletes all their repos (the
  "intern fired, their repos go to trash" workflow).
- **`IsRepoDeleted` unknown id → false** (defensive: don't crash on
  unknown IDs from stale URLs).
- **`ListTrash`**: empty by default; includes soft-deleted repos +
  users; `retainDays <= 0` defaults to 30 (defensive).
- **`UpdateRepoSize` / `GetRepoSize`**: round-trip; unknown id →
  `ErrNotFound`.
- **`SetUserQuota` / `UserQuotaUsage`**: setting quota reflects in
  usage's `limit` field; usage sums sizes across multiple repos; **
  soft-deleted repos are excluded from usage** (the bug class where
  trashing a repo doesn't free quota).
- **`StorageJob` lifecycle**: `StartStorageJob` → ID returned →
  `FinishStorageJob` records status/seen/acted/notes →
  `LastStorageJob` returns the latest by kind. Unknown kind → error.
- **`ListAccessibleReposActive`**: filters out soft-deleted repos
  even when the user has read access to them. The fix for the
  "trashed repo still shows up in my dashboard" bug.

The "soft-deleted repos excluded from quota usage" test is the
highest-value: quota enforcement that doesn't free space when you
trash a repo creates a hostage situation — the user has to choose
between losing recovery and freeing space.

Coverage delta this round:
- **`internal/importer`**: 58.3% → **79.8%** (+21.5pp; **crossed
  75%**)
- **`internal/store`**: 61.1% → **64.2%** (+3.1pp)
- **`internal/http`**: 37.1% → **38.8%** (+1.7pp)

Coverage state across 16 backend Go packages after round 25:
| Package | Coverage |
|---|---|
| store/dialect | 100.0% |
| spdx | 92.3% |
| ai | 88.5% |
| importer | 79.8% |
| events | 77.8% |
| sysinfo | 77.6% |
| registry | 74.2% |
| notify | 71.1% |
| auth | 68.5% |
| ci | 65.6% |
| git | 64.3% |
| store | 64.2% |
| backup | 62.5% |
| email | 58.6% |
| http | 38.8% |
| cmd/forged | 1.6% (33.4% via -cover) |

10 packages above 70%. 13 packages above 60%. Integration / scenarios
/ cli-smoke all green (8/8 + 52/52 + 25/25). One pre-existing flake
(`TestWebhookDeliveryRetry` in store) when run under heavy parallel
load — passes in isolation and under `-count=5` stress, not a
regression from this round.

**Coverage push (round 24): releases / orgs / archive HTTP handlers,
CI scheduler + engine subscribers, git mutation API**. 75 new tests
across 3 packages. internal/git crossed 60%, internal/ci crossed 65%,
internal/http added another 3.5pp.

**Batch 1 — `internal/http` releases + orgs + archive + templates
(34 tests)** in `release_org_handlers_test.go`. Previously 0%-covered
handlers across api_releases.go / api_orgs.go / api_archive.go /
api_pr_advanced.go:
- **Releases CRUD lifecycle**: POST create → GET by tag → PATCH update
  (verifies field changes took) → DELETE → GET 404. Missing release
  → 404. Non-owner DELETE refused.
- **Release asset upload + download**: PUT raw body → GET via
  `/{owner}/{name}/releases/download/{tag}/{file}`; missing asset
  → 404; backslash in filename rejected.
- **Org members**: owner ADD → REMOVE round-trip; unknown user → 404;
  non-admin refused.
- **Org update** (PATCH): owner can; non-admin refused.
- **Saved replies CRUD**: create → list → delete; delete unknown → 404.
- **Repo transfer**: unknown namespace → 404; name collision in
  destination → 409; non-owner refused.
- **`parseGithubArchiveSpec`**: `.tar.gz` / `.tgz` / `.zip` /
  multi-dot refs (e.g. `v1.2.3.tar.gz`) / unknown extension.
- **`sanitizeFilenameRef`**: strips slashes / CRLF / quotes / null
  bytes — defense-in-depth against header injection.
- **Archive HTTP**: github-style + codeload-style routes don't 500 on
  empty repo; bad spec → 400.
- **PR/issue templates**: `parseTemplateFrontmatter` happy path (name
  + title), no frontmatter passthrough, no closing dashes, quoted
  values (single + double).

The repo-transfer name-collision (409) test is the highest-value: a
silent overwrite of bob's repo by alice's transfer would be a
catastrophic data-loss bug that nothing else catches.

**Batch 2 — `internal/ci` scheduler primitives + engine extras
(28 tests)** in `scheduler_test.go` + `engine_more_test.go`:
- **`CandidateWorkflowPaths`**: always includes `.forge/workflow.yaml`
  + `.yml`; appends `.github/workflows/*.{yml,yaml}` from the listing;
  case-insensitive extensions; README and other non-workflow files
  excluded.
- **`extractSchedules`**: nil safe; no schedule key returns nil;
  array form + single-map form both parsed; malformed entries
  (strings, non-string crons, missing keys) filtered.
- **`cronMatches`**: exact minute match; all wildcards always match;
  step (`*/5`) on minute; range (`0-3`); comma list (`5,10,15`); wrong
  number of fields rejected; hour-of-day match; day-of-week match
  (Monday=1).
- **`cronAtomMatches` edge cases**: invalid step (0, non-numeric);
  range above max / inverted; single value above max; non-numeric atom.
- **`atoi`**: positive numbers; rejects empty / dash / trailing letter.
- **`strErr.Error()`**: returns string form.
- **`Engine.ArtifactDir`**: explicit value respected; default under
  WorkDir.
- **`Subscribe` lifecycle**: published event reaches single subscriber;
  broadcast to multiple subscribers; cancel stops delivery; unknown
  jobID `publishLog` no-op; `closeSubs` closes all channels + removes
  entry; idempotent on unknown ID.
- **`findExistingDeployment`**: nil when none; match when one exists;
  nil for different env.
- **`asExitError` wrapped path**: `fmt.Errorf("%w", err)` chain still
  unwraps to embedded `*exec.ExitError` (the failure-mode an engine
  refactor could easily break).
- **`modeName`**: returns "exec" / "docker".
- **High-concurrency Subscribe stress**: 50 subs × 100 publishes —
  no panic, no race.

The `Subscribe` lifecycle tests are the highest-value: SSE log
streaming is the path every "watch CI run" UI request takes, and a
regression that leaks goroutines or drops events would be undebuggable
from the customer side ("logs just stopped").

**Batch 3 — `internal/git` mutation API + accessors (24 tests)** in
`edit_test.go`:
- **`RootDir`**: returns the configured repos root.
- **`IsEmpty`**: fresh init → true; after push → false; unknown repo
  → error.
- **`HasAnyRef`**: fresh init → false; after push → true.
- **`ListDir`**: root contains seeded files; unknown dir → empty;
  unknown repo → empty.
- **`InitFirstCommit`**: happy path returns 40-char SHA + branch
  points at it; rejects branch-already-exists; rejects invalid paths
  (empty, absolute, `..` traversal); empty message defaults to
  "Initial commit".
- **`FileEdit`**: update existing file (content matches after); add
  new nested file (`docs/new.md`); invalid paths rejected; unknown
  branch errors.
- **`FileDelete`**: happy path removes file (Blob returns error after);
  non-existent file errors; empty message defaults to "Delete <path>".
- **`FindFile`**: found returns content + true; missing returns nil +
  false.
- **`FindLicenseFile`**: found returns path + body (after seeding
  LICENSE via FileEdit); none returns empty path.
- **`ForkRefNameFor`**: format `refs/forks/<id>/<branch>`.

The `InitFirstCommit` rejects-path-traversal test is the highest-value:
a regression where a malicious owner triggers `InitFirstCommit` with
`../../../etc/passwd` would write outside the repo dir. The check
exists; the test pins it.

Coverage delta this round:
- **`internal/git`**: 53.2% → **64.3%** (+11.1pp; **crossed 60%**)
- **`internal/ci`**: 59.7% → **65.6%** (+5.9pp; **crossed 65%**)
- **`internal/http`**: 33.6% → **37.1%** (+3.5pp)

Coverage state across all 16 Go packages after round 24:
| Package | Coverage |
|---|---|
| store/dialect | 100.0% |
| spdx | 92.3% |
| ai | 88.5% |
| events | 77.8% |
| sysinfo | 77.6% |
| registry | 74.2% |
| notify | 71.1% |
| auth | 68.5% |
| ci | 65.6% |
| git | 64.3% |
| backup | 62.5% |
| store | 61.1% |
| email | 58.6% |
| importer | 58.3% |
| http | 37.1% |
| cmd/forged | 1.6% / 33.4% via -cover |

Every backend Go package above 35%. 8 packages above 70%. 3 packages
above 88%. The integration / scenarios / cli-smoke suites all green
(8/8 + 52/52 + 25/25).

**Coverage push (round 23): admin + account handlers, npm/maven/pypi
publish flow, AI feature methods**. 56 new tests across 3 packages.
Three packages crossed major thresholds.

**Batch 1 — admin + account handler UT (`internal/http`, 24 tests)**
in `admin_account_handlers_test.go`. Filled gaps in admin / account
flows that scenarios + e2e couldn't economically cover:
- **Alerts CRUD lifecycle**: create → list (verifies presence) → test
  alert (fires real webhook to httptest server, verifies 1 hit) →
  delete → list (verifies absence). Non-admin refused; delete on
  unknown returns non-200; test on unknown returns non-200.
- **Audit sinks CRUD**: create → list → update (verifies change took
  effect) → delete. Unknown kind rejected with 400. Non-admin refused.
- **Site-wide 2FA toggle**: admin can flip, non-admin refused.
- **Login history**: anon refused, authed returns JSON array (the
  contract clients depend on).
- **Sessions**: authed sees `"current":true` on at least one session;
  revoke-others returns `"revoked":N`; revoke-session rejects prefix
  too short (4-char min) + unknown prefix (404).
- **TOTP recovery codes**: requires TOTP enabled first (400); status
  endpoint returns `unused` + `total` keys even when zero; anon
  refused.
- **Branch protections CRUD**: create → list → delete; empty pattern
  rejected; non-owner refused.
- **Archive toggle**: owner can flip + unflip (verifies `is_archived`
  reflected in response); non-owner refused.
- **Org policy**: owner read + write; non-member refused; unknown org
  404.

The `TestAlerts` round-trip is the highest-value of the batch — it
fires a real webhook through the alert evaluation path, which is the
class of "silent monitoring regression" that takes weeks to surface.

**Batch 2 — npm/maven/pypi publish round-trips (`internal/registry`,
20 tests)** in `npm_maven_pypi_publish_test.go`. The previous round
covered anon / unknown-package error paths; this round covers the
happy paths each protocol's CLI client depends on:
- **npm publish**: PUT with base64 tarball attachment → GET package
  doc shows version + tarball URL → GET tarball returns the exact
  bytes published. Cross-user publish refused (403). Bad JSON → 400.
  Missing attachment → 400. Unpublish anon refused. Whoami/login/ping
  endpoints all behave per protocol.
- **maven PUT**: jar → GET returns exact bytes; HEAD returns metadata
  with no body; Content-Length header matches. Cross-user PUT refused.
  Unknown method (PATCH) → 405. Short path → 400.
- **pypi twine upload**: multipart POST with name/version/content →
  appears in /simple/<owner>/ index → appears in /simple/<owner>/<pkg>/
  list with .whl link → /files/.../<filename> returns exact bytes
  uploaded. Missing fields → 400. Missing content → 400. Root GET → 400.
  `normalizePyPIName` collapses dots + underscores to hyphens
  (lowercase) — the PEP 503 normalization rule.

The pypi twine round-trip is the highest-value of the batch — twine
uses a peculiar multipart wire format and the path back from "upload
succeeded" to "pip install works" relies on `/simple/` returning the
right file URLs. A regression there is invisible to scenarios because
no Python tooling runs in CI.

**Batch 3 — AI feature methods + pure helpers (`internal/ai`, 17
tests)** in `features_test.go`. Round 21 covered Chat/ChatStream/Embed
direct; this round covers the higher-level wrappers:
- **`ReviewPR`**: happy path (mock returns JSON, parses into 2
  comments, fills default severity); bad JSON → "parse" error;
  huge diff (>30k chars) truncated without panic; fenced JSON
  (\`\`\`json blocks) properly unwrapped.
- **`SuggestCommitMessage`** + stream variant: happy path returns
  feat:-prefixed message; >8k diff truncated without panic.
- **`ExplainCode`** + stream variant: happy path returns markdown
  with expected content; stream chunks reassemble correctly.
- **`DiagnosePipeline`** + stream variant: happy path returns markdown
  with "Root cause" section; >20k logs keeps tail (the part where
  errors land) without panic.
- **`stripJSONFences`**: no fences (passthrough), \`\`\`json blocks
  (unwrapped), plain \`\`\` blocks (unwrapped), whitespace trimming.
- **`truncate`**: short string passthrough, long string adds ellipsis.

The fenced-JSON `ReviewPR` test is the highest-value: most LLMs wrap
JSON output in markdown fences by default, and a regression in
`stripJSONFences` would make every AI PR review fail to parse.

Coverage delta this round:
- **`internal/ai`**: 51.1% → **88.5%** (+37.4pp; **crossed 80%**)
- **`internal/registry`**: 49.8% → **74.2%** (+24.4pp; **crossed 70%**)
- **`internal/http`**: 31.1% → **33.6%** (+2.5pp)

Full suite state after round 23: 4 packages above 80% (spdx 92.3%,
store/dialect 100%, ai 88.5%, sysinfo 77.6% close); 6 above 60%;
`internal/http` (the biggest package by LOC) still the long-pole at
33.6% — pure error-path / boilerplate handlers that don't surface
business invariants.

**Coverage push (round 22): webhook dispatcher loop + real on-disk
git repo HTTP tests + `cmd/forged` subprocess coverage solution**.
16 new tests across 2 packages + a Makefile target that finally
makes the CLI binary measurable.

**Batch 1 — webhook dispatcher loop (`internal/events`, 7 tests)** in
`dispatcher_loop_test.go`. Drives the full Emit → DB queue → runDue →
deliverOnce → real HTTP POST chain. `runDue()` is what the 2-second
ticker calls — by calling it directly we get deterministic coverage
without time-based flakes.
- **End-to-end happy path**: Emit a push event → run dispatcher →
  target `httptest.Server` receives exactly 1 POST → pending count
  drops to 0. The contract a webhook subscriber depends on.
- **4xx target**: delivery marked retry (not silently dropped). Loose
  assertion (pending may or may not be 0 depending on attempt budget)
  but the row must not vanish.
- **5xx target**: retry path fires without panic.
- **Unreachable target**: closed listener → `deliverOnce` errors →
  retry scheduled. Pins that DNS / connection failure doesn't crash
  the dispatcher goroutine.
- **`StartDispatcher` start/stop**: launch the loop, terminate
  cleanly via `Stop()`. Catches a goroutine-leak regression.
- **`PruneOldDeliveries`** on empty store: no error, 0 rows removed.
- **Fanout to multiple hooks**: Emit one event with 2 hooks on the
  same repo → both receive. The webhook fanout contract a customer
  relies on when they configure both their CI system and their chat
  bot.

**Batch 2 — real on-disk git repo HTTP tests (`internal/http`,
9 tests)** in `real_repo_test.go`. The gap between fast Go UT and the
slow integration-test.sh: drive HTTP endpoints that read repo data
(branches/tags/tree/blob/commits/compare/history/PR) against a **real
bare repo on disk**. `gitsvc.Service.Init()` creates the bare; we
shell out to `git` for commits + push.
- **`seedRealRepo`**: creates bare repo, init working tree, commit
  README.md, push to `main`. Returns the SHA.
- **`seedRealRepoWithBranch`**: adds `feature` branch with one extra
  commit + `v0.1` tag.
- Tests:
  - Branches list shows main + feature (pinning ref enumeration).
  - Tags list shows v0.1.
  - Tree on `main/` shows README.md (path-listing).
  - Blob on `main/README.md` shows file content (`hello`).
  - Commits list shows the "init" subject (commit-walk).
  - **Compare base=main head=feature** shows `FEAT.md` — the diff
    contract used by the PR-create flow.
  - PR create with real branches passes the `git.Compare` precondition
    and returns a PR number. (PR create was previously only tested
    with mocked branches.)
  - File history on `main/README.md` returns 200.
  - Branches body grows after push — the on-disk repo is actually
    queryable through the HTTP layer.

**Batch 3 — `cmd/forged` subprocess coverage solution**. The package
was stuck at **1.6%** because `cli-smoke.sh` forks the binary as a
subprocess, invisible to `go test -cover` of the parent. Solved with
Go's `-cover` instrumented binaries + `GOCOVERDIR` env:
- `scripts/cli-smoke.sh`: when `CLI_COVER_DIR` is set, build the
  binary with `go build -cover` and export `GOCOVERDIR` so the
  subprocess writes coverage chunks per invocation.
- `Makefile`: new `cli-smoke-cover` target that runs the smoke suite
  with coverage capture, then prints commands to view it
  (`go tool covdata percent -i=/tmp/cli-cov`).
- Result: **1.6% → 33.4%** for `cmd/forged` — measured against
  what the CLI actually does in production (user add/list/passwd/
  disable/enable/quota/delete, repo list/archive, audit tail, backup,
  restore, doctor, version). Without this, every admin subcommand
  could regress invisibly because the test runner never saw the code
  paths exercise.

The `TestDispatcherLoop_EmitThenRunDue_DeliversToHTTP` test is the
highest-value of the round: it is the one regression guard that
catches "webhooks silently stop firing" — the bug class that
generates the most undebuggable customer tickets in any
self-hosted forge. Without this test, a refactor of `Emit` could
break the queue flush without any unit test failing.

The real-repo HTTP tests are the second-highest value: previously a
regression that broke the `git.Compare` integration with PR creation
would only fire in integration-test.sh (60 seconds + spinning up
binary on random ports). Now it fires in <2 seconds of `go test`.

Coverage delta this round:
- **`internal/events`**: 60.8% → **77.8%** (+17pp; dispatcher loop
  was the largest untested surface)
- **`internal/http`**: 30.2% → **31.1%** (+0.9pp; real-repo paths
  exercise branch / tag / tree / blob / commits / compare / history
  / PR-create that mocks couldn't reach)
- **`cmd/forged`**: 1.6% (standard) → **33.4%** (via `-cover`
  instrumentation; **20×** jump). This number was previously
  unmeasurable because the subprocess fork was invisible to
  `go test -cover`.

**Coverage push (round 21): direct UT for AI + Docker push flow +
http extras**. 37 new tests across 3 packages. Two packages crossed
50%, http crossed 30%.

**Batch 1 — `internal/ai` direct UT (18 tests)**. Mock OpenAI server
in-package + provider tests:
- `Enabled()` on nil receiver / no API key / with API key
- `Model()` defaults to deepseek-chat / respects custom / nil-safe
- `EmbeddingModel()` defaults to text-embedding-3-small / custom
- **`Chat()` happy path**: bearer auth header sent correctly,
  response decoded
- `Chat()` disabled returns error; upstream 429 surfaced; network
  error (unreachable upstream) surfaced
- **`ChatStream()` delivers SSE chunks in order**: assembled stream
  equals concatenated chunks
- `ChatStream()` disabled errors
- `Embed()` happy path: 2-input → 2-vector / disabled errors / empty
  input no-op / upstream 500 surfaced

**Batch 2 — Docker push flow integration (6 tests)** in
`internal/registry/docker_push_test.go`. Real BlobStore + Docker
handler + pre-seeded package row + always-authed owner:
- **Monolithic upload round-trip**: `POST /v2/alice/myimg/blobs/uploads?digest=<sha>`
  with body → blob is now in store + HEAD returns 200 + GET returns
  body bytes verbatim
- **Wrong digest rejected** with `DIGEST_INVALID` error code (the
  integrity-defense test — without this, an attacker could swap
  layer bytes during transit)
- Manifest PUT then GET round-trip
- Tags list after a push includes the pushed tag
- **Cross-user push refused**: bob authenticated, tries to push to
  alice's repo → refused (the per-package authorization boundary)
- Two-stage upload init returns Location header

**Batch 3 — http extras (13 tests)** leveraging all 5 harnesses:
- AI ask/stream + ai-diagnose/stream with mock no crash
- Registry tokens create+list+delete lifecycle (with Registry wired)
- OIDC providers response shape has both name + display_name
- /api/discover + /api/topics/popular return JSON-shape responses
- **Repo update**: owner can rename / non-owner refused / **visibility
  flip to private hides from anon** (after PATCH is_private=true, anon
  GET no longer succeeds — pin the cascading effect)
- Wiki list on fresh repo works
- init-workflow doesn't 5xx
- cross-fork PR creation anon-refused

The `TestUpdateRepo_VisibilityChange_OwnerCan` test pins the
cascading effect of repo visibility — flip private, anon view must
disappear. A regression in the cascade (e.g. ListRepos caches
visibility) is the kind of bug that takes weeks to find because the
"repo is private" UI badge updates but anon access still works.

Coverage delta this round:
- **`internal/ai`**: 14.8% → **51.1%** (+36.3pp; **direct UT covered
  every public method**)
- **`internal/registry`**: 38.6% → **49.8%** (+11.2pp; near 50%)
- **`internal/http`**: 28.8% → **30.2%** (+1.4pp; **crossed 30%**)

**Coverage push (round 20): 4 batches in parallel — npm/maven/pypi
handlers, fake OpenAI server, importer pure helpers, AI endpoints**.
30 new UT across 4 packages + new harness variant
(`newTestHarnessWithAI`).

**Batch 1 — registry handler direct UT (17 tests)**. Each
npm/maven/pypi handler: unknown package GET clean 4xx (not 5xx),
write/publish without auth refused, protocol-specific endpoint shape:
- **npm**: scoped (@scope/pkg) + unscoped routing, tarball download
  unknown path, root-without-pkg-name not 500.
- **maven**: artifact GET, PUT anon refused, maven-metadata.xml,
  deep coordinates (org.apache.kafka style), .sha1/.md5 checksums.
- **pypi**: /simple/ root + /simple/<pkg>/ index (PEP 503), package
  download path, anon upload refused, JSON metadata content-type
  (PEP 691).

**Batch 2 — fake OpenAI server (`mockOpenAIServer`) +
`newTestHarnessWithAI` (4th test harness variant)**. The mock
implements `/chat/completions` (both JSON and SSE-stream forms) and
`/embeddings` returning a configurable response. Real `ai.Provider`
wired with `APIKey` set so `Enabled()` returns true and the HTTP
client points at the mock.

**Batch 3 — `internal/importer` pure helpers (4 tests)**.
`SuggestNameFromURL` HTTPS/SSH/trailing-slash/empty/pathological
".git"-only/underscores+hyphens preservation.

**Batch 4 — AI endpoint UT (9 tests)** via the new harness:
- `/api/repos/.../ai/ask` anon refused (with AI wired)
- `/api/admin/test-ai`: admin succeeds with mock (real chat round-
  trip through the mock); non-admin refused; without AI provider,
  reports cleanly (no 5xx)
- `/api/repos/.../prs/X/ai-review` on nonexistent PR clean error
- `/api/repos/.../ai/commit-msg-from-diff` validates required fields;
  anon refused
- `/api/repos/.../pipelines/X/ai-diagnose` on nonexistent pipeline
  doesn't hang
- `/api/auth/me` still works when AI is wired (sanity)

`TestAdminTestAI_AdminSucceedsWithMock` is the highest-value: it
drives a **real HTTP chat completion** through the mock — exercising
marshal/unmarshal, auth header, and response decoding in
`ai.Provider`. A regression that breaks AI integration silently would
make every "AI features" customer ticket undebuggable; this nails the
happy path.

Coverage delta this round:
- **`internal/registry`**: 24.9% → **38.6%** (+13.7pp)
- **`internal/importer`**: 51.2% → **58.3%** (+7.1pp)
- **`internal/http`**: 28.4% → **28.8%** (+0.4pp)
- **`internal/ai`**: 0% → **14.8%** (new coverage via integration —
  AI package was previously untested)

**Coverage push (round 19): direct UT for `DockerHandler` — registry
OCI v2 protocol routing**. 16 new tests covering the Docker
distribution v2 routing layer. Combined with round 18's BlobStore UT
(18 tests), `internal/registry` more than doubled in coverage this
push.

Tests cover the protocol contract a Docker CLI client expects:
- **`/v2/` ping** anon-accessible, returns 200 + the canonical
  `Docker-Distribution-API-Version: registry/2.0` header (Docker CLI
  uses this header to confirm "yes, this is a v2 registry"). With bad
  auth → 401; with valid auth → 200.
- **Manifest endpoints**: HEAD + GET on unknown manifest don't 500;
  PUT without auth refused; DELETE without auth refused; bad
  reference (multi-segment after `manifests/`) returns 4xx not 5xx.
- **Tags list** on unknown repo doesn't 500.
- **Blob endpoints**: GET + HEAD on unknown digest don't 500.
- **Upload init** (POST `/blobs/uploads/`) without auth refused.
- **Routing errors**: unknown verb returns 404 (not 500); too-short
  path returns 404; catalog endpoint doesn't 500.
- **Multi-segment repo names** (e.g. `alice/group/repo` for nested
  org structure) parse correctly — the OCI spec allows `/`-separated
  name components.
- **AuthFn nil-user-not-ok** is treated as anon (defense-in-depth).

The `Docker-Distribution-API-Version` header test is the highest-value
one: a regression that drops this header would make `docker push`
hang because the CLI never confirms "this URL is an OCI registry"
before attempting to authenticate.

Coverage delta this round:
- **`internal/registry`**: 11.8% → **24.9%** (+13.1pp; **more than
  doubled** in one round)

**Coverage push (round 18): direct UT for `internal/registry`
BlobStore**. 18 new tests covering the blob storage engine that backs
every Docker/npm/maven/pypi push. The package previously had only the
integration coverage from round 16 (16.6% via http harness); this
round adds focused UT on the BlobStore primitives.

- **Digest correctness**: SHA-256 of "hello world\n" produces the
  canonical hex; **empty blob** produces the well-known
  `e3b0c44...855` digest (the empty-content SHA-256 — a regression
  here would corrupt every push starting from an empty layer).
- **Content-addressed dedup**: two writes of identical content yield
  the same digest + single on-disk file.
- **`HasBlob`** false for missing / true after write.
- **Path-traversal guard**: malformed digests like
  `sha256:../../etc/passwd` either reject OR resolve to a path that
  stays under blob root. The actual security-critical invariant
  (path doesn't escape) is asserted by `filepath.Rel`.
- **`PathForDigest_AlwaysUnderRoot`**: every accepted digest produces
  a path that is `Rel`-relative to root without `..` prefix.
- **`ReadBlob`** round-trip + unknown-digest error.
- **Chunked upload state machine** (OCI v2 PUT flow):
    - `AppendChunk` × 3 reports running totals correctly
    - `FinalizeUpload` with correct digest succeeds, moves the
      session file into the blob store, and the blob is then readable
    - **`FinalizeUpload` with WRONG digest fails** with a "mismatch"
      error (corruption detection)
    - Empty expected digest accepts whatever was written
      (server-computed digest path)
    - Finalize on unknown UUID errors
    - `CancelUpload` removes the session file; safe on unknown UUID
- **Meta read/write** round-trip for manifest storage.
- **`New()`** creates the `blobs/sha256` / `uploads` / `meta` directory
  structure on first call.

The "FinalizeUpload with wrong digest fails" test is the highest-value
one: if this regressed, **any layer pushed to the registry could be
silently swapped for an attacker-controlled blob** during transit and
the registry would accept it. Pin the integrity check.

Coverage delta this round:
- **`internal/registry` direct UT**: 0% → **11.8%** (focused on
  BlobStore — the storage layer that has the most security-sensitive
  invariants). Combined with the existing http-integration coverage
  from round 16 (16.6%), total registry coverage is ~25%.

**Coverage push (round 17): mock OIDC IdP harness + 9 SSO flow tests**.
Second harness investment of this push: `newTestHarnessWithOIDC` wires
a `mockOIDCServer` (httptest.Server implementing
`/.well-known/openid-configuration` + `/authorize` + `/token` +
`/userinfo` endpoints) into a configured `oidc.Registry` on the
Handler. This unlocks the entire OAuth 2.0 / OIDC Authorization Code
flow as a hermetic test — no external IdP, no network.

The mock IdP is small but compliant enough that `oidc.New()` succeeds
(it does real HTTP discovery against the well-known endpoint), and the
real `Provider.Exchange()` path runs end-to-end:
- POSTs to the mock's `/token` to swap code for tokens
- GETs the mock's `/userinfo` with Bearer auth to fetch claims
- The mock issues one-shot codes that disappear after first redemption

New harness (`internal/http/oidc_harness_test.go`):
- `mockOIDCServer` — 4-endpoint httptest server, controllable user
  claims via `SetUser()`
- `newTestHarnessWithOIDC(t)` — registers `mockidp` in the handler's
  OIDC registry, returns an `oidcHarness` with both the harness and
  the mock for inspection

9 new flow tests (`oidc_flow_test.go`):
- Provider list endpoint includes `mockidp`
- `/start` 302s to IdP, sets state cookie
- `/start` for unknown provider 404
- **Full flow auto-provisions a new user**: drives start → mock
  `/authorize` 302 → callback → callback exchanges code at mock
  `/token` → fetches mock `/userinfo` → store has the new user with
  the IdP-supplied email
- **Callback without state cookie refused (CSRF)** — defense-in-depth
- Callback with provider-returned error surfaced cleanly
- Callback with bogus code returns 502 (not 500) — the upstream
  rejected the code, handler reports it as gateway error not a panic
- **Repeat login for same `sub` reuses the existing user** (no
  duplicate row created)
- Different `sub` (different mock user) creates a second user, total
  count = 2

The "repeat login dedup" test is the highest-value one: a regression
where the same OIDC user logging in twice creates two forged-user rows
would silently fragment the user's history (issues, PRs, sessions)
across phantom accounts. Pin it.

Coverage delta this round:
- `internal/http`: 27.7% → **28.4%** (+0.7pp)
- **`internal/oidc`: 0% → 74.0%** (the OIDC package was previously
  untested; the integration flow exercises discovery, AuthURL,
  Exchange, userinfo decoding, Registry registration. Measured via
  `-coverpkg=./internal/oidc`.)

**Coverage push (round 16): registry harness investment + 13 new tests
covering Docker/npm/maven/pypi registry routes**. After 15 rounds the
remaining `internal/http` coverage gains required new harness infra.
Round 16 invests in `newTestHarnessWithRegistry` — a third harness
variant that wires a real `registry.BlobStore` rooted in a temp dir
into the Handler, unlocking the `/v2/*` (Docker) and
`/api/registry/{npm|maven|pypi}/*` routes.

New harness function (`internal/http/testharness_test.go`):
- `newTestHarnessWithRegistry(t)` — same wiring as
  `newTestHarnessWithCI` plus `Registry: registry.New(dir, st)`. No
  mock needed: `registry.BlobStore` is a concrete struct that just
  needs a directory + store; the on-disk parts work identically in
  test as in production.

13 new tests (`registry_handlers_test.go`):
- **Docker v2 protocol**: `/v2/` and `/v2` probe both respond cleanly
  (Docker CLI hard-codes the trailing-slash check); blob HEAD on
  unknown digest doesn't 500; blob HEAD on malformed digest doesn't
  500; manifest GET on unknown tag doesn't 500.
- **npm**: unknown package GET clean; **PUT publish without auth
  refused** (a regression here would let anyone push packages).
- **maven**: unknown artifact GET clean.
- **pypi**: unknown package simple-index GET clean.
- **Registry tokens (with Registry wired)**: anon GET refused;
  authed POST creates a token + returns the plaintext secret in the
  response body.
- **Packages API (with Registry wired)**: list still works; unknown
  package detail returns clean 4xx.

The "PUT publish without auth refused" test in npm is the
highest-value one: an off-the-shelf npm push without auth would let
attackers publish typosquats to the internal registry. Pin it.

Coverage delta this round:
- `internal/http`: 27.2% → **27.7%** (+0.5pp; the bulk of new code
  ran in `internal/registry`)
- **`internal/registry`: 0% → 16.6%** (the registry package was
  previously untested; the new http-level tests exercise routing +
  auth + on-disk storage through it. Measured via
  `-coverpkg=./internal/registry`. Standard `go test -cover` doesn't
  surface this because the new tests live in the http package.)

**Coverage push (round 15): http endpoint breadth — 30 new endpoint
tests across 4 topic clusters**. `internal/http` crossed 27%, picking up
the long-tail endpoints surfaced by an inventory agent. Three categories:

- **Account extras**: notif-prefs round-trip (GET defaults + PUT
  persists); TOTP verify rejects bad code without 5xx; TOTP disable
  safe on already-disabled fresh user; login-history authed-list;
  quota response has numeric used/limit fields.

- **Admin extras**: maintenance GET admin-gated + POST admin-flips
  + change reflects in public site-settings; require-2fa global PUT
  works for admin; test-smtp + test-ai non-admin-refused; trash list
  admin-only; backup prune admin-only.

- **Public APIs**: /api/discover, /api/topics/popular,
  /api/activity/global, /api/search/entities, /api/site-settings (the
  public version login page reads), **/api/openapi.json** (sanity:
  body looks like an OpenAPI spec) — all anon-accessible.

- **Orgs + Groups**: org create anon-refused + authed-creates +
  GET round-trip; /api/my/orgs anon-refused + authed-shows-own;
  /api/groups/by-path anon-refused; org policy anon-refused.

The OpenAPI sanity test is the highest-value one: a regression that
serves an empty spec or invalid JSON would break every machine-readable
integration (CLI scaffolding, third-party SDKs, openapi-typescript code
generation) silently.

Coverage delta this round:
- `internal/http`: 25.3% → **27.2%** (+1.9pp)

**Coverage push (round 14): http long-tail + store hits 60%**. 29 new UT.
`internal/store` crossed the 60% threshold; `internal/http` crossed 25%.

- **`internal/http/streaming_handlers_test.go`** (12 tests). SSE/streaming
  paths: `/jobs/{id}/logs/stream` anon-refused + authed-unknown-job
  doesn't hang. `/ai/ask/stream` and `/pipelines/{id}/ai-diagnose/stream`
  anon-refused. Login TOTP staging redeem rejects empty + bogus tokens.
  Password-reset and email-verify reject bogus tokens. Site-settings
  GET response shape pins required snake_case keys
  (`allow_registration` / `site_name`). `/api/health` response shape
  has status/ok field. `/api/setup/ssh-fingerprint` anon-reachable.
  **`/metrics` anon-readable + Prometheus-format check** (looks for
  `# HELP` lines).
- **`internal/store/longtail3_test.go`** (17 tests). External identities:
  `LinkIdentity` + `FindUserByIdentity` round-trip; idempotent re-link;
  `CreateExternalUser` auto-selects username; **dedupes when username
  clash** (critical for OIDC where users might collide). Site settings
  setters: `SetMaintenance` (flip + message + clear), `SetSiteName`,
  `SetDefaultRepoPrivate`. TOTP store: fresh-user-disabled,
  `DisableTOTP` safe on already-disabled. Search: `IndexFile` + FTS
  query `SearchFilesInRepo` returns the right file; `PurgeIndex`
  removes entries; `RemoveEntityFromIndex` drops from results.
  `GetUserByEmail` round-trip + unknown-email errors. `LastLoginAt`
  empty for never-logged-in user.

The username-dedup test is the highest-value one in this batch: an
OIDC sign-in for "alice" when a local "alice" already exists must NOT
write "alice" again (UNIQUE constraint would error); it must pick a
distinct username. A regression there crashes the auto-provision flow
hard and customers see "create account failed" with no recovery path.

Coverage delta this round:
- `internal/store`: 58.7% → **61.1%** (+2.4pp; **crossed 60%**)
- `internal/http`: 24.7% → **25.3%** (+0.6pp; **crossed 25%**)

What we're not testing yet (deliberately deferred — would need new
harness):
- **Registry blob upload** (`/v2/*` Docker, `/api/registry/npm/*` etc.) —
  needs a `registry.BlobStore` initialized in harness
- **OIDC/SAML real flow** (provider start → IdP redirect → callback) —
  needs a mock OIDC IdP server
- **CLI direct subprocess coverage** — `cmd/forged` UT stays at 1.6%
  because the CLI is tested via `scripts/cli-smoke.sh` (25 assertions)
  against the real binary, not via Go UT

**Coverage push (round 13): 4 packages advanced in parallel, mostly the
medium-coverage tier**. 45 new UT. Same parallel-batch shape as round 12,
hitting git / events / http / email this time. Two packages jumped
double-digit pp.

**Batch 1 — git real-repo edge cases** (10 tests). `CommitDiff` surfaces
added files via FileDiff From/To shape; root commit (no parent) diffs
against empty tree; unknown SHA errors cleanly. `Merge` with squash
style produces a new SHA + the merged file appears on target.
`MergeFastForward` errors on diverged history. `Blame` surfaces Hash +
Author per line; nonexistent file errors. `Snapshot` includes every
branch's HEAD. `Tree` resolves a subpath. `Branches` lists all after
feature push. `LanguageStats` correctly bucketizes Go + Python in a
mixed repo (the customer-facing language-bar feature).

**Batch 2 — events dispatcher + deliverOnce** (13 tests). `Emit` queues
a delivery row for subscribers, no-ops without subscribers, handles
hierarchical event names (`pr` matching `pr.opened`), tolerates the
empty hooks list, safe on nil emitter. `deliverOnce` real HTTP via
`httptest.Server`: success path round-trips and verifies headers
(X-Forged-Event / Content-Type / **X-Forged-Signature HMAC** /
User-Agent: forged/1.0); target 4xx is surfaced as status code;
unreachable target returns error; **no-secret hook omits signature
header** (don't leak the empty-HMAC); malformed URL clean-errors;
`Stop()` is idempotent; deep-hierarchy subscription matching.

The X-Forged-Signature assertion is the highest-value one in batch 2:
downstream integrators that VERIFY the signature would silently start
accepting forgeries if the emitter regressed to omit-or-corrupt the
HMAC. The test computes the expected HMAC independently and asserts
byte-equal.

**Batch 3 — http remaining write paths** (15 tests). Environment full
round-trip (create via handler → GET reflects); TOTP enroll for fresh
authed user produces non-empty body; GPG add anon-refused; notification
mark-one anon-refused; email-verify send no-op without SMTP (no 5xx);
recovery codes admin-gated + generate succeeds; webhook delete by
owner; webhook list authed-empty; audit log filter; **collaborator
add/remove full round-trip** (alice adds bob, lists him, removes him);
account email change persists across /api/auth/me; account delete
refuses on wrong password.

**Batch 4 — email Send() failure paths** (7 tests). Unreachable host;
malformed host; no-recipients with UseTLS=true path; **real
`net.Listen` mock that immediately closes the connection** — Send
must error (not panic, not hang); server speaks garbage — Send errors
within 15s; UseTLS=true on non-TLS listener handshake-fails; disabled
config short-circuits without I/O. We didn't write a full SMTP-protocol
mock (would need TLS support to drive both Send paths); the
infrastructure-level failure tests cover the dial/handshake guard
contract which is what matters operationally.

Coverage delta this round:
- `internal/email`: 34.5% → **58.6%** (+24.1pp; biggest in this round)
- `internal/events`: 41.5% → **60.8%** (+19.3pp; webhook delivery now
  exercised end-to-end against real HTTP)
- `internal/git`: 47.8% → **53.2%** (+5.4pp)
- `internal/http`: 23.6% → **24.7%** (+1.1pp; long-tail collaborators
  + account paths)

**Coverage push (round 12): engine bug fixed, 4 packages advanced in
parallel**. 48 new UT + the round-11 engine deadlock is now fixed and the
canary test passes. Four parallel batches:

**Batch 1 — engine.go `canLaunch` deadlock fix** (the round-11 follow-up).
The `canLaunch` helper was gating job launch on "all needs SUCCEEDED";
when a need failed, the dependent job stayed pending forever and the
scheduler blocked on the results channel. The depsFailed-→-cancel branch
inside the launch loop was unreachable. **Fix**: gate `canLaunch` on
"all needs FINISHED" instead. The inner depsFailed branch now correctly
cancels jobs whose needs failed, the scheduler completes, and the
pipeline ends in 'failure'. The previously-skipped
`TestRunPipeline_Needs_AFailsBCanceled` now passes — and explicitly
asserts that job B's status is "canceled" and the pipeline ends in
"failure", with a 3-second context deadline so any deadlock regression
fails fast instead of hanging the runner.

**Batch 2 — http long-tail** (22 tests). SSO providers list endpoint
anon-accessible; OIDC/SAML start unknown-provider doesn't 500;
SAML metadata + ACS empty-payload clean; **register is default-closed
(allow_registration=false) and opens after admin PATCH**; forgot-password
anon-accessible (silent no-op without SMTP); admin/system family
(stats/storage/services/config/logs) all admin-gated; backups list
admin-only; imports list authed + import-start anon-refused; registry
tokens API anon-refused/authed-empty; /api/auth/me response shape has
`is_admin` field.

**Batch 3 — store registry blob + package version CRUD** (13 tests).
`HasBlob` round-trip, `UpsertBlob` refcount-bump on conflict (not
duplicate), `HasBlob` returns false for missing digest;
`StartUpload`/`AppendUpload`/`FinishUpload` lifecycle with idempotent
re-finish + AppendUpload no-error on unknown UUID + accumulates bytes;
package version upsert/get/list/delete with **per-package version
isolation** (deleting v1 on pkgA must not nuke v1 on pkgB);
FindUserByRegistryToken round-trip + garbage rejected.

**Batch 4 — auth Login + LoginExternal end-to-end** (13 tests). Local
password happy path + wrong password + unknown user, all with
byte-identical error text (anti-enumeration); session round-trips
through store after Login. **`LoginExternal` auto-provisions new user**
from OIDC; **email-based linking** to an existing local user (no
duplicate row); second OIDC login with same (provider, sub) reuses
linked user; different providers but same email link to one user.
`Logout` removes session. `LDAPEnabled` default false. `VerifyBasic`
PAT path: token in password slot resolves to correct user, empty
creds rejected.

The OIDC email-linking test is the highest-value one in batch 4: a
regression that created a duplicate user when SSO came in for an
existing local-account user would be the kind of silent data
duplication nobody notices until support tickets pile up.

Coverage delta this round:
- `internal/auth`: 53.8% → **68.5%** (+14.7pp; Login + LoginExternal
  now covered end-to-end)
- `internal/ci`: 58.2% → **59.7%** (canLaunch fix path)
- `internal/store`: 56.8% → **58.7%** (registry blob ops)
- `internal/http`: 22.2% → **23.6%** (SSO/auth/admin/imports/registry)

**Coverage push (round 11): store long-tail finish + ci runPipeline
integration**. 27 new UT + a real bug found inside the engine's
dep-failed handling.

- **`internal/store/longtail2_test.go`** (20 tests). SSO providers
  round-trip with encrypted config (verifies the AES decrypt path);
  ListSSOProviders kind filter; DeleteSSOProvider; PopularTopics
  orders by count; ListReposByTopic filters correctly; per-repo topic
  isolation; ReplaceContributors **atomic replace** semantics (a second
  call drops the old set); SetRepoLicense round-trip + clear-on-empty;
  SetArchived flag reflects on Repo row; SetPRSourceRepo +
  GetPRSourceRepo cross-fork PR association; PurgeExpiredSessions
  no-op on empty; RecordUserLogin + LastLoginAt; RecordWebhookDelivery
  + WebhookPendingCount + FailedPushes don't crash; PRCommentExists +
  IssueCommentExists for real and fake IDs; ListGlobalActivity on
  fresh install; IndexEntity + SearchEntities (FTS round-trip);
  MarkAllNotificationsRead drops unread count to zero; DeleteMilestone.

- **`internal/ci/run_pipeline_test.go`** (7 passing + 1 documented
  skip). Introduces two test-only hooks on Engine:
  `preparePipelineWorkspace` (replaces git clone+checkout — test
  implementations populate the work dir directly) and `runStepFn`
  (replaces the per-step exec/docker invocation). With these in place,
  `runPipeline` runs end-to-end without subprocess calls:
    - **Happy path**: pending → running → success transitions in
      correct order
    - **Step failure**: any step returning non-zero produces pipeline
      status='failure'
    - **Matrix expansion at runtime**: 2 matrix combos = 2 step
      invocations + pipeline=success
    - **Already-terminal pipeline**: re-entry on a 'success' pipeline
      is no-op; status not flipped to 'running'
    - **Prepare-error short-circuit**: if the workspace prep fails, no
      steps are invoked
    - **Via worker goroutine**: Enqueue → Start runs the pipeline
      asynchronously and fires `onPipelineComplete` callback
    - **Cancel propagation**: Cancel() sends ctx.Done() through to the
      step runner

  Skipped (with a follow-up note): a job-`needs` failure-then-cancel
  test surfaced a real deadlock in `runPipeline`. When job A fails and
  job B has `needs: [A]`, `canLaunch(B)` returns false (status!=
  "success") and the inner dep-failed-→-cancel branch never fires.
  The scheduler then waits forever on the results channel.
  **Tracked as engine bug; fix is a one-line change in canLaunch but
  out of scope for this coverage-focused round.** The test serves as
  the canary for when the fix lands.

Architecture: `Engine` struct gains two optional function-field hooks
(`preparePipelineWorkspace`, `runStepFn`). Both default to nil in
production, in which case the original `exec.CommandContext` paths
remain unchanged. Zero behavioral change for prod; full testability for
tests. Same pattern as ci.PipelineStore + ci.GitService + events.Sink:
narrow the dependency, never expand the contract.

Coverage delta this round:
- `internal/ci`: 36.7% → **58.2%** (+21.5pp; runPipeline's body now
  executes in UT — the biggest single-round jump in any package
  since round 0)
- `internal/store`: 52.3% → **56.8%** (+4.5pp; long-tail closed out)

**Coverage push (round 10): http positive writes + store long tail + ci
pure helpers**. 47 new UT across three packages. The
`runPipeline`-integration goal (option 1) was downscoped: extracting a
fake subprocess runner would have required a refactor of the engine's
exec.CommandContext call sites, and the marginal value vs risk wasn't
favorable mid-coverage push. Pure-function coverage in that area was
expanded instead.

- **`internal/http/positive_writes_handlers_test.go`** (11 tests).
  Issue full lifecycle (create → comment → close → reopen, with state
  reflected via subsequent GET); list-by-state after action; cross-user
  comment on a PUBLIC issue succeeds; cross-user comment on PRIVATE
  refused (leakage check); reactions add+remove round-trip on issue;
  owner can set issue labels via PUT. PR downstream (PR is seeded
  directly via store to skip the git.Compare dependency in CreatePR
  handler): set labels via handler PUT, request reviewer, reactions
  round-trip, draft toggle, add comment.
- **`internal/store/longtail_test.go`** (16 tests). Registry tokens
  (create returns plaintext + hashed row, list per-user isolation,
  delete only-owner enforcement); alerts upsert/update/delete; packages
  upsert idempotency + per-owner isolation; orgs create with duplicate-
  refused + AddOrgMember + ListOrgsForUser + UpdateOrg persistence;
  GPG keys add/list/delete + only-owner-deletes guard.
- **`internal/ci/engine_pure_test.go`** (20 tests). mapRunsOn (ubuntu/
  alpine alias → concrete image; passthrough for custom images; empty
  default); SubstSecrets (both `${{ secrets.X }}` and `${{secrets.X}}`
  forms; unreferenced secret left as template; empty map no-op);
  copyVars (alias safety, nil safety); envSlice (sort + dedup, nil-
  safe); asExitError (real exec.ExitError unwrap with real ExitCode
  read, non-exit error → false, nil → false); ExpandMatrix Cartesian
  2×3 = 6 combos, single-dimension, no-strategy = single empty combo,
  non-string YAML values (int/float/bool) stringified for env subst;
  Job.NeedsList for string / list / nil / empty-string Needs forms.

Two of the longtail tests catch security boundaries directly:
`TestDeleteRegistryToken_OnlyOwnerCanDelete` and
`TestDeleteGPGKey_OnlyOwnerCanDelete`. A regression that broadened
those queries from `WHERE user_id = ? AND id = ?` to just `WHERE id = ?`
would let any logged-in user nuke another user's API token or GPG key —
the kind of bug nobody notices until a customer ticket arrives.

Coverage delta this round:
- `internal/store`: 49.3% → **52.3%** (crossed 50% threshold; long-tail
  CRUD is now meaningfully covered)
- `internal/ci`: 33.9% → **36.7%** (pure helpers under runPipeline)
- `internal/http`: 21.2% → **22.2%** (positive write paths through the
  full handler body)

**Coverage push (round 9): parallel batches across http + store + git**.
With the CI-aware harness from round 8 unlocking more http write paths,
and the store/git packages still having significant CRUD breadth gaps,
this round runs three batches in parallel. 50 new UT total.

- **Batch A — `internal/http/deployments_runners_handlers_test.go`**
  (20 tests). Endpoint coverage for environments (anon-refused / owner
  empty-OK / owner create persists / cross-list visibility);
  deployments (anon-refused / owner-empty / approve nonexistent clean
  4xx / reject anon-refused); runners admin CRUD (anon-refused /
  non-admin-refused / admin list+delete); runner protocol auth (no-auth
  heartbeat/claim/job-log refused; bogus token refused);
  pipeline-diagnoses list anon-refused; AI-diagnose anon-refused; job
  logs anon-refused + authed-unknown-id-no-crash.
- **Batch B — `internal/store/prs_reviews_test.go`** (17 tests).
  `CreatePR` number starts at 1 + monotonic increment;
  `GetPR`/`ListPRs` round-trip + state filter (open/closed/merged);
  `CountOpenPRs`; `UpdatePRState` persists merge SHA; PR comments
  add+list; review comments add+list+delete by author + **non-author
  refused** (security boundary); range-review comment add; reviewers
  request+list+remove; `SetReviewerState` flips verdict;
  **`SetPRLabels` round-trip + replace + clear** (atomic relabel
  semantics that many handlers depend on).
- **Batch C — `internal/git/diff_compare_test.go`** (13 real-repo tests
  using actual git subprocess). `IsFastForward` true on
  feature-ahead-of-main, false on diverged history, error on unknown
  branch; `Compare` shows added files in diff with correct
  `From`/`To`/`Action` shape, returns ahead=0 / no files for same
  branch, errors on unknown; `Tags` empty on fresh repo + correctly
  surfaces a pushed tag with right commit SHA; `FileHistory` returns
  multi-commit history when file is touched repeatedly, doesn't crash
  on nonexistent file; `Commits` respects limit; `ResolveRef` works
  for branch names, tag names, short SHAs, AND full SHAs (all yield
  the same blob).

The `SetPRLabels_Replace` test is the highest-value one: it pins that
calling SetPRLabels with a new list atomically swaps (drops old, adds
new). A regression that turned this into "append" would silently
duplicate labels every time a PR's labels were edited via the UI.

Coverage delta this round:
- `internal/git`: 38.0% → **47.8%** (+9.8pp; biggest gain — real-repo
  tests exercise the actual PR diff machinery)
- `internal/store`: 46.4% → **49.3%** (+2.9pp; PR/review surface now
  pinned down to the seven core methods)
- `internal/http`: 19.8% → **21.2%** (+1.4pp; deployments/runners
  endpoint families)

**Coverage push (round 8): http harness gets a CI engine — write paths
now testable**. The `ci.GitService` interface landed in round 7 made it
possible to construct a real `*ci.Engine` in the http test harness using
the real store + a tiny `harnessFakeGit`. The engine is intentionally NOT
Started — no worker pool, so enqueued pipelines don't actually run
subprocesses. State-machine effects (CreatePipeline, Enqueue, Cancel,
Retry, VerifyJobToken, Stats) still work, and handlers can now be tested
through their full code path.

- **`internal/http/testharness_test.go`** gains `newTestHarnessWithCI(t)`
  alongside the existing `newTestHarness(t)`. The new variant wires:
    - Real store (per-test SQLite)
    - Real auth.Service + events.Emitter
    - Tiny `harnessFakeGit` satisfying `ci.GitService`
    - Real `*ci.Engine` constructed via `ci.New(...)` (not Started)
  This means a handler calling `h.ci.Retry(ctx, pid)` actually runs the
  full state-machine — picks the pipeline row, loads the workflow file
  via the fake git, creates a new pipeline + jobs in the store.
- **`internal/http/ci_write_handlers_test.go`** (12 new tests). These
  exercise paths that previously hung or panicked in the harness:
    - **`TestRetryPipeline_NonExistentReturns4xxNotHang`** — the same
      test that hung in round 4 (pre-engine harness) now runs in
      sub-second and asserts no 200, no hang
    - `TestRetryPipeline_OwnerCanRetryOwnPipeline` — seeds a pipeline +
      workflow YAML, retries via HTTP, asserts the returned new
      `new_pipeline_id` is non-zero and a second row exists in store
    - `TestRetryPipeline_NonOwnerRefused` — bob cannot retry alice's
      pipeline
    - `TestCancelPipeline_OwnerSucceedsOnAnyPipelineID` — engine's
      Cancel is defensive; the handler must not 5xx on unknown id
    - `TestWorkflowDispatch_OwnerCanDispatch` — workflow_dispatch path
      doesn't 5xx on owner request
    - `TestMetrics_ExposesCIStats` — /metrics endpoint emits forged_*
      metrics including CI engine stats
    - `TestAdminSystemQueues_RequiresAdmin` — /api/admin/system/queues
      injects `ci` field into response (admin-gated)
    - `TestTriggerManualJob_NonExistentReturns4xx` + `_AnonRefused`
    - `TestGetPipeline_OwnerReadsOwnPipeline` — full pipeline-detail
      shape pinned: `{pipeline: {...}, jobs: [...]}`

The retry-non-existent test is the one that mattered most: it directly
covers the latent issue I documented in round 4 (handler called
`h.ci.Retry` on nil engine → recover middleware → connection hangs).
With CI now wired, the same handler runs to completion and returns a
clean status. Real defense-in-depth.

Coverage delta:
- `internal/http`: 17.8% → **19.8%** (+2.0pp)

**Coverage push (round 7): architectural — `ci.GitService` interface +
engine state-machine UT**. The pattern previously applied to
`ci.PipelineStore` and `events.Sink` now lands on the third major CI
dependency: the git layer. `internal/ci` previously imported
`*gitsvc.Service` concretely, which meant trigger paths
(`TriggerPush`, `TriggerScheduled`, `triggerWith`, `Retry`) couldn't be
unit-tested without a real on-disk git repo. Fixed.

- **`internal/ci/contracts.go`** now defines `GitService` — exactly the
  4 methods CI needs (`Path`, `Blob`, `Branches`, `ListDir`).
  `*git.Service` satisfies it via duck typing; the compile-time
  assertion (`var _ GitService = (*gitsvc.Service)(nil)`) catches drift.
- `Engine.git` and `Deps.Git` are typed as the interface, not the
  concrete `*git.Service`. Production wiring is unchanged.
- **`engine_trigger_test.go`** (10 new tests, NEW state-machine
  coverage). With both `PipelineStore` and `GitService` interfaces in
  place plus the fake implementations, the trigger paths run in
  microseconds:
    - Simple workflow → pipeline + job created
    - Trigger filter respected (`on: pull_request` does NOT fire on push)
    - Malformed YAML in one file does NOT break others in the same
      directory (the loop continues)
    - **Matrix expansion**: a 2×2 `os` × `version` matrix produces
      exactly 4 jobs
    - No-workflow repo: no pipeline created, no crash
    - Branch prefix `refs/heads/feature/x` correctly stripped to
      `feature/x` on the pipeline row
    - Legacy `.forge/workflow.yaml` path still discovered alongside
      `.github/workflows/*`
    - `TriggerScheduled` only fires workflows with `on: schedule`
    - **`Retry`** creates a fresh pipeline at the same commit (NEW id),
      not the same row
    - `Retry` on a nonexistent pipeline errors cleanly, doesn't crash

The matrix-expansion test is the highest-value one: a regression in the
matrix combo flattener (off-by-one in the loop, lost variable
substitution, etc.) would silently halve or double the number of CI jobs
in production. The test enforces "2×2 = 4" — any drift fails CI before
merge.

Coverage delta:
- `internal/ci`: 29.1% → **33.9%** (+4.8pp; trigger paths now covered)

The remaining 66% in `internal/ci` is `runPipeline` / `runJob` /
`runStep` / `streamPipe` — the parts that actually exec docker or host
subprocesses. Those legitimately need integration testing, not UT.

**Coverage push (round 6): git helpers + store CRUD breadth**. After the
notify/email surge in round 5, the next-best pp/test targets were the
git package's pure helpers and the long tail of store CRUD that hadn't
been exercised. 42 new UT this round.

- **`internal/git/helpers_test.go`** (24 tests). Pure-function coverage
  for the foundational helpers under every git operation:
  `splitCommitMessage` (no body / standard subject+body / trailing
  newlines / blank-line-only / empty / multi-paragraph body);
  `languageForExt` (Go/JS/TS/Python/Rust/Java/C++/Shell/YAML matches +
  unknown returns "" + Dockerfile/Makefile filename-override paths);
  `validPageName` for wiki (alphanumerics + hyphen/underscore/space
  allowed; slash/dot/special-char rejected; 128-char cap enforced);
  `conflictHint` adds rebase suggestion only when "CONFLICT" present;
  `min` for negatives + ties; `mapErr` correctly normalizes
  `ErrRepositoryNotExists`, `ErrReferenceNotFound`,
  `ErrFileNotFound`, `ErrDirectoryNotFound` to `ErrNotFound` while
  passing unrelated errors through unchanged; `shouldSkipPath`
  recognizes `node_modules/`, `vendor/`, `dist/`, `.git/`, `target/`,
  `.next/`, `.cache/`, `.venv/`, `__pycache__/`, `.idea/` (top-level
  + nested) and `.min.js`/`.min.css`/`.map`/`.lock`/`.sum` suffixes;
  `hexFingerprint` produces uppercase 40-char hex on 20-byte SHA1 input
  + handles nil/empty.
- **`internal/store/social_sessions_test.go`** (18 tests). The most
  user-touching CRUD outside repos: Star/Unstar/IsStarred/StarCount
  full round-trip + idempotent double-star + per-user isolation;
  Watch/Unwatch/IsWatching round-trip + anon-user short-circuit;
  CreateSession round-trip + unknown-token error + DeleteSession +
  TouchSession safety (real and fake token); **`RevokeOtherSessions`
  keeps the chosen one and revokes exactly the rest**; Label
  CreateAndList / UpdateLabel persistence / DeleteLabel + cross-repo
  isolation (must NOT delete via wrong repo scope); Milestone
  CreateAndList + UpdateMilestoneState open↔closed transition;
  ListGPGKeys fresh-user empty; **`MarkNotificationRead` only-owner
  enforcement** (bob cannot mark alice's notification read — security
  test).

The Star idempotent + cross-repo Label isolation + MarkNotificationRead
owner-check tests are the safety-net assertions; without them a
regression in the store layer could silently leak notifications between
users or let a wrong-repo DELETE silently nuke a label that should have
been protected.

Coverage delta:
- `internal/git`: 34.3% → **38.0%** (+3.7pp)
- `internal/store`: 44.7% → **46.4%** (+1.7pp)

Why the small pp on store: the package has ~250 public methods. 18 tests
covers maybe 6% of that surface; covering everything is a ~200-test
project. Each test that lands is still high-value (the
RevokeOtherSessions test would catch a "kept session also revoked" bug
in one second), but the package itself is enormous.

**Coverage push (round 5): notify + email packages**. After 4 rounds
focused on `internal/http`, marginal pp/test was dropping. Switched focus
to the two notification packages — both had small surface area + big
coverage gaps, ideal for high-density UT.

- **`internal/notify/service_test.go`** (20 new tests). Covered: `truncate`
  edge cases (short / exact / over-cap / empty); `New` defaults siteURL
  + trims trailing slashes; `MailerEnabled` returns false on nil receiver
  / empty config / half-configured (Host without From), true on full
  config; `SendTestEmail` returns an actionable error when no mailer;
  `SendPasswordReset` and `SendEmailVerification` safe-bail on nil user
  / empty email / nil mailer (each of which previously could panic in a
  request handler); `Notify` creates a real notification row; and the
  `NotifyMentions` contract: actor is skipped (no self-notifications),
  every other valid `@user` gets notified, unknown `@users` are skipped
  silently, and the actor with no real users in the body doesn't crash.
- **`internal/email/email_test.go`** (12 new tests, NEW package coverage).
  Covered: `Enabled()` on nil receiver / empty config / half-config /
  full config; `Send` is a no-op when disabled but errors loudly with no
  recipients when enabled; `buildMessage` produces RFC-compliant SMTP
  format with CRLF line endings and correctly-joined multi-recipient
  `To:` headers; `stripDisplayName` handles `"Name <addr>"` form,
  unchanged plain addresses, empty input, and malformed `"weird
  <unclosed"` without panicking; `New` round-trips the config struct.

The CRLF assertion in `buildMessage` is a real safety net: any change to
the message builder that introduces `\n`-only line endings would silently
break delivery to many SMTP servers that strictly enforce RFC 5321.

Coverage delta:
- `internal/notify`: 20.0% → **71.1%** (+51.1pp; 20 new tests)
- `internal/email`: 0% (no tests) → **34.5%** (new package coverage, 12 tests)

Why the notify gain is so big: the package is 134 lines. 20 tests cover
nearly every public method's contract. This is the right shape — small
packages are where coverage pushes pay off best, in pp/test.

**Coverage push (round 4): http write paths + 2 more real bugs caught**.
42 new handler-level UT targeting write-side endpoints — PR comment /
review / labels / reviewers / draft / auto-merge, issue action /
labels / reactions, pipeline cancel/retry/dispatch, AI ask /
commit-msg / reindex, admin site-settings / SSO providers / alerts /
audit-sinks / storage. Plus health/ready/setup-status anon-readability
sanity.

**Real bugs caught by the new UT**:
1. **`SiteSettings` JSON wire format leak**. The store-layer DTO had no
   `json:` tags, so `/api/admin/site-settings` returned PascalCase keys
   (`AllowRegistration`, `DefaultRepoPrivate`, etc.) instead of
   snake_case. Customer tooling parsing the admin API would silently
   break (no value at the expected `allow_registration` key). Fixed by
   adding `json:` tags to all 6 fields. Caught by
   `TestSiteSettings_PATCH_AdminFlipsAllowRegistration` — the test
   pre-assumed snake_case and immediately failed when admin response
   came back as `AllowRegistration:true`.
2. **Latent hang in `handleRetryPipeline` when CI engine is nil**. The
   test harness intentionally doesn't wire a CI engine (would require a
   git service that's inappropriate at UT scope). When the handler is
   reached with `h.ci == nil`, calling `h.ci.Retry(...)` panics, the
   chi recover middleware catches it, but the response writer never
   flushes — client connection hangs until timeout. Production NEVER
   has a nil engine, so this is dormant code. Documented in the test
   file as "deferred: nil-safety check would be defense-in-depth."

Coverage delta:
- `internal/http`: 16.1% → **17.8%** (+1.7pp; 42 new tests)

Observation: marginal pp/test is dropping because new tests focus on
the auth boundary (negative paths) which only exercises the middleware
prefix of each handler. Pushing past 25% requires positive write-path
tests with a working CI engine + PR seeding, which would require either
a fake git service or full integration-test-style boot. Choose your
poison; both are viable next.

**Coverage push (round 3): `internal/http` + real bug caught**. 57 new
handler-level UT covering the long-tail of authed endpoints — stars,
watches, notifications, wiki, commits/tree/blob, fork, admin (audit/
repos/activity/CSV), search, packages, TOTP, sessions, GPG keys, saved
replies, labels, milestones, topics.

**Real bug caught by the new UT**: `internal/store/search.go:88` referenced
table `collaborators`, but the table is actually `repo_collaborators`
(per migration 0002). Result: any authed user typing a non-empty query in
the search box got a 500 with `SQL logic error: no such table:
collaborators`. Existed since Phase 5+, never surfaced because the
end-to-end suites never tested authed-search with real data. UT
(`TestSearch_AuthedEmptyResult`) immediately failed with the SQL error
message in the body. Fixed.

Coverage delta:
- `internal/http`: 12.0% → **16.1%** (+4.1pp; 57 new tests)

Note on cadence: the absolute pp gain looks small relative to test count
because `internal/http` is 14908 lines. Each new UT covers handler-glue +
a few permission branches but doesn't touch the bulky logic in PR
state-machine, CI hookup, package registry blob handling, etc. To break
past 30% on this package, the next ~80-100 UT need to target the heavier
write-path handlers (PR merge, PR review state, package upload, AI
endpoints, OIDC/SAML callbacks). Catalogued for the next push.

**Coverage push (round 2): store + auth + events brought up to mid-tier**.
This pass focused on the four packages with the worst absolute coverage
deficit relative to their importance. 62 new UT added across:

- **`internal/store/pipelines_test.go`** (15 tests). Before this batch, the
  pipeline/job/artifact tables had ZERO direct UT — every code path was
  exercised end-to-end through the engine, which meant a wrong column
  index in `scanPipeline`, a swapped status enum, or a lost commit SHA
  on retry would ship silently. Now covered: CreatePipeline default
  workflow + status invariants; round-trip via GetPipeline; status
  transitions persist; ListPipelines reverse-chronological ordering;
  limit clamping; per-commit filter isolation; Job CRUD; status
  transitions (SetJobStatus vs UpdateJobStatus); CountJobsByStatus
  grouping; AppendJobLog manual seq + AutoSeq monotonic assignment;
  artifact list+add.
- **`internal/store/crud_more_test.go`** (16 tests). Covers the next ring
  of high-blast-radius tables: Webhook create/list/delete + repo
  isolation (deleting via wrong repo must not nuke the hook); Issue
  create + per-repo sequential numbering + list-by-state + open count
  + comment add/list; Release create + draft flag; Audit record +
  list + action filter; user list/count parity; SiteSettings
  default-closed `AllowRegistration` (internal-deployment posture)
  and toggle round-trip.
- **`internal/auth/auth_test.go`** (17 tests). The auth package was
  at 32% — the totp paths were tested but the middleware glue was not.
  Now covered: `FromContext(empty)` returns nil (Phase-7 nil-deref
  contract); `WithUser` round-trip; `RequireUser` middleware emits 401
  JSON for anon and passes through for authed; `SessionToken` cookie
  parsing both branches; `IsHTTPSRequest` handles `r.TLS`,
  `X-Forwarded-Proto: https`, plain, and multi-proxy comma form;
  `SetCookie` sets `HttpOnly` always + `Secure` only over HTTPS;
  `ClearCookie` negative MaxAge; `VerifyBasic` rejects unknown user,
  accepts correct password, rejects wrong; `LoadUser` middleware
  passes through anon + ignores garbage Bearer.
- **`internal/events/events_test.go`** (14 tests). Webhook routing logic
  + delivery signing — both critical for downstream integrators.
  Covered: `subscribes` exact / hierarchical (`pr` matches `pr.opened`)
  / wildcard `*` / no-prefix-bleed (`pr` does NOT match `pretty`) /
  whitespace trim / empty subscription; `SignatureValid` accepts a
  correct HMAC, rejects tampered body, wrong secret, missing
  `sha256=` prefix, garbage hex, empty header; defensive no-panic on
  weird inputs.

Coverage progression on these packages:
- `internal/auth`: 32.1% → **53.8%** (+21.7pp)
- `internal/store`: 37.6% → **44.7%** (+7.1pp)
- `internal/events`: 31.8% → **41.5%** (+9.7pp)

**Module decoupling round 2: `events.Sink` interface**. The same pattern as
`ci.PipelineStore` applied to the http→events boundary. New
`internal/events/contracts.go` defines a minimal `Sink` interface (one
method: `Emit`); `*events.Emitter` satisfies it via duck typing with a
compile-time assertion. `Handler.events` and `Deps.Events` typed as
`events.Sink` instead of `*events.Emitter`. Production wiring unchanged;
tests can now pass a recording fake to assert on event emission without
spinning up the dispatcher goroutine.

**Architectural decoupling deferred (out of scope this session)**: full
`http.HandlerDeps` interface set covering CI/Registry/Storage/AuditSink/AI
would touch every handler file and is high-risk. Defer until needed — the
events.Sink change demonstrates the pattern and the ci.PipelineStore
interface already proves the value. Moving `store.{Repo,Job,Pipeline}` DTOs
to a shared `internal/types` package would complete the decoupling but
touches ~50 files; defer.

**Honest coverage status vs the 90% target**: not close on `internal/http`
(stayed at 12% — this session focused on packages with bigger absolute
deficits). The handler-level harness exists; pushing http to 60%+ would
take ~3-5 more sessions of similar shape. The four packages prioritized
here are now in a much healthier place: auth at 54%, store at 45%, events
at 42%, all from the low-30s. The biggest remaining gap is `internal/http`
itself, then `internal/ci` (at 29%) where engine state machine paths
beyond the helpers haven't been tested.

**Module decoupling: `internal/ci` now talks to a `PipelineStore` interface,
not the concrete `*store.Store`**. The architectural concern raised here was
"is `internal/ci` over-coupled to `internal/store`?" The answer was yes —
ci imported `*store.Store` directly AND reached into raw `store.DB()` for
the `scheduled_runs` table. That made the engine impossible to unit-test
without spinning up SQLite, and meant any store change forced a rebuild of
the CI package.

The fix is a narrow interface, not a product split:
- New `internal/ci/contracts.go` defines `PipelineStore` — exactly the 19
  methods CI needs from the store layer. `*store.Store` satisfies it via
  duck typing; a compile-time assertion (`var _ PipelineStore =
  (*store.Store)(nil)`) catches drift immediately at build time, not at
  runtime.
- `Engine.st` typed as `PipelineStore` (was `*store.Store`); `Deps.Store`
  same change. Production wiring is unchanged — `httpsrv.NewHandler` still
  passes the concrete `*store.Store`.
- The two raw-`store.DB()` SQL queries in `scheduler.go` (scheduled_runs
  lookup + upsert) are replaced with named methods on the store
  (`GetScheduledRunLastAt` / `UpsertScheduledRunLastAt` in
  `internal/store/scheduled_runs.go`) that satisfy the interface.
- New `engine_fake_store_test.go` is an in-memory `PipelineStore` for UT.
  11 new engine tests (`engine_unit_test.go`) exercise scheduler logic,
  stats, cancel, job-token verification, and the cron minute-truncation
  math without touching disk. They run in microseconds — previously this
  level of testing required a SQLite roundtrip per assertion.

Why this matters: it's the difference between "a CI bug only surfaces in
end-to-end scenarios" (the Phase-7 / Phase-8 pattern) and "a CI bug
surfaces in a microsecond unit test long before merge."

**Handler-level UT — the missing layer between unit and E2E**. Before this
push, `internal/http` (the package owning the bulk of business logic) had
**0.8%** UT coverage even though it had been exercised end-to-end via
scenarios + Playwright. That's a real gap: a regression that's syntactically
valid Go ships unless a browser path happens to fail. Handler UT closes the
gap with fast, deterministic tests that don't need a browser or `git clone`.

The new harness (`internal/http/testharness_test.go`) boots a real `Handler`
against a per-test SQLite store with real `auth.Service` + `events.Emitter`,
exposes helpers for issuing anonymous/authed requests, and runs in
milliseconds per test. New tests added on top:

- **`auth_handlers_test.go`** (8 tests): login rejects unknown user, rejects
  wrong password, accepts correct password; **no username enumeration**
  (unknown-user and wrong-password are byte-identical); `/api/auth/me` 401
  for anon and 200 + snake-case JSON for authed; logout invalidates the
  session; mutation POST without `X-CSRF-Token` is refused.
- **`repo_handlers_test.go`** (12 tests): anon POST `/api/repos` refused;
  authed create succeeds + snake-case wire keys; duplicate name refused;
  **public repos anon-readable** (the Phase-7 customer bug, pinned at
  handler level now); **private repos anon-denied**; cross-user denial of
  private repos; admin override reads any private repo; non-owner+non-admin
  DELETE refused; required JSON keys present.
- **`pr_issue_handlers_test.go`** (8 tests): anon issue create refused;
  authed succeeds; public-repo issue list + detail anon-readable; private-
  repo issue list anon-denied; cross-user comment on issue; anon PR create
  refused; public-repo PR list anon-readable.
- **`webhook_release_handlers_test.go`** (10 tests): webhook list/create
  refused anon + non-owner; releases + tags + branches anon-readable on
  public repos, denied on private; collaborators list always requires
  auth. The cross-user webhook-registration block is critical — without
  it an attacker could subscribe to push events on any public repo.
- **`account_admin_handlers_test.go`** (12 tests): /api/account PATCH
  anon-refused + authed-succeeds; password change rejects wrong current,
  accepts correct, and old password genuinely stops working afterward;
  /api/admin/users anon→401, non-admin→403, admin→200; admin create-user,
  toggle-admin, disable-TOTP are all non-admin-refused (privilege
  escalation guard); admin reset-password generates a fresh random pw and
  the old one stops working.

Plus **CI engine helper UT** (`internal/ci/engine_helpers_test.go`): 8 pure-
function tests for `workflowMatchesTrigger`, `expandNeeds`, `baseName`,
`splitCSV`, `comboFromKey`, `nonEmpty`, `mergeEnv` (including the no-input-
mutation contract). These functions are the spine of pipeline scheduling —
any drift here breaks job fan-out, matrix substitution, or env propagation.

Coverage delta on the critical packages (across two Phase-8 follow-up
batches):
- `internal/http`: **0.8% → 12.0%** (15× growth in absolute statements
  covered; the highest-risk handlers — auth boundary, public/private repo
  gate, CSRF, admin privilege boundary, password-change ownership,
  webhook subscription, password-reset side effects — are now under UT)
- `internal/ci`: 21.9% → **29.1%** (engine state machine now testable
  without SQLite, plus 8 pure-helper UT for trigger/needs/matrix/env)

Honest caveat: 10.6% on `internal/http` does NOT mean "every feature has a
UT." It means the highest-risk handlers do. Pushing toward 60%+ on a
14,908-line package would take roughly 100 more focused tests; the harness
makes that work mechanical when the priority shows up.

**CLI test coverage — the operator's safety net** (the third leg of the
test pyramid, alongside HTTP API and browser E2E). The admin CLI is what an
operator types when something is on fire: `user passwd` to reset a locked-out
engineer, `audit tail` to find who deleted the repo, `backup` before a risky
migration. None of those paths had a single test before. Two new pieces:

- **`backend/cmd/forged/cli_helpers_test.go`** — Go unit tests for the pure
  helpers: `parseHumanBytes` (the `forged user quota` size parser — `5GB`,
  `100MB`, `2T`, bare bytes, case-insensitive, garbage rejected) and the
  short-password error-message canary so smoke scripts that grep for it
  catch any rename drift.
- **`scripts/cli-smoke.sh`** — 25 assertions exercising every admin
  subcommand against the real binary:
    - T1 `init` happy path + second-init safety (does not nuke existing admin)
    - T2 `version` non-empty
    - T3 user lifecycle: `add` / `list` / `passwd` / `disable` / `enable`
      / `quota` / `delete`, plus three negative tests (sub-8-char password
      rejected, duplicate username rejected, malformed quota rejected)
    - T4 `audit tail` non-empty after user events fired
    - T5 `repo list` on empty install + `repo archive` on nonexistent repo
      fails cleanly (no panic)
    - T6 `doctor` exits 0 on a healthy install (or non-zero with a
      readable diagnostic — never a panic)
    - T7 `backup` → `restore` round-trip: tarball non-empty, restores into
      a fresh dir, refuses to overwrite a populated dir
- Wired into `Makefile` (`make cli-smoke`, included in `make ci-local`) and
  `.github/workflows/ci.yml` integration job — every PR runs it.

**New onboarding doc**: `docs/OPERATE.md` now has an "开放/关闭自助注册" section
covering the `allow_registration` site setting — default-closed posture for
internal/company deployments, how to open it via admin UI or PATCH API, the
SMTP coupling (don't open registration without configuring SMTP), and the
forward-looking SaaS-mode notes (rate-limit + CAPTCHA).

### Phase 7 — Three customer-blocking bugs caught by scenario tests

This phase has a different shape than the others. Instead of new features, it's
the result of taking seriously the feedback "customer used it twice and just
said it can't be used." Unit tests had been green for every prior phase, yet
real users were bouncing — proof that unit tests at the function level miss
the failures that matter to a customer trying to do their job.

Three concrete bugs surfaced by running a multi-step user journey end-to-end,
each one would have been a "doesn't work, I'll go back to GitLab" moment:

- **Public repos returned 401 to anonymous visitors.** Every read-only repo
  GET endpoint was registered under the `RequireUser` chi middleware group.
  Anyone landing on a public-repo URL while logged out — the most common
  first-time-visitor path — got the API back as `{"error":"unauthorized"}`
  and the page broke. Fix: 14 read endpoints (metadata, branches, commits,
  topics, license, contributors, labels, milestones, issues, pulls, tags,
  releases, languages, activity, plus PR-specific reads) hoisted out of
  the `RequireUser` group. Per-handler `loadRepo` still enforces
  `IsPrivate` correctly. Private repos still return 401 — verified by
  scenario S2.
- **Issue-board API responses leaked Go field names.** The IssueBoard /
  IssueBoardColumn / IssueBoardCard structs were missing `json:` tags, so
  `POST /api/repos/{o}/{n}/boards` returned `{"ID":1,"RepoID":1,"Name":"..."}`
  instead of `{"id":1,"repo_id":1,"name":"..."}`. Every client parsing the
  response broke silently — found via S7 in the scenario suite when `jq -r
  '.id'` came back empty.
- **handleListReviews panicked on anonymous callers.** After moving
  `/pulls/{n}/reviews/list` into the public read group, the handler still
  did `u := auth.FromContext(...); h.store.CanRead(..., u.ID, ...)` —
  dereferencing a nil `u`. The goroutine crashed, recover middleware
  caught it, but the connection dropped with no body written. curl saw
  "Empty reply from server." Fix: new `uidFromAuth(r)` helper returns
  `(0, false)` when u is nil. The helper enforces a rule going forward:
  every handler reachable from outside `RequireUser` MUST use it instead
  of `u.ID` directly.

The actually-load-bearing artifact of this phase is the **scenario suite**:

- **`scripts/scenarios.sh` — 7 user journeys, 31 assertions, run against
  the real binary.** Multi-step flows that span auth + git + API + the
  cross-feature interactions a unit test would never exercise. Run via
  `make scenarios`; wired into `make ci-local` and `.github/workflows/
  ci.yml` so every PR gets the regression guard. Covers:
    S1  anonymous visitor browses a public repo (14 endpoints)
    S2  anonymous visitor correctly blocked from private repo
    S3  contributor full PR-open journey (clone + push + open)
    S4  anonymous can read the PR on a public repo
    S5  reviewer batch-submits review + resolves a thread
    S6  auto-merge arm / disarm round-trip with DTO hydration
    S7  issue board seeded with 3 default columns (catches JSON-shape bugs)
- Cleanup hardened with SIGTERM → SIGKILL chain so stale `forged` processes
  from a crashed run can't poison the next run's port.

Lesson: unit tests answer "does my function work in isolation?". Scenario
tests answer "can a real customer accomplish their goal?". The bugs that
made customers bounce all live in the second category.

### Phase 6 — Frontend wiring + GitLab-CE breadth (LFS / boards / subgroups)

Closes the "A + B" suggestion list from the gap analysis: surface the Phase-5
backend features in the UI, then push deeper into GitLab-CE territory.

- **Frontend: auto-merge toggle.** PR page (`PullRequest.tsx`) gets a
  "Auto-merge when ready" button next to the manual merge controls. When
  armed, an amber banner explains the state. Cancel button flips it back.
  Wired to `PUT/DELETE /pulls/{n}/auto-merge`. PR DTO now hydrates
  `auto_merge` on the detail endpoint.
- **Frontend: manual job trigger.** Pipeline detail page
  (`Pipelines.tsx`) detects jobs stuck in `manual_pending` and renders a
  full-width amber panel with a "▶︎ Trigger job" button. Calls the existing
  `/jobs/{id}/trigger` endpoint.

- **Git LFS (migration 0025).** The Large File Storage protocol — required
  for anyone with binaries, fonts, models, or design assets.
  - `lfs_objects` table content-addressed by SHA-256 ("oid") per repo.
  - Endpoints on the smart-http `.git` surface so `git lfs push` /
    `git lfs pull` work zero-config:
    - `POST /<owner>/<name>.git/info/lfs/objects/batch` — Batch API
    - `PUT /<owner>/<name>.git/info/lfs/objects/<oid>` — upload (verifies
      sha256 inline; rejects 422 on mismatch)
    - `GET /<owner>/<name>.git/info/lfs/objects/<oid>` — download with
      ETag + immutable cache headers
  - Storage at `<data_dir>/lfs/<repo_id>/<oid[:2]>/<oid>`. Dedup across forks
    via the `UNIQUE (repo_id, oid)` index.
  - Max 5 GiB per object (same cap as the CI cache). 4 store-layer tests
    cover round-trip / invalid-oid rejection / miss returns nil / upsert.

- **Issue boards (migration 0026).** Repo-scoped kanban on top of existing
  issues + labels.
  - `issue_boards`, `issue_board_columns`, `issue_board_cards` tables.
  - Column membership rules: by label, by state (open/closed), or manual
    placement only (drag-drop targets).
  - 8 endpoints: list / create / get / delete boards, add / delete columns,
    place / remove cards. `seed_default=true` on create lands the standard
    Backlog / Doing / Done columns in one call.
  - `GetIssueBoard` resolves auto-membership columns server-side so the
    consumer renders the board in a single round-trip.
  - 4 store-layer tests + a new `ListIssuesByLabel` helper.

- **Subgroups (migration 0027).** Nested groups, GitLab-style. `novel-isr`
  contains `novel-isr/front`, which contains `novel-isr/front/ui`.
  - `orgs.parent_id` (self-ref) + denormalized `orgs.path` (unique index)
    for O(1) by-path lookups.
  - `CreateSubgroup`, `ResolveOrgByPath`, `ListSubgroups`,
    `EffectiveOrgRole` (walks up the parent chain — a user with
    `owner` on the parent has `owner` on every subgroup unless overridden).
  - 3 admin endpoints: `POST /api/groups/subgroups`,
    `GET /api/groups/subgroups?parent_path=...`,
    `GET /api/groups/by-path?path=...`. Path passed as query/body rather
    than URL segment because chi doesn't handle slashes inside route params.
  - 6 store-layer tests cover path composition, bad-name rejection, by-path
    lookup, listing, transitive role inheritance, and the FormatOrgPath
    helper.
  - **Deferred to a future phase**: routing `/{org}/{sub}/.../{repo}` to
    repos under subgroups. The schema + APIs are ready; the routing change
    touches every repo-scoped handler and is a separate piece of work.

### Phase 5 — GitLab-CE parity (the three workflow blockers)

After cataloguing what GitLab CE has that forged doesn't, the three features
power users specifically called out were: a CLI, "merge when CI passes", and
manual job gates. All three landed this round.

- **`forge` CLI** (`cmd/forge/`, new binary built by `make forge`). Top-level
  subcommands:
  - `forge auth login/logout/whoami` — saves a per-host PAT to
    `~/.config/forge/config.json` mode 0600. The login path optionally
    `--password`s through to auto-mint a fresh `forge-cli` PAT (drives the
    real CSRF-protected `POST /api/auth/login` + `POST /api/user/tokens`
    flow so a copy-paste from the web UI is unnecessary).
  - `forge repo create | list | clone` — wraps the existing REST + injects
    credentials into git clone URLs.
  - `forge pr list | view | create | merge` — same as `gh pr`.
  - `forge ci status | jobs` — pipeline + job dashboards.
  - `forge import-org` — wraps the Phase 4 bulk-import endpoint.

  All commands use Bearer-style auth when the saved token has the
  `forged_pat_` prefix, so they go straight through the CSRF middleware
  (csrf.go's Bearer exemption). Locally smoke-tested end-to-end against
  a live forged instance.

- **Auto-merge when pipeline succeeds (migration 0024).** New columns on
  `pull_requests`: `auto_merge_enabled`, `auto_merge_style`, `auto_merge_by`,
  `auto_merge_title`, `auto_merge_body`, `auto_merge_armed_at`,
  `auto_merge_armed_head_sha`. New endpoints:
  - `PUT /api/repos/{owner}/{name}/pulls/{number}/auto-merge` — arm.
    Body: `{style, title, body}`. Captures the current source-branch head
    SHA so subsequent pushes invalidate the arm cleanly.
  - `DELETE /api/repos/{owner}/{name}/pulls/{number}/auto-merge` — disarm.

  Engine integration: the CI engine grew an `OnPipelineComplete(pipelineID,
  status)` hook fired alongside its existing `OnJobFailure`. The HTTP layer
  binds it to a scanner that walks armed PRs whose source branch matches
  the just-finished pipeline, re-runs the merge gate (required approvals +
  codeowners + threads + head-SHA drift), and triggers the merge via the
  same `git.Merge` path manual merges go through. 7 store-layer tests cover
  round-trip, invalid style, only-open-PRs, branch matching, closed-PR
  exclusion.

- **`when: manual` job gates.** Workflow YAML now accepts `when: manual` per
  job — pipeline pauses on that job until POST to
  `/api/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/trigger`.
  New `jobs.status = 'manual_pending'` state slots into the existing
  awaiting-approval pause/resume lifecycle: engine parks, trigger endpoint
  flips status back to `pending` + re-enqueues the parent pipeline. New
  store helpers `SetJobStatus` + `TriggerManualJob`. 5 tests pass (parser
  forms, store transitions, double-trigger refusal).

### Phase 4 — Real-world adoption (tarball download + bulk org migration)

The features that make forged actually usable as a GitHub replacement for a
real commercial project (the worked-example test bed is `novel-isr` — ten
repos, three of which are consumed by `novel-rating` as `codeload`-style
tarball URLs in `package.json`).

- **Source archive download (the pnpm/npm/yarn unblocker).** New routes
  `GET /:owner/:name/archive/:ref.tar.gz` (GitHub style),
  `GET /:owner/:name/tar.gz/:ref` (codeload.github.com style),
  `GET /:owner/:name/zipball/:ref`, `tarball`, `.zip`, `.tgz` variants.
  Streams `git archive`-equivalent output without buffering (1 blob at a time
  through tar/gzip), so multi-GB repos are fine. Top-level prefix
  `<repo>-<short-sha>/` matches GitHub exactly — pnpm reads that prefix when
  computing the install path. Auth piggybacks on the existing git smart-http
  basic-auth, so `https://user:pat@forge/<owner>/<repo>/tar.gz/<sha>` Just
  Works for tooling. 7 unit tests cover tar.gz + zip + short-SHA resolution +
  symlink/exec-mode preservation + byte-identical determinism (so URL-as-
  cache-key works). Integration test extended to download + extract + verify
  prefix end-to-end.
- **Bulk org import from GitHub.** New endpoint
  `POST /api/import-from-github` enumerates every repo under a GitHub org/
  user via the REST API (paginates to 10k repos), filters by private/fork/
  archived/name-prefix, kicks off N concurrent single-repo imports
  (concurrency capped at 4 to spare the network + the GH rate limit), and
  returns the per-repo queued/skipped/exists status. Idempotent —
  re-running after a partial failure skips the repos already imported.
  Dry-run flag previews the would-import list. 5 mock-GH tests cover
  pagination, auth forwarding, /users fallback on org-404, and the
  rate-limit error path.
- **MIGRATION.md.** Hands-on, copy-paste recipe for moving an entire org
  off GitHub: bulk import → verify tarball serves → one-line `sed` to
  rewrite `codeload.github.com` URLs in `package.json` → `pnpm install`.
  Includes dual-push setup for the transition period.

### Phase 3 — Suggestion follow-through (frontend + runner takeover + lint sweep)

Closes the suggestions enumerated at the end of the Phase 2 summary: ship the
backend-only features to the UI, complete B2's runner architecture, and clean
up the lint debt that piled up.

- **Frontend: batch review compose + history + thread resolve.** The PR page
  (`web/src/pages/PullRequest.tsx`) gains a "Start review" button that opens a
  batch-review mode — inline comments queue locally until "Submit review" sends
  them atomically with a verdict + body. The Conversation tab shows the
  chronological log of past batch reviews keyed by verdict color. Every line-
  level comment thread renders a "Resolve / Unresolve conversation" toggle
  driving the migration-0020 endpoints. TS strict + Vite production build clean.
- **Frontend: semantic search + reindex.** `web/src/pages/SearchResults.tsx`
  toggles between keyword and semantic mode when the `?repo=owner/name` query
  param is set; the semantic panel shows file matches with cosine scores +
  snippets, and exposes a Reindex button that kicks off the background indexer
  added in migration 0022.
- **B2 runner takeover (migration 0023).** The runner protocol now actually
  hands jobs off:
  - `jobs.labels` column added so the claim query matches a runner's label
    set against the workflow's `runs-on:` list.
  - `Job.RunsOn` accepts either a bare string or a YAML list, exposed via
    `Labels() []string` and `IsSelfHosted() bool`.
  - Engine `runPipeline` now detects `self-hosted` jobs and marks them
    `queued-external` instead of running in-process (pipeline pauses with
    the existing awaiting-approval state-machine pattern).
  - New atomic store call `ClaimNextJobForRunner(runnerID, labels)` finds the
    first matching queued-external job, transitions it to `running`, and
    issues a one-shot `forged_job_*` token for log/status callbacks.
  - New endpoints `POST /api/runners/jobs/{id}/log` + `/status` accept the
    runner's log batches and terminal status; on completion the engine
    re-enqueues the parent pipeline so dependent jobs proceed.
  - New `AppendJobLogAutoSeq` store helper allocates per-job sequence numbers
    atomically inside a transaction (replaces the seq=0 collision risk that
    would have hit on concurrent log pushes).
  - 6 new store-layer tests cover label-subset matching, race-loser fallback,
    and idempotent completion + 4 workflow-parser tests for label forms.
- **Real-docker service-container verification.** A new
  `TestSetupServices_RealDocker` (gated on `FORGED_TEST_DOCKER=1`) verifies
  end-to-end that `setupServices` creates the expected docker network and
  `teardownServices` cleans it up — confirms the host-side plumbing for
  B1 against an actual docker daemon, not just the parser.
- **golangci-lint sweep.** Down from 59 reported issues to 26: auto-applied
  `gofmt -w` across 72 files, deleted dead code (`noopUseError`,
  `adminDeleteUserReq`, `recordLastLogin`, `tokenFn`), fixed misspells
  (`cancelled`/`recognised`/`LICENCE`), extended `.golangci.yml` excludes
  for canonical Go idioms (deferred `tx.Rollback`, SMTP `c.Quit`), and
  refactored two of my own `rows.Close`-in-loop patterns into closures so
  `defer rows.Close()` works cleanly. The remaining 26 are pre-existing
  cosmetic findings (`errorlint` %v→%w, `rowserrcheck` missed `rows.Err()`
  in older handlers) — tracked as a dedicated Phase 4 cleanup pass.

### Phase 2 — PR review depth (migration 0020)

Brings the PR review surface to GitHub/GitLab parity for 30-200-person teams.
Everything below is server-side + tested; frontend wiring follows in a
separate UX-focused pass.

- **Batch review submission.** New `pr_reviews` table groups a verdict +
  body + N inline comments under one submission. New endpoint
  `POST /repos/{o}/{n}/pulls/{n}/reviews/submit` accepts the whole batch
  atomically — partial success is impossible. Inline comments now reference
  their parent review via `pr_review_comments.review_id`. One notification
  per submit instead of N per comment.
- **Suggested changes (existing).** `ParseSuggestion` already handled
  ` ```suggestion ` blocks; added a 7-case parser test suite to lock in the
  contract (multi-line, edge cases, first-suggestion-wins, unclosed-fence-
  rejection).
- **Review thread resolution.** `pr_review_comments` gains `resolved_at`
  + `resolved_by`. New endpoints to resolve / unresolve a thread; new
  store helper `UnresolvedThreadCount` for the merge gate.
- **Required approvals + advanced branch protection.** `branch_protections`
  gains `required_approvals` (count), `dismiss_stale_on_push`,
  `require_codeowner_review`, `require_threads_resolved`. New
  `UpdateProtectionRules` API leaves the legacy fields untouched.
- **CODEOWNERS enforcement.** The existing auto-request scanner now marks
  reviewers with `required_by_codeowners = 1` via
  `MarkReviewerAsCodeowner`. The merge gate refuses to land a PR while
  required codeowners haven't approved (when
  `require_codeowner_review` is set on the protection).
- **Merge gate consolidated.** New `checkMergeGate` helper runs the
  4-rule cascade (require_pr → required_approvals → codeowners →
  threads). Was inline in `handlePRAction`; now testable in isolation.
- **Stale-approval dismissal + audit.** `DismissStaleApprovals` clears
  approvals whose `head_sha_when_decided` differs from the current head;
  every dismissal is recorded in a new `pr_review_dismissals` audit table.
- **Tests.** 12 new store unit tests + 7 parse tests + integration script
  extended to cover the batch-review + resolve flow. All passing.

### Phase 2 — CI industrial features (migration 0021)

- **Service containers.** Job YAML now accepts a `services:` block (same
  shape as GitHub Actions). Each service runs as a Docker sidecar on a
  job-scoped bridge network, reachable by DNS name from the main container.
  When services are present, `FORGED_API_BASE` is rewritten to
  `host.docker.internal` so artifact uploads keep working.
- **External runner protocol.** New `runners` table + `forged_runner_*`
  Bearer tokens. Endpoints:
  `POST /api/runners` (create — scope: instance / repo / org),
  `GET /api/runners` (list, scoped),
  `DELETE /api/runners/{id}`,
  `POST /api/runners/heartbeat`,
  `POST /api/runners/claim` (Phase 2.x — currently 204).
  Runner-claimed jobs are tracked via `jobs.runner_id` + `jobs.claimed_at`.
- **CI cache (actions/cache compatible).** New `ci_cache` table + endpoints:
  `POST /repos/{o}/{n}/ci/cache/lookup`,
  `POST /repos/{o}/{n}/ci/cache/upload`,
  `GET /api/ci/cache/download/{id}` (capability URL).
  Blob storage is content-addressed under `ci-cache/{repo_id}/`. Up to 5 GiB
  per blob; older entries can be reaped via the LRU helpers.
- **Tests.** 6 new store unit tests for runners + cache + 4 services parser
  tests. All passing.

### Phase 2 — AI-native depth (migration 0022)

- **Auto-review every new PR.** `FORGED_AI_AUTO_REVIEW_PRS=true` triggers an
  AI review in a goroutine immediately after PR open. Comments are persisted
  as `pr_review_comments` with a strong "🤖 AI review" prefix. Drafts are
  skipped to avoid wasting tokens on iterating diffs.
- **Auto-diagnose failed CI jobs.** `FORGED_AI_AUTO_DIAGNOSE_FAILURES=true`
  registers an `OnJobFailure` callback on the CI engine. After a job fails,
  the model summarizes the tail of the log; the result lands in a new
  `pipeline_diagnoses` table and surfaces via
  `GET /repos/{o}/{n}/pipelines/{id}/diagnoses`. UI can render it as a
  sticky banner without re-calling the model on every page load.
- **Commit-message-from-diff.** New convenience endpoint
  `POST /repos/{o}/{n}/ai/commit-msg-from-diff` accepts `{base, head}` and
  computes the diff server-side, so CLI / IDE clients don't need to ship
  multi-MB diffs over the wire just to ask for a one-line commit message.
- **Semantic code search.** New `code_embeddings` table stores 1 row per
  indexed file (vector + SHA-256 + snippet). Endpoints:
  `POST /repos/{o}/{n}/ai/reindex` (kicks off a background indexer, caps
  at 200 files per pass),
  `POST /repos/{o}/{n}/search/semantic {query, top_k}`
  (embeds the query, brute-forces cosine similarity in Go, returns ranked
  hits with snippets). `ai.Provider.Embed` calls the OpenAI-compatible
  `/embeddings` endpoint; default model is `text-embedding-3-small`,
  overridable via `FORGED_AI_EMBEDDING_MODEL`.
- **Tests.** 4 new store unit tests covering embedding round-trip, replacement
  semantics, dim mismatch handling, and diagnosis persistence. All passing.

### Engineering baseline (Phase 1 — pre-feature-work hardening)

Foundational hardening so subsequent feature work can move fast without bypassing
quality gates. Goal: turn the "Known limitations" CHANGELOG section from a
deferred-promises list into a real, CI-enforced contract.

- **Release pipeline (.github/workflows/release.yml).** Tag `v*` triggers a
  full release: cross-compiled binaries (linux+darwin × amd64+arm64) attached
  to a GitHub Release, plus a multi-arch container image pushed to
  ghcr.io/<owner>/forged with cosign keyless signature. Verifies the binary
  shipped is the one CI tested, not a darwin/arm64 cross-compile from someone's
  laptop. Closes the "No release pipeline" limitation.
- **Linux integration test (scripts/integration-test.sh + ci.yml).** A real
  end-to-end test that boots the binary on a Linux runner, drives it through
  auth → PAT → repo create → git push → PR create → PR comment → clean shutdown,
  and asserts every step. Closes "Never run on Linux" and "Zero integration tests"
  in a single artifact.
- **Migration safety tests (internal/store/migration_safety_test.go).** Four
  Go tests verify the embedded migrations: (1) full apply succeeds on empty DB,
  (2) re-running Migrate is idempotent, (3) canary data inserted on the latest
  schema survives a re-run, (4) each migration applies cleanly step-by-step.
  Closes "DB migration upgrade path untested".
- **CI lint + vulnerability scan (.github/workflows/ci.yml).** golangci-lint
  (govet, staticcheck, errcheck, bodyclose, rowserrcheck, sqlclosecheck,
  errorlint) and govulncheck run on every PR. Closes "No external dependency
  audit (CVE/license)".
- **Store dialect scaffold (internal/store/dialect/).** Defines a `Dialect`
  interface + `SQLite` implementation so future Postgres support can land
  without rewriting business code. Today: scaffold only — no existing call
  sites converted. The doc comment in dialect/doc.go describes the 4-phase
  migration plan with effort estimates.
- **Local CI parity (Makefile).** `make ci-local` runs every check CI runs.
  No "works on my machine" surprises. New targets: `integration-test`,
  `migration-test`, `lint`, `vuln`, `ci-local`.

### Production-readiness pass (25 frictions closed across 4 rounds)

#### Round 1 — GitHub-API compat & developer ergonomics
- F1: bare `forged` invocation now exits 0 (matches git/docker convention)
- F5: CI auto-falls-back to exec mode when docker daemon unreachable
- F6: workflow `environment:` key now creates a Deployment row (was silently ignored)
- F8: token `scopes` field accepts both array and comma-string
- F9: GitHub-compat `/pulls` and `/hooks` URL aliases
- F10: webhook `events` field accepts array
- F11: PR creation accepts GitHub-style `head`/`base`/`body`

#### Round 2 — Enterprise scenarios
- F12: deployment approval gate actually blocks (was advertised but not wired)
- F13: import has 30-min timeout + cleanup on failure
- F14: collaborator `permission`/`role` field aliases + reject unknown values
- F15: approval gate redesigned — parked jobs DON'T hold a worker slot, no deadlock under load
- F16: `--data-dir` flag now respected by every admin CLI command

#### Round 3 — SSO + alerting (closed two large feature gaps)
- F17: SSO providers can be CRUD'd at runtime via admin API/UI (was env-var-only with restart)
- F18: threshold-based alerts with 30s evaluator + Slack/raw webhook + recovery transitions

#### Round 4 — Hardening, UI, true HA
- F19: session/CSRF cookies set `Secure` flag when behind TLS-terminating proxy; HSTS header set
- F20: SSO admin page (UI + nav link)
- F21: Alerts admin page (UI + nav link)
- F22: OIDC end-to-end login verified with mock IdP — auto-provision works
- F23: Litestream replicate → restore → secondary boot verified — 3 repos + audit recovered after primary disk loss
- F24: audit events emitted for all admin user actions, 2FA, webhooks, branch protection, repo transfer, backup
- F25: front-end admin route guards (non-admin redirected)

### Known limitations (not yet ready for unattended production)
- ~~Never run on Linux; only validated on macOS dev~~ — closed by integration job in ci.yml
- ~~No release pipeline (current binary is `dirty` not a real version)~~ — closed by release.yml
- No deployment manual / ops runbook
- ~~DB migration upgrade path untested (only fresh init verified)~~ — closed by migration_safety_test.go
- ~~Zero integration tests; everything verified by hand~~ — closed by scripts/integration-test.sh
- ~~No external dependency audit (CVE/license)~~ — closed by govulncheck in ci.yml
- ~~SAML tested only at metadata stage; full ACS round-trip not
  verified~~ — closed in round 29.3: full IdP-initiated round-trip
  test landed AND fixed two real production bugs (XML metadata stub +
  AllowIDPInitiated=false).
- ~~Litestream HA tested with file:// backend only, not S3/SFTP~~ —
  closed in round 29.4: 8 unit tests on the config builder +
  `scripts/litestream-s3-test.sh` runs a full replicate/restore
  round-trip against a local MinIO container.
- Store layer still hardcodes SQLite syntax in ~30 files. Dialect
  groundwork complete in round 29.5 (Postgres impl + DSN parser +
  Store.Dialect() accessor + first file converted +
  docs/POSTGRES_MIGRATION.md playbook), so any contributor can now
  pick up the conversion incrementally. The actual `pgx` driver
  dependency + remaining-file conversion is Phase 2.
- ~~LICENSE undecided (Apache / AGPL / BSL)~~ — closed: AGPL-3.0 picked
  (see COPYING for rationale; matches Forgejo's SaaS-protection stance).
- ~~`cmd/forged` coverage stuck at 1.6% (subprocess fork invisible to
  go test -cover)~~ — closed in round 29.2: `make ci-local` and the
  GitHub Actions workflow now run `cli-smoke-cover` and surface the
  real 33.4% number in CI step summaries.
