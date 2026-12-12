import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'
import { createHmac, randomBytes } from 'node:crypto'

function currentTOTP(secret: string): string {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
  const key = Buffer.alloc(Math.floor(secret.length * 5 / 8))
  let bits = 0
  let value = 0
  let offset = 0
  for (const digit of secret) {
    value = (value << 5) | alphabet.indexOf(digit)
    bits += 5
    if (bits >= 8) {
      bits -= 8
      key[offset++] = value >> bits
    }
  }
  const counter = Buffer.alloc(8)
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000)))
  const digest = createHmac('sha1', key).update(counter).digest()
  return ((digest.readUInt32BE(digest[digest.length - 1] & 15) & 0x7fffffff) % 1_000_000).toString().padStart(6, '0')
}

test('passkey enrollment, login, TOTP and revocation through a virtual authenticator', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const url = webURL
  const api = url + '/api'
  const admin = await signIn(url, 'admin', adminPassword)
  const username = 'passkey-check'
  const password = randomBytes(16).toString('hex')
  const created = await request.post(api + '/admin/users', {
    headers: { Cookie: admin.cookieJar, 'X-CSRF-Token': admin.csrf },
    data: { username, email: 'passkey-check@example.test', password },
  })
  assert.equal(created.status, 201)
  const alternateSession = await signIn(url, username, password)
  const otherBrowser = {
    Cookie: alternateSession.cookieJar, 'X-CSRF-Token': alternateSession.csrf, Origin: url,
  }
  const device = await page.context().newCDPSession(page)
  await device.send('WebAuthn.enable')
  await device.send('WebAuthn.addVirtualAuthenticator', {
    options: {
      protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true,
      isUserVerified: true, automaticPresenceSimulation: true,
    },
  })
  await page.goto(url + '/login')
  await page.getByRole('textbox').first().fill(username)
  await page.locator('input[type="password"]').fill(password)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(url + '/account')
  const section = page.getByRole('region', { name: /^通行密钥$|^Passkeys$/ })
  await section.getByRole('button', { name: /添加通行密钥|Add passkey/ }).click()
  await section.getByLabel(/通行密钥名称|Passkey name/).fill('Virtual security key')
  await section.getByLabel(/当前密码|Current password/).fill(password)
  await section.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await assertVisible(section.getByText('Virtual security key'))

  async function browserHeaders() {
    const csrf = (await page.context().cookies(url)).find((cookie) => cookie.name === 'forged_csrf')?.value ?? ''
    return { 'X-CSRF-Token': csrf, Origin: url }
  }
  async function logout() {
    assert.equal((await page.request.post(api + '/auth/logout', { headers: await browserHeaders() })).status, 204)
    await page.goto(url + '/login')
  }
  const finish = api + '/auth/passkeys/login/finish'
  let wrongBrowserStatus = 0
  await page.route(finish, async (route) => {
    const other = await request.post(finish, { headers: otherBrowser, data: route.request().postDataJSON() })
    wrongBrowserStatus = other.status
    await route.continue()
  }, { times: 1 })
  await logout()
  const login = page.getByRole('button', { name: /使用通行密钥登录|Sign in with a passkey/ })
  const verifiedLogin = page.waitForRequest(finish)
  await login.click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  assert.equal(wrongBrowserStatus, 401)
  const replay = await verifiedLogin
  assert.equal((await page.request.post(finish, { headers: await browserHeaders(), data: replay.postDataJSON() })).status, 401)
  const history = await page.request.get(api + '/account/login-history')
  assert.ok(history.text.includes('"passkey"'))

  const enrolled = await page.request.post(api + '/account/totp/enroll', { headers: await browserHeaders() })
  assert.equal(enrolled.status, 200)
  const { secret } = enrolled.body as { secret: string }
  const enabled = await page.request.post(api + '/account/totp/verify', {
    headers: await browserHeaders(), data: { code: currentTOTP(secret) },
  })
  assert.equal(enabled.status, 200)
  await logout()
  const pendingResponse = page.waitForResponse((response) => response.url() === finish)
  await login.click()
  const code = page.locator('input[autocomplete="one-time-code"]')
  await assertVisible(code)
  assert.equal((await page.request.get(api + '/auth/me')).status, 401)
  const { totp_token } = await (await pendingResponse).json() as { totp_token: string }
  assert.equal((await request.post(api + '/auth/login/totp', {
    headers: otherBrowser, data: { totp_token, code: currentTOTP(secret) },
  })).status, 401)
  await code.fill('wrong-code')
  const submitCode = page.getByRole('button', { name: /验证并登录|Verify and sign in/ })
  await submitCode.click()
  await assertVisible(page.getByText(/验证码有误|Incorrect verification code/))
  await code.fill(currentTOTP(secret))
  await submitCode.click()
  await eventually(() => assert.match(page.url(), /\/repos/))

  await page.goto(url + '/account')
  await section.getByRole('button', { name: /撤销通行密钥|Revoke passkey/ }).click()
  await section.getByLabel(/当前密码|Current password/).fill(password)
  await section.getByLabel(/App 中显示的验证码|Code from app/).fill(currentTOTP(secret))
  await section.locator('form').getByRole('button', { name: /撤销通行密钥|Revoke passkey/ }).click()
  await eventually(async () => assert.equal(await section.getByText('Virtual security key', { exact: true }).count(), 0))
  await logout()
  await login.click()
  await assertVisible(page.getByText('invalid or expired passkey verification'))
  assert.equal((await page.request.get(api + '/auth/me')).status, 401)
})
