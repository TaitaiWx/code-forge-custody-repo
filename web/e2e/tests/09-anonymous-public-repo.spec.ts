import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible, eventually } from '../assertions.ts'
import { request, signIn } from '../request.ts'
test('Anonymous browsing a public repo', async (scenario) => {
  const { baseURL, csrf, cookieJar } = await signIn(webURL, 'admin', adminPassword)
  await request.post(`${baseURL}/api/repos`, {
    headers: {
      'Content-Type': 'application/json',
      'Cookie': cookieJar,
      'X-CSRF-Token': csrf,
    },
    data: { name: 'oss-demo', is_private: false },
  }).expect(201)

  await scenario.test('anonymous user can fetch repo metadata via API (200, not 401)', async () => {
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    assert.equal(r.status, 200)
    const body = r.body
    assert.equal(body.name, 'oss-demo')
    assert.equal(body.is_private, false)
  })

  await scenario.test('anonymous user gets 401 on a private repo (security still enforced)', async () => {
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
      const body = r.text
      try {
        JSON.parse(body)
      } catch (_err) {
        throw new Error(`anon ${ep} returned non-JSON body (len ${body.length}): ${body.slice(0, 200)}`)
      }
    }
  })

  await scenario.test('visitors can browse public repositories from the homepage', async (context) => {
    const { page, close } = await openBrowser()
    context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
    await page.goto(baseURL)
    await page.getByRole('main').getByRole('link', { name: /浏览公开仓库|Browse repositories/i }).click()
    const publicRepo = page.getByRole('link', { name: /oss-demo/ })
    await assertVisible(publicRepo)
    assert.equal(new URL(page.url()).pathname, '/discover')
    assert.equal(await page.getByText(/private-demo/).count(), 0)
    await publicRepo.click()
    await eventually(() => assert.equal(new URL(page.url()).pathname, '/admin/oss-demo'))
  })

  await scenario.test('anonymous browser visit to a public repo page renders without errors', async (context) => {
    const { page, close } = await openBrowser()
    context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
    const errors: string[] = []
    page.on('console', (msg) => {
      if (msg.type() === 'error') errors.push(msg.text())
    })
    page.on('pageerror', (err) => errors.push(err.message))

    await page.goto(`${baseURL}/admin/oss-demo`)
    await page.waitForNetworkIdle()

    const html = await page.content()
    assert.ok(html.toLowerCase().includes('oss-demo'))

    // Anonymous viewers can receive a 401 from background requests for account data.
    const fatal = errors.filter((e) => {
      if (/Failed to load resource:.*status of 401/i.test(e)) return false
      return /Uncaught|TypeError|ReferenceError|Failed to fetch/i.test(e)
    })
    assert.deepEqual(fatal, [], fatal.join('\n'))
  })

  await scenario.test('repository metadata uses lowercase JSON keys', async () => {
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    const body = r.body as Record<string, unknown>
    const offenders = Object.keys(body).filter((k) => /[A-Z]/.test(k))
    assert.deepEqual(offenders, [], `keys with uppercase: ${offenders.join(', ')}`)
  })
})
