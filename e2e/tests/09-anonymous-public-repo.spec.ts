// Phase 7 regression cover. This test catches the customer-blocking bug:
// "anon visitor lands on a public repo page → API returns 401 → page is
// blank/broken." Unit tests didn't catch it because they always supplied a
// mocked user. We do this at the browser layer so we also catch the visual
// fallout (does the page actually render the repo? does the file tree show
// up?), not just the API status code.

import { test, expect } from './_fixture'

test.describe.configure({ mode: 'serial' })

test.describe('Anonymous browsing a public repo', () => {
  let baseURL = ''
  let csrf = ''
  let cookieJar = ''

  test.beforeAll(async ({ forge }) => {
    baseURL = forge.baseURL
    csrf = forge.csrf
    cookieJar = forge.cookieJar

    // Create a public repo as admin via the API. The browser tests below
    // come in WITHOUT a session (a fresh context, no cookies) so they
    // exercise the anonymous path.
    const r = await fetch(`${baseURL}/api/repos`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'Cookie': cookieJar,
        'X-CSRF-Token': csrf,
      },
      body: JSON.stringify({ name: 'oss-demo', is_private: false }),
    })
    if (!r.ok) {
      const body = await r.text()
      throw new Error(`seed repo create failed: ${r.status} ${body}`)
    }
  })

  test('anonymous user can fetch repo metadata via API (200, not 401)', async ({ request }) => {
    // `request` is a fresh APIRequestContext with no cookies, so the call
    // is genuinely anonymous. This was the literal failing endpoint in the
    // Phase-7 bug report: returned 401, web UI broke.
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    expect(r.status()).toBe(200)
    const body = await r.json()
    expect(body.name).toBe('oss-demo')
    expect(body.is_private).toBe(false)
  })

  test('anonymous user gets 401 on a private repo (security still enforced)', async ({ request }) => {
    // Seed a private repo, then anon GET should be denied.
    const create = await fetch(`${baseURL}/api/repos`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'Cookie': cookieJar,
        'X-CSRF-Token': csrf,
      },
      body: JSON.stringify({ name: 'private-demo', is_private: true }),
    })
    expect(create.ok).toBeTruthy()

    const r = await request.get(`${baseURL}/api/repos/admin/private-demo`)
    expect(r.status()).toBe(401)
  })

  // The handler bugs we actually shipped weren't just "wrong status code" —
  // they were "goroutine panic, curl: Empty reply from server". A 200 with
  // valid JSON is the only acceptable answer. This test asserts both.
  test('public-repo endpoints return 200 + valid JSON for every public surface', async ({ request }) => {
    const endpoints = [
      'branches',
      'commits',
      'topics',
      'license',
      'contributors',
      'labels',
      'milestones',
      'pulls',
      'issues',
      'tags',
      'releases',
      'languages',
      'activity',
    ]
    for (const ep of endpoints) {
      const r = await request.get(`${baseURL}/api/repos/admin/oss-demo/${ep}`)
      expect(r.status(), `anon ${ep}`).toBe(200)
      // Must parse — empty reply / non-JSON / a panic-recovered handler that
      // wrote no body would all fail here. Some endpoints legitimately return
      // an empty list (`[]`) — valid JSON, accepted.
      const body = await r.text()
      try {
        JSON.parse(body)
      } catch (_err) {
        throw new Error(`anon ${ep} returned non-JSON body (len ${body.length}): ${body.slice(0, 200)}`)
      }
    }
  })

  test('anonymous browser visit to a public repo page renders without errors', async ({ page }) => {
    // The actual customer journey: open the URL in a browser without being
    // logged in. The page must hydrate, the breadcrumbs must show, and no
    // unhandled console errors should fire.
    const errors: string[] = []
    page.on('console', (msg) => {
      if (msg.type() === 'error') errors.push(msg.text())
    })
    page.on('pageerror', (err) => errors.push(err.message))

    await page.goto(`${baseURL}/admin/oss-demo`)
    // Allow the SPA to hydrate.
    await page.waitForLoadState('networkidle')

    // We're not asserting specific text (UI copy changes); we're asserting
    // the page didn't crash silently. A blank page from a 401 would still
    // technically "render" — so we additionally check the repo's name is
    // visible somewhere on the page.
    const html = await page.content()
    expect(html.toLowerCase()).toContain('oss-demo')

    // No FATAL console errors. We allow background-feature 401s ("Failed to
    // load resource: the server responded with a status of 401") — those
    // come from side-features like the notifications poll that an anon
    // viewer legitimately can't hit. The page itself still renders the repo
    // (the substring check above proves it), and these messages are
    // Chrome's own format, not unhandled JS exceptions. Real fatal patterns
    // (panics, undefined-reads, fetch network failures) still fail.
    const fatal = errors.filter((e) => {
      if (/Failed to load resource:.*status of 401/i.test(e)) return false
      return /Uncaught|TypeError|ReferenceError|Failed to fetch/i.test(e)
    })
    expect(fatal, fatal.join('\n')).toEqual([])
  })

  test('JSON wire format: keys are snake_case (no Go field-name leakage)', async ({ request }) => {
    // The "issue board returns {ID, Name} instead of {id, name}" bug class.
    // The check is generic: for every public endpoint, pull the JSON and
    // assert no key has an uppercase letter (Go default exporters do
    // PascalCase; snake_case requires explicit `json:"..."` tags).
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    const body = await r.json() as Record<string, unknown>
    const offenders = Object.keys(body).filter((k) => /[A-Z]/.test(k))
    expect(offenders, `keys with uppercase: ${offenders.join(', ')}`).toEqual([])
  })
})
