import { createHmac } from 'node:crypto'
import { bootForged, expect, shutdownForged, test } from './_fixture'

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

test('passkey enrollment, login, TOTP and revocation through a virtual authenticator', async ({ page, request }) => {
  const forge = await bootForged({ passkeys: true })
  try {
    const url = `http://localhost:${forge.port}`
    const api = url + '/api'
    const otherBrowser = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, Origin: url }
    const password = 'testpass1234'
    const device = await page.context().newCDPSession(page)
    await device.send('WebAuthn.enable')
    await device.send('WebAuthn.addVirtualAuthenticator', {
      options: {
        protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true,
        isUserVerified: true, automaticPresenceSimulation: true,
      },
    })
    await page.goto(url + '/login')
    await page.getByRole('textbox').first().fill('admin')
    await page.locator('input[type="password"]').fill(password)
    await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
    await expect(page).toHaveURL(/\/repos/)
    await page.goto(url + '/account')
    const section = page.getByRole('region', { name: /^通行密钥$|^Passkeys$/ })
    await section.getByRole('button', { name: /添加通行密钥|Add passkey/ }).click()
    await section.getByLabel(/通行密钥名称|Passkey name/).fill('Virtual security key')
    await section.getByLabel(/当前密码|Current password/).fill(password)
    await section.getByRole('button', { name: /^保存$|^Save$/ }).click()
    await expect(section.getByText('Virtual security key')).toBeVisible()

    async function browserHeaders() {
      const csrf = (await page.context().cookies(url)).find((cookie) => cookie.name === 'forged_csrf')?.value ?? ''
      return { 'X-CSRF-Token': csrf, Origin: url }
    }
    async function logout() {
      expect((await page.request.post(api + '/auth/logout', { headers: await browserHeaders() })).status()).toBe(204)
      await page.goto(url + '/login')
    }
    const finish = api + '/auth/passkeys/login/finish'
    let wrongBrowserStatus = 0
    await page.route(finish, async (route) => {
      const other = await request.post(finish, { headers: otherBrowser, data: route.request().postDataJSON() })
      wrongBrowserStatus = other.status()
      await route.continue()
    }, { times: 1 })
    await logout()
    const login = page.getByRole('button', { name: /使用通行密钥登录|Sign in with a passkey/ })
    const verifiedLogin = page.waitForRequest((req) => req.url() === finish)
    await login.click()
    await expect(page).toHaveURL(/\/repos/)
    expect(wrongBrowserStatus).toBe(401)
    const replay = await verifiedLogin
    expect((await page.request.post(finish, { headers: await browserHeaders(), data: replay.postDataJSON() })).status()).toBe(401)
    const history = await page.request.get(api + '/account/login-history')
    expect(await history.text()).toContain('"passkey"')

    const enrolled = await page.request.post(api + '/account/totp/enroll', { headers: await browserHeaders() })
    expect(enrolled.status()).toBe(200)
    const { secret } = await enrolled.json() as { secret: string }
    const enabled = await page.request.post(api + '/account/totp/verify', {
      headers: await browserHeaders(), data: { code: currentTOTP(secret) },
    })
    expect(enabled.status()).toBe(200)
    await logout()
    const pendingResponse = page.waitForResponse((response) => response.url() === finish)
    await login.click()
    const code = page.locator('input[autocomplete="one-time-code"]')
    await expect(code).toBeVisible()
    expect((await page.request.get(api + '/auth/me')).status()).toBe(401)
    const { totp_token } = await (await pendingResponse).json() as { totp_token: string }
    expect((await request.post(api + '/auth/login/totp', {
      headers: otherBrowser, data: { totp_token, code: currentTOTP(secret) },
    })).status()).toBe(401)
    await code.fill('wrong-code')
    const submitCode = page.getByRole('button', { name: /验证并启用|Verify & enable/ })
    await submitCode.click()
    await expect(page.getByText(/验证码有误|Incorrect verification code/)).toBeVisible()
    await code.fill(currentTOTP(secret))
    await submitCode.click()
    await expect(page).toHaveURL(/\/repos/)

    await page.goto(url + '/account')
    await section.getByRole('button', { name: /撤销通行密钥|Revoke passkey/ }).click()
    await section.getByLabel(/当前密码|Current password/).fill(password)
    await section.getByLabel(/App 中显示的验证码|Code from app/).fill(currentTOTP(secret))
    await section.locator('form').getByRole('button', { name: /撤销通行密钥|Revoke passkey/ }).click()
    await expect(section.getByText('Virtual security key', { exact: true })).toHaveCount(0)
    await logout()
    await login.click()
    await expect(page.getByText('invalid or expired passkey verification')).toBeVisible()
    expect((await page.request.get(api + '/auth/me')).status()).toBe(401)
  } finally {
    await shutdownForged(forge)
  }
})
