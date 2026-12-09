import { setTimeout as delay } from 'node:timers/promises'
import type { CDPSession, ElementHandle, Page } from 'puppeteer-core'

type ElementRef = ElementHandle<Element>
type ResolveElements = () => Promise<ElementRef[]>
type ScopedQuery = (scope: ElementRef) => Promise<ElementRef[]>
type Text = string | RegExp
type MatchOptions = { exact?: boolean }
type Match = { value: string; flags?: string; exact: boolean }
type Timeout = { timeout?: number }

const DEFAULT_TIMEOUT = 5_000
const accessibilitySessions = new WeakMap<Page, Promise<CDPSession>>()

function normalize(text: string): string {
  return text.replace(/\s+/g, ' ').trim()
}

function matcher(text: Text, exact = false): Match {
  return typeof text === 'string'
    ? { value: normalize(text), exact }
    : { value: text.source, flags: text.flags, exact }
}

async function byRole(page: Page, scope: ElementRef, role: string, name?: Match): Promise<ElementRef[]> {
  const selector = `::-p-aria([role="${role}"])`
  if (!name) return scope.$$(selector)

  let session = accessibilitySessions.get(page)
  if (!session) {
    session = page.createCDPSession()
    accessibilitySessions.set(page, session)
  }
  // Chromium computes accessible names, including native labels and aria-labelledby.
  const { nodes } = await (await session).send('Accessibility.queryAXTree', {
    backendNodeId: await scope.backendNodeId(),
    role,
  })
  const expression = name.flags === undefined ? undefined : new RegExp(name.value, name.flags)
  const ids = new Set(nodes.filter((node) => {
    if (node.ignored || node.backendDOMNodeId === undefined) return false
    const label = normalize(typeof node.name?.value === 'string' ? node.name.value : '')
    if (expression) {
      expression.lastIndex = 0
      return expression.test(label)
    }
    return name.exact ? label === name.value : label.toLowerCase().includes(name.value.toLowerCase())
  }).map((node) => node.backendDOMNodeId))
  if (!ids.size) return []

  const handles = await scope.$$(selector)
  try {
    const matches = await Promise.all(handles.map(async (handle) => ids.has(await handle.backendNodeId())))
    await Promise.all(handles.filter((_, index) => !matches[index]).map((handle) => handle.dispose()))
    return handles.filter((_, index) => matches[index])
  } catch (error) {
    await Promise.all(handles.map((handle) => handle.dispose()))
    throw error
  }
}

async function byText(scope: ElementRef, match: Match, label: boolean): Promise<ElementRef[]> {
  const results = await scope.evaluateHandle((root, match, label) => {
    const expression = match.flags === undefined ? undefined : new RegExp(match.value, match.flags)
    const matches = (text: string | null) => {
      if (text === null) return false
      const value = text.replace(/\s+/g, ' ').trim()
      if (expression) {
        expression.lastIndex = 0
        return expression.test(value)
      }
      return match.exact ? value === match.value : value.toLowerCase().includes(match.value.toLowerCase())
    }
    if (label) {
      return [...root.querySelectorAll('input, select, textarea, button, [aria-label], [aria-labelledby]')].filter((element) => {
        const labelledBy = element.getAttribute('aria-labelledby')
        if (labelledBy) {
          const name = labelledBy.split(/\s+/).map((id) => document.getElementById(id)?.textContent).join(' ')
          if (matches(name)) return true
        }
        if (matches(element.getAttribute('aria-label'))) return true
        if (!('labels' in element) || !(element.labels instanceof NodeList)) return false
        return [...element.labels].some((label) => matches(label.textContent))
      })
    }
    return [...root.querySelectorAll('*')].filter((element) =>
      !element.closest('script, style, template') && matches(element.textContent)
        && ![...element.children].some((child) => matches(child.textContent)),
    )
  }, match, label)
  try {
    const elements: ElementRef[] = []
    for (const handle of (await results.getProperties()).values()) {
      const element = handle.asElement()
      if (element) elements.push(element as ElementRef)
      else await handle.dispose()
    }
    return elements
  } finally {
    await results.dispose()
  }
}

export class BrowserQueries {
  readonly #page: Page
  readonly #roots: ResolveElements

  constructor(page: Page, roots?: ResolveElements) {
    this.#page = page
    this.#roots = roots ?? (async () => {
      const document = await page.$('html')
      return document ? [document] : []
    })
  }

  #target(description: string, query: ScopedQuery): BrowserTarget {
    return new BrowserTarget(this.#page, async () => {
      const roots = await this.#roots()
      const matches: ElementRef[] = []
      try {
        for (const root of roots) matches.push(...await query(root))
        return matches
      } catch (error) {
        await Promise.all(matches.map((match) => match.dispose()))
        throw error
      } finally {
        await Promise.all(roots.map((root) => root.dispose()))
      }
    }, description)
  }

  locator(selector: string): BrowserTarget {
    return this.#target(selector, (scope) => scope.$$(selector))
  }

  getByRole(role: string, options: MatchOptions & { name?: Text } = {}): BrowserTarget {
    const name = options.name === undefined ? undefined : matcher(options.name, options.exact)
    const description = name ? `role ${role} (${options.name})` : `role ${role}`
    return this.#target(description, (scope) => byRole(this.#page, scope, role, name))
  }

  getByText(text: Text, options: MatchOptions = {}): BrowserTarget {
    return this.#target(`text ${text}`, (scope) => byText(scope, matcher(text, options.exact), false))
  }

  getByLabel(label: Text, options: MatchOptions = {}): BrowserTarget {
    return this.#target(`label ${label}`, (scope) => byText(scope, matcher(label, options.exact), true))
  }
}

export class BrowserTarget extends BrowserQueries {
  readonly #page: Page
  readonly #resolve: ResolveElements
  readonly description: string

  constructor(page: Page, resolve: ResolveElements, description: string) {
    super(page, resolve)
    this.#page = page
    this.#resolve = resolve
    this.description = description
  }

  nth(index: number): BrowserTarget {
    return new BrowserTarget(this.#page, async () => {
      const elements = await this.#resolve()
      const selected = elements.at(index)
      await Promise.all(elements.filter((element) => element !== selected).map((element) => element.dispose()))
      return selected ? [selected] : []
    }, `${this.description} [${index}]`)
  }

  first(): BrowserTarget { return this.nth(0) }
  last(): BrowserTarget { return this.nth(-1) }

  async #one(): Promise<ElementRef | null> {
    const elements = await this.#resolve()
    if (elements.length <= 1) return elements[0] ?? null
    await Promise.all(elements.map((element) => element.dispose()))
    throw new Error(`${this.description} matched ${elements.length} elements`)
  }

  async #inspect<T>(read: (element: ElementRef) => Promise<T>): Promise<T | null> {
    const element = await this.#one()
    if (!element) return null
    try {
      return await read(element)
    } finally {
      await element.dispose()
    }
  }

  async #act<T>(action: (element: ElementRef, timeout: number) => Promise<T>, timeout = DEFAULT_TIMEOUT): Promise<T> {
    const deadline = Date.now() + timeout
    do {
      const element = await this.#one()
      if (element) {
        try {
          return await action(element, Math.max(1, deadline - Date.now()))
        } finally {
          await element.dispose()
        }
      }
      await delay(50)
    } while (Date.now() < deadline)
    throw new Error(`Timed out waiting for ${this.description}`)
  }

  async click({ position, timeout }: Timeout & { position?: { x: number; y: number } } = {}): Promise<void> {
    await this.#act((element, remaining) =>
      element.asLocator().setTimeout(remaining).click({ offset: position }), timeout)
  }

  async tap(): Promise<void> {
    await this.#act((element) => element.tap())
  }

  async fill(value: string): Promise<void> {
    await this.#act((element, remaining) => element.asLocator().setTimeout(remaining).fill(value))
  }

  async selectOption(value: string): Promise<void> {
    await this.#act(async (element, remaining) => {
      if (await element.evaluate((node) => node instanceof HTMLSelectElement)) {
        await element.asLocator().setTimeout(remaining).fill(value)
        return
      }
      await element.asLocator().setTimeout(remaining).click()
      const listbox = await element.evaluate((node) => node.getAttribute('aria-controls'))
      if (!listbox) throw new Error(`No listbox opened by ${this.description}`)
      const option = `[id=${JSON.stringify(listbox)}] [role="option"][data-value=${JSON.stringify(value)}]`
      await this.#page.locator(option).setTimeout(remaining).click()
    })
  }

  async #setChecked(checked: boolean): Promise<void> {
    await this.#act(async (element, remaining) => {
      const input = await element.toElement('input')
      const current = await input.evaluate((node) => node.checked)
      if (current === checked) return
      const label = await input.evaluateHandle((node) => node.labels?.[0] ?? node)
      try {
        await label.asLocator().setTimeout(remaining).click()
      } finally {
        await label.dispose()
      }
    })
  }

  async check(): Promise<void> { await this.#setChecked(true) }
  async uncheck(): Promise<void> { await this.#setChecked(false) }

  async textContent({ timeout }: Timeout = {}): Promise<string | null> {
    return this.#act((element) => element.evaluate((node) => node.textContent), timeout)
  }

  async text(): Promise<string | null> {
    return this.#inspect((element) => element.evaluate((node) => node.textContent))
  }

  async visible(): Promise<boolean> {
    return await this.#inspect((element) => element.isVisible()) ?? false
  }

  async count(): Promise<number> {
    const elements = await this.#resolve()
    await Promise.all(elements.map((element) => element.dispose()))
    return elements.length
  }

  async disabled(): Promise<boolean> {
    return await this.#inspect((element) => element.evaluate((node) =>
      node.matches(':disabled') || node.getAttribute('aria-disabled') === 'true',
    )) ?? false
  }

  async checked(): Promise<boolean> {
    return await this.#inspect((element) => element.evaluate((node) =>
      node instanceof HTMLInputElement ? node.checked : node.getAttribute('aria-checked') === 'true',
    )) ?? false
  }

  async attribute(name: string): Promise<string | null> {
    return this.#inspect((element) => element.evaluate((node, name) => node.getAttribute(name), name))
  }

  async value(): Promise<string | null> {
    return this.#inspect((element) => element.evaluate((node) =>
      'value' in node && typeof node.value === 'string' ? node.value : null,
    ))
  }
}
