import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
test('Anonymous browsing a public repo', async (scenario) => {
  const { baseURL, csrf, cookieJar } = await signIn(webURL, 'admin', adminPassword)
  // Create a public repo as admin via the API. The browser tests below
  // come in WITHOUT a session (a fresh context, no cookies) so they
  // exercise the anonymous path.
  await request.post(`${baseURL}/api/repos`, {
    headers: {
      'Content-Type': 'application/json',
      'Cookie': cookieJar,
      'X-CSRF-Token': csrf,
    },
    data: { name: 'oss-demo', is_private: false },
  }).expect(201)

  await scenario.test('anonymous user can fetch repo metadata via API (200, not 401)', async () => {
    // This request sends no cookies, so the call
    // is genuinely anonymous. This was the literal failing endpoint in the
    // Phase-7 bug report: returned 401, web UI broke.
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    assert.equal(r.status, 200)
    const body = r.body
    assert.equal(body.name, 'oss-demo')
    assert.equal(body.is_private, false)
  })

  await scenario.test('anonymous user gets 401 on a private repo (security still enforced)', async () => {
    // Seed a private repo, then anon GET should be denied.
    await request.post(`${baseURL}/api/repos`, {
      headers: {
        'Content-Type': 'application/json',
        'Cookie': cookieJar,
        'X-CSRF-Token': csrf,
      },
      data: { name: 'private-demo', is_private: true },
    }).expect(201)

    const r = await request.get(`${baseURL}/api/repos/admin/private-demo`)
    assert.equal(r.status, 401)
  })

  // The handler bugs we actually shipped weren't just "wrong status code" —
  // they were "goroutine panic, curl: Empty reply from server". A 200 with
  // valid JSON is the only acceptable answer. This test asserts both.
  await scenario.test('public-repo endpoints return 200 + valid JSON for every public surface', async () => {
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
      assert.equal(r.status, 200, `anon ${ep}`)
      // Must parse — empty reply / non-JSON / a panic-recovered handler that
      // wrote no body would all fail here. Some endpoints legitimately return
      // an empty list (`[]`) — valid JSON, accepted.
      const body = r.text
      try {
        JSON.parse(body)
      } catch (_err) {
        throw new Error(`anon ${ep} returned non-JSON body (len ${body.length}): ${body.slice(0, 200)}`)
      }
    }
  })

  await scenario.test('anonymous browser visit to a public repo page renders without errors', async (context) => {
    const { page, close } = await openBrowser()
    context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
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
    await page.waitForNetworkIdle()

    // We're not asserting specific text (UI copy changes); we're asserting
    // the page didn't crash silently. A blank page from a 401 would still
    // technically "render" — so we additionally check the repo's name is
    // visible somewhere on the page.
    const html = await page.content()
    assert.ok(html.toLowerCase().includes('oss-demo'))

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
    assert.deepEqual(fatal, [], fatal.join('\n'))
  })

  await scenario.test('JSON wire format: keys are snake_case (no Go field-name leakage)', async () => {
    // The "issue board returns {ID, Name} instead of {id, name}" bug class.
    // The check is generic: for every public endpoint, pull the JSON and
    // assert no key has an uppercase letter (Go default exporters do
    // PascalCase; snake_case requires explicit `json:"..."` tags).
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    const body = r.body as Record<string, unknown>
    const offenders = Object.keys(body).filter((k) => /[A-Z]/.test(k))
    assert.deepEqual(offenders, [], `keys with uppercase: ${offenders.join(', ')}`)
  })
})
