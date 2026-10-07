import { test as base, expect } from '@playwright/test'
import { bootForged, shutdownForged, type ForgeHandle } from './_fixture'

// Round 30 regression: per-user rate limit should kick in well before per-IP
// limits would (because authed users have a higher budget). Verify shape:
// lots of authed reads return 200; floods of UNauthenticated reads
// eventually 429.
//
// This spec boots its OWN forged instance with rate-limiting kept on, even
// though the shared fixture disables it. That keeps the other E2E specs
// from false-failing on tight-loop bursts while still exercising the real
// rate limiter here.

const test = base.extend<{}, { forge: ForgeHandle }>({
  forge: [async ({}, use) => {
    const f = await bootForged({ keepRateLimit: true })
    await use(f)
    shutdownForged(f)
  }, { scope: 'worker', auto: false }],
})

test('anonymous flood gets rate-limited', async ({ request, forge }) => {
  // No cookie, no Bearer — just slam an anonymous endpoint.
  let got429 = false
  for (let i = 0; i < 200; i++) {
    const r = await request.get(`${forge.baseURL}/api/discover`, {
      // explicit empty headers => no auth
      headers: { 'X-Test-Burst': String(i) },
      failOnStatusCode: false,
    })
    if (r.status() === 429) { got429 = true; break }
  }
  expect(got429, 'expected 429 after burst of anonymous /api requests').toBeTruthy()
})

test('authenticated user has higher budget (no 429 on a moderate burst)', async ({ request, forge }) => {
  // 60 authed requests should comfortably fit under the 4× user budget.
  let got429 = false
  for (let i = 0; i < 60; i++) {
    const r = await request.get(`${forge.baseURL}/api/repos`, {
      headers: { Cookie: forge.cookieJar },
      failOnStatusCode: false,
    })
    if (r.status() === 429) { got429 = true; break }
  }
  expect(got429, 'authed user should NOT 429 on 60 requests').toBeFalsy()
})
