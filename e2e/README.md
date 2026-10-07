# forged E2E test suite

Playwright tests that run against a freshly-spawned `forged` binary. Each test
worker boots its own instance against a temp data dir, then tears down.

## Run locally

```bash
# 1. Build the binary first (the suite spawns it)
cd ..
make build

# 2. Install deps + browsers
cd e2e
npm install
npx playwright install chromium

# 3. Run
npm test                # headless
npm run test:headed     # watch the browser
npm run test:ui         # interactive UI mode
npm run report          # open last HTML report
```

## Add a test

Drop a `*.spec.ts` in `tests/`. Use the fixture:

```ts
import { test, expect } from './_fixture'

test('my flow', async ({ page, forge, request }) => {
  // forge.baseURL: http://127.0.0.1:18080 (or random)
  // forge.cookieJar / forge.csrf: pre-baked admin auth
  await page.goto(`${forge.baseURL}/...`)
  ...
})
```

## What's covered

- ✅ Login: bad password rejects, good password lands on /repos
- ✅ Repo lifecycle: create via API, every tab loads without console crash
- ✅ Keyboard shortcuts: `?` cheatsheet, `g r/d` navigation
- ✅ Health: `/healthz` `/readyz`, audit log records repo.create

## What's NOT covered yet

- Full PR review-and-merge cycle
- Cross-fork PR
- CI pipeline trigger and log streaming
- Package registry round-trip (would need docker/npm CLI in CI)
- 2FA enrollment + login flow
- OIDC / LDAP / SAML
- Mobile / responsive

## CI

Add to your CI:

```yaml
- run: cd platform && make build
- run: cd e2e && npm ci && npx playwright install --with-deps chromium && npm test
```
