import { mkdir, mkdtemp, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import puppeteer, {
  type Browser,
  type BrowserContext,
  type CookieData,
  type GoToOptions,
  type HTTPRequest,
  type HTTPResponse,
  type Page,
  type Viewport,
} from 'puppeteer-core'
import { BrowserQueries } from './queries.ts'
import type { RequestOptions } from './request.ts'

const timeout = 10_000

async function launchBrowser(viewport: Viewport): Promise<Browser> {
  const executablePath = process.env.FORGED_TEST_CHROME_PATH
  return puppeteer.launch({
    ...(executablePath ? { executablePath } : { channel: 'chrome' }),
    headless: process.env.FORGED_TEST_HEADED !== '1',
    defaultViewport: viewport,
    protocolTimeout: 20_000,
  })
}

function observeWait<T>(wait: Promise<T>): Promise<T> {
  // A test starts observing before the action that triggers the browser event.
  // The action can fail before the test awaits this promise.
  void wait.catch(() => {})
  return wait
}

class BrowserRequest {
  readonly #url: string
  readonly #data?: string

  constructor(url: string, data?: string) {
    this.#url = url
    this.#data = data
  }

  postDataJSON(): object {
    if (this.#data === undefined) throw new Error(`No request body for ${this.#url}`)
    const data: unknown = JSON.parse(this.#data)
    if (!data || typeof data !== 'object') throw new Error(`Expected a JSON object for ${this.#url}`)
    return data
  }
}

type RouteHandler = (route: BrowserRoute) => unknown

type BrowserRoute = {
  request(): BrowserRequest
  continue(): Promise<void>
}

export class BrowserPage extends BrowserQueries {
  readonly request = {
    get: (url: string, options?: RequestOptions) => this.requestFromPage('GET', url, options),
    post: (url: string, options?: RequestOptions) => this.requestFromPage('POST', url, options),
  }
  private readonly chrome: Page
  private readonly chromeContext: BrowserContext
  private readonly routes = new Map<string, { handler: RouteHandler; remaining: number }>()
  private readonly lifetime = new AbortController()
  private routeError?: unknown

  constructor(chrome: Page, chromeContext: BrowserContext) {
    super(chrome)
    this.chrome = chrome
    this.chromeContext = chromeContext
  }

  get keyboard() {
    return this.chrome.keyboard
  }

  async goto(url: string, options?: GoToOptions): Promise<void> {
    await this.chrome.goto(url, { waitUntil: 'domcontentloaded', ...options })
  }

  async reload(): Promise<void> {
    await this.chrome.reload({ waitUntil: 'domcontentloaded' })
  }

  url(): string {
    return this.chrome.url()
  }

  evaluate<T>(read: () => T): Promise<Awaited<T>> {
    return this.chrome.evaluate(read)
  }

  async screenshot(path: string): Promise<void> {
    await writeFile(path, await this.chrome.screenshot({ type: 'png' }))
  }

  on(event: 'pageerror', listener: (error: Error) => void): void {
    this.chrome.on(event, (error) => {
      listener(error instanceof Error ? error : new Error(String(error)))
    })
  }

  context() {
    return {
      addCookies: async (cookies: readonly { name: string; value: string; url: string }[]) => {
        const data: CookieData[] = cookies.map(({ name, value, url }) => {
          const target = new URL(url)
          return { name, value, domain: target.hostname, path: '/', secure: target.protocol === 'https:' }
        })
        await this.chromeContext.setCookie(...data)
      },
      cookies: (url: string) => this.chrome.cookies(url),
      newCDPSession: (_page: BrowserPage) => this.chrome.createCDPSession(),
    }
  }

  waitForRequest(url: string): Promise<BrowserRequest> {
    const wait = this.chrome.waitForRequest(url, { timeout, signal: this.lifetime.signal })
      .then((request) => this.wrapRequest(request))
    return observeWait(wait)
  }

  waitForResponse(match: (response: HTTPResponse) => boolean): Promise<HTTPResponse> {
    return observeWait(this.chrome.waitForResponse(match, { timeout, signal: this.lifetime.signal }))
  }

  async route(url: string, handler: RouteHandler, options?: { times?: number }): Promise<void> {
    const needsInterception = this.routes.size === 0
    this.routes.set(url, { handler, remaining: options?.times ?? Infinity })
    if (needsInterception) {
      this.chrome.on('request', this.intercept)
      await this.chrome.setRequestInterception(true)
    }
  }

  private readonly intercept = async (request: HTTPRequest): Promise<void> => {
    try {
      await this.handleRoute(request)
    } catch (error) {
      this.routeError ??= error
      if (!request.isInterceptResolutionHandled()) await request.abort().catch(() => {})
    }
  }

  private async handleRoute(request: HTTPRequest): Promise<void> {
    const entry = this.routes.get(request.url())
    if (!entry || entry.remaining === 0) {
      await request.continue()
      return
    }
    entry.remaining--
    const intercepted = await this.wrapRequest(request)
    await entry.handler({
      request: () => intercepted,
      continue: () => request.continue(),
    })
  }

  private async wrapRequest(request: HTTPRequest): Promise<BrowserRequest> {
    const data = request.postData() ?? (request.hasPostData() ? await request.fetchPostData() : undefined)
    return new BrowserRequest(request.url(), data)
  }

  cancelWaits(): void {
    this.lifetime.abort(new Error('Browser page closed'))
  }

  assertNoRouteErrors(): void {
    if (this.routeError !== undefined) throw this.routeError
  }

  private async requestFromPage(method: 'GET' | 'POST', url: string, options: RequestOptions = {}) {
    if (new URL(url).origin !== new URL(this.chrome.url()).origin) {
      throw new Error(`Browser API request must use the current page origin: ${url}`)
    }
    const headers = new Headers(options.headers)
    headers.delete('cookie')
    const data = options.data
    const body = typeof data === 'object' ? JSON.stringify(data) : data
    if (typeof data === 'object' && !headers.has('content-type')) {
      headers.set('content-type', 'application/json')
    }
    return this.chrome.evaluate(async (url, method, headers, body, timeout) => {
      const response = await fetch(url, {
        method, headers, body, credentials: 'same-origin', signal: AbortSignal.timeout(timeout),
      })
      const text = await response.text()
      return {
        status: response.status,
        ok: response.ok,
        text,
        body: (text && response.headers.get('content-type')?.includes('application/json')
          ? JSON.parse(text)
          : undefined) as unknown,
      }
    }, url, method, Array.from(headers.entries()), body, timeout)
  }
}

async function openPage(browser: Browser): Promise<{ page: BrowserPage; close(): Promise<void> }> {
  let context: BrowserContext | undefined
  const close = async () => {
    await context?.close()
  }

  try {
    context = await browser.createBrowserContext()
    const chrome = await context.newPage()
    chrome.setDefaultTimeout(timeout)
    const page = new BrowserPage(chrome, context)
    return { page, close: async () => {
      page.cancelWaits()
      await close()
      page.assertNoRouteErrors()
    } }
  } catch (error) {
    await close()
    throw error
  }
}

export async function openBrowser(viewport: Viewport = { width: 1280, height: 720 }) {
  const browser = await launchBrowser(viewport)
  try {
    const { page, close } = await openPage(browser)
    return {
      page,
      async close(failedTest?: string) {
        try {
          if (failedTest) {
            const results = join(import.meta.dirname, 'test-results')
            await mkdir(results, { recursive: true })
            const name = failedTest.replace(/[^A-Za-z0-9]+/g, '-').slice(0, 64)
            const directory = await mkdtemp(join(results, name + '-'))
            const screenshot = join(directory, 'page.png')
            await page.screenshot(screenshot)
            console.error(`Screenshot: ${screenshot}`)
          }
        } catch (error) {
          console.error(`Could not capture failure screenshot: ${error}`)
        } finally {
          try { await close() }
          finally { await browser.close() }
        }
      },
    }
  } catch (error) {
    await browser.close()
    throw error
  }
}
