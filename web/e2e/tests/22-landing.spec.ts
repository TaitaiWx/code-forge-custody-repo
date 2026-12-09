import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { test } from 'node:test'
import { assertVisible, eventually } from '../assertions.ts'
import { openBrowser, type BrowserPage } from '../browser.ts'
import { webURL } from '../config.ts'

async function sceneImage(page: BrowserPage) {
  const pixels = await page.evaluate(() => {
    const scene = document.querySelector('canvas')
    if (!scene) return null
    const thumbnail = document.createElement('canvas')
    thumbnail.width = thumbnail.height = 48
    const context = thumbnail.getContext('2d')
    if (!context) throw new Error('Cannot sample the canvas')
    context.drawImage(scene, 0, 0, thumbnail.width, thumbnail.height)
    const { data } = context.getImageData(0, 0, thumbnail.width, thumbnail.height)
    return data.some(Boolean) ? Array.from(data) : null
  })
  return pixels && createHash('sha256').update(Uint8Array.from(pixels)).digest('hex')
}

async function selectedWorkflow(page: BrowserPage, index: number): Promise<string> {
  const tab = page.getByRole('tablist').getByRole('tab').nth(index)
  const panel = page.getByRole('tabpanel')
  await eventually(async () => {
    assert.equal(await tab.attribute('aria-selected'), 'true')
    assert.equal(await page.locator('[role="tab"][aria-selected="true"]').count(), 1)
    assert.equal(await panel.count(), 1)
    assert.equal(await panel.visible(), true)
    const tabID = await tab.attribute('id')
    const panelID = await panel.attribute('id')
    assert.ok(tabID && panelID, 'the selected tab and visible panel have IDs')
    assert.equal(await tab.attribute('aria-controls'), panelID)
    assert.ok((await panel.attribute('aria-labelledby'))?.split(/\s+/).includes(tabID))
  })
  const content = (await panel.textContent())?.trim()
  assert.ok(content, 'the selected workflow has a description')
  return content
}

test('visitors can explore all four workflows with arrow keys and pointer', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.goto(webURL)
  await assertVisible(page.getByRole('main').getByRole('heading').first())
  const tabs = page.getByRole('tablist').getByRole('tab', { name: /\S/ })
  assert.equal(await tabs.count(), 4, 'four named workflow tabs are accessible')
  const descriptions = [await selectedWorkflow(page, 0)]
  await tabs.first().click()
  await page.keyboard.press('ArrowRight')
  descriptions.push(await selectedWorkflow(page, 1))
  assert.equal(await page.locator('[role="tab"]:focus').attribute('aria-selected'), 'true')
  for (const index of [2, 3]) {
    await tabs.nth(index).click()
    descriptions.push(await selectedWorkflow(page, index))
  }
  assert.equal(new Set(descriptions).size, 4, 'each tab displays its own description')
})

test('mobile visitors can switch language and theme and read the selected workflow', async (context) => {
  const { page, close } = await openBrowser({ width: 375, height: 812, isMobile: true, hasTouch: true })
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.goto(webURL)
  const language = page.getByRole('button', { name: /^(EN|中)$/ })
  await assertVisible(language)
  const switchToChinese = (await language.textContent())?.trim() === '中'
  const before = await selectedWorkflow(page, 0)
  await language.tap()
  const lang = switchToChinese ? 'zh-CN' : 'en'
  await assertVisible(page.locator(`html[lang="${lang}"] body`))
  assert.notEqual(await selectedWorkflow(page, 0), before)

  const light = page.locator('html.light body')
  const initialLight = await light.visible()
  await page.getByRole('button', { name: /深色模式|浅色模式|Dark mode|Light mode/i }).tap()
  await eventually(async () => assert.equal(await light.visible(), !initialLight))
  await page.reload()
  await assertVisible(page.locator(`html[lang="${lang}"] body`))
  await eventually(async () => assert.equal(await light.visible(), !initialLight))
  await page.getByRole('tab').last().tap()
  await selectedWorkflow(page, 3)
  const session = await page.context().newCDPSession(page)
  const { cssContentSize, cssLayoutViewport } = await session.send('Page.getLayoutMetrics')
  assert.equal(cssLayoutViewport.clientWidth, 375)
  assert.ok(cssContentSize.width <= 375, 'the page fits the mobile viewport')
})

test('visitors can rotate the scene with the keyboard and restore its original view', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const session = await page.context().newCDPSession(page)
  await session.send('Emulation.setEmulatedMedia', {
    features: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
  })
  await page.goto(webURL)
  await page.locator('canvas').click()
  await assertVisible(page.locator('canvas:focus'))
  assert.ok(await page.evaluate(() =>
    document.activeElement instanceof HTMLCanvasElement && document.activeElement.tabIndex >= 0,
  ), 'the scene is in the keyboard tab order')
  let original: string | null = null
  await eventually(async () => {
    original = await sceneImage(page)
    assert.ok(original, 'the scene has painted')
  })
  const rotate = async () => {
    await page.keyboard.press('ArrowRight')
    await eventually(async () => {
      const rotated = await sceneImage(page)
      assert.ok(rotated)
      assert.notEqual(rotated, original, 'rotating changes the rendered scene')
    })
  }
  await rotate()
  await page.keyboard.press('Home')
  await eventually(async () => assert.equal(await sceneImage(page), original))
  await rotate()
  await page.locator('figure').getByRole('button').click()
  await eventually(async () => assert.equal(await sceneImage(page), original))
})
