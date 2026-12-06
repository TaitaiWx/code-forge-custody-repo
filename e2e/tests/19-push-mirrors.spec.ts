import { bootForged, expect, shutdownForged, test } from './_fixture'

test('repository settings save a paused mirror and mask its token', async ({ page, request }) => {
  const origin = 'http://127.0.0.1:1'
  const forge = await bootForged({ pushMirrorOrigins: origin })
  try {
    const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
    const base = forge.baseURL + '/api/repos'
    const token = 'fixture-mirror-token'
    expect((await request.post(base, { headers, data: { name: 'mirror-settings', is_private: true } })).status()).toBe(201)

    await page.goto(forge.baseURL + '/login')
    await page.getByRole('textbox').first().fill('admin')
    await page.locator('input[type="password"]').fill('testpass1234')
    await page.getByRole('button', { name: /登录|Sign in/i }).click()
    await expect(page).toHaveURL(/\/repos/)
    await page.goto(forge.baseURL + '/admin/mirror-settings/settings')

    const section = page.getByRole('region', { name: /^推送镜像$|^Push mirrors$/ })
    const url = origin + '/destination.git'
    await section.getByRole('button', { name: /添加镜像|Add mirror/ }).click()
    await section.getByLabel(/目标仓库 URL|Destination repository URL/).fill(url)
    await section.getByLabel(/远端用户名|Remote username/).fill('mirrorer')
    await section.getByLabel(/远端访问令牌|Remote access token/).fill(token)
    await section.getByLabel(/启用自动同步|Enable automatic synchronization/).uncheck()
    await section.getByRole('button', { name: /^保存$|^Save$/ }).click()
    await expect(section.getByText(url, { exact: true })).toBeVisible()
    await expect(section.getByText(/^已暂停$|^Paused$/)).toBeVisible()
    await expect(section.getByRole('button', { name: /立即同步|Sync now/ })).toBeDisabled()

    const saved = await request.get(base + '/admin/mirror-settings/push-mirrors', { headers })
    expect(await saved.text()).not.toContain(token)
    expect(await saved.json()).toMatchObject({ mirrors: [{
      enabled: false, prune_deleted: false, overwrite_diverged: false, has_credential: true,
    }] })
    await section.getByRole('button', { name: /^编辑$|^Edit$/ }).click()
    await expect(section.getByLabel(/远端访问令牌|Remote access token/)).toHaveValue('')
    await section.getByRole('button', { name: /^取消$|^Cancel$/ }).click()
    await section.getByRole('button', { name: /移除镜像|Remove mirror/ }).click()
    await page.getByRole('dialog').getByRole('button', { name: /^确认$|^Confirm$/ }).click()
    await expect(section.getByText(url, { exact: true })).toHaveCount(0)
  } finally {
    await shutdownForged(forge)
  }
})
