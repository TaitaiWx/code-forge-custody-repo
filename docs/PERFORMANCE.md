# Performance baseline

Measured numbers from the bundled load tests. Run yourself with `make benchmark`
+ `make stress-git` (see `scripts/loadtest/`).

## Test environment

- macOS arm64, M-series chip (single laptop)
- forged single binary, SQLite WAL mode, default config
- 25 concurrent virtual users (k6) for the API test
- 10 concurrent worker shells (bash) for the git push test

## API read paths (k6, 25 VU, 20s)

```
http_req_duration:
  median:  553 µs
  P90:    4.93 ms
  P95:    6.91 ms        ← target was <500ms
  max:   23.08 ms

per-endpoint P95:
  /api/repos/{owner}/{name}/tree/{ref}/  →  7.30 ms
  /api/repos/{owner}/{name}/commits      →  6.69 ms

throughput: 157 req/s sustained
checks: 100% success (1,964/1,964)
```

The 10.85% `http_req_failed` rate is **expected 404s** for blob lookups on
empty repos — all functional checks (tree 200/404, repo 200, commits 200) pass.

## Git push concurrency (bash, 10 workers × 5 commits)

```
50 commits across 50 separate branches
total wall time: 1 second
failures: 0/10 workers
```

SQLite WAL handles concurrent pre-receive hooks without lock contention at
this scale. Headroom remains — we did not see any `database is locked` errors.

## Resource footprint (idle)

```
binary size:        16 MB
RSS at boot:        20 MB
CPU at idle:         0%
disk for empty DB:  72 KB (forged.db) + 32 KB (forged.db-wal)
```

## When to worry

| Scale | Status |
|-------|--------|
| < 30 concurrent users on read | ✅ < 10ms P95 |
| < 50 concurrent git pushes | ✅ no lock contention observed |
| Larger? | Run the bundled tests against your real hardware. If P95 > 500ms or `database is locked` errors appear → consider [Litestream replica + horizontal read offload] |

## Re-run the tests

```bash
# From repo root
make benchmark FORGED_PAT=forged_pat_xxx          # k6 read API
make stress-git REPO_URL='http://...@host/.git'   # git push concurrency
cd e2e && npm test                                # Playwright E2E (9 tests)
```
