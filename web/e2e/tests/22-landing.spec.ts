import assert from 'node:assert/strict'
import { test } from 'node:test'
import { assertVisible, eventually } from '../assertions.ts'
import { openBrowser } from '../browser.ts'
import { webURL } from '../config.ts'

test('the public homepage leads directly to the workspace and the public directory', async context => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.goto(webURL)

  const main = page.getByRole('main')
  await assertVisible(main.getByRole('heading', { name: /私有代码托管|Self-hosted Git for teams/i }))
  const enter = main.getByRole('link', { name: /进入工作区|Enter workspace/i })
  const browse = main.getByRole('link', { name: /浏览公开仓库|Browse repositories/i })
  assert.equal(await main.getByRole('link').count(), 2)
  assert.equal(await enter.attribute('href'), '/login')
  assert.equal(await browse.attribute('href'), '/discover')

  await enter.click()
  await assertVisible(page.getByRole('main').getByRole('heading', { name: /登录|Sign in/i }))
  assert.equal(new URL(page.url()).pathname, '/login')
})

test('mobile visitors can reach the public navigation and keep their language and theme', async context => {
  const { page, close } = await openBrowser({ width: 320, height: 720, isMobile: true, hasTouch: true })
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.goto(webURL)
  await assertVisible(page.getByRole('navigation').getByRole('link', { name: /API 文档|API docs/i }))
  const language = page.getByRole('button', { name: /^(EN|中)$/ })
  const heading = page.getByRole('main').getByRole('heading')
  const before = await heading.textContent()
  const switchToChinese = (await language.textContent())?.trim() === '中'
  await language.tap()
  const lang = switchToChinese ? 'zh-CN' : 'en'
  await assertVisible(page.locator(`html[lang="${lang}"] body`))
  assert.notEqual(await heading.textContent(), before)

  const light = page.locator('html.light body')
  const initialLight = await light.visible()
  await page.getByRole('button', { name: /深色模式|浅色模式|Dark mode|Light mode/i }).tap()
  await eventually(async () => assert.equal(await light.visible(), !initialLight))
  await page.reload()
  await assertVisible(page.locator(`html[lang="${lang}"] body`))
  await eventually(async () => assert.equal(await light.visible(), !initialLight))
  await assertVisible(page.getByRole('main').getByRole('link', { name: /进入工作区|Enter workspace/i }))
  const session = await page.context().newCDPSession(page)
  const { cssContentSize, cssLayoutViewport } = await session.send('Page.getLayoutMetrics')
  assert.equal(cssLayoutViewport.clientWidth, 320)
  assert.ok(cssContentSize.width <= 320, 'the public navigation and entry points fit the viewport')
})
