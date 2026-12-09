import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import puppeteer, {
  type Browser,
  type BrowserContext,
  type CDPSession,
  type ConsoleMessage,
  type CookieData,
  type GoToOptions,
  type HTTPRequest,
  type HTTPResponse,
  type Page,
  type Protocol,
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

type Download = {
  suggestedFilename(): string
  path(): string
}

export class BrowserPage extends BrowserQueries {
  readonly request = {
    get: (url: string, options?: RequestOptions) => this.requestFromPage('GET', url, options),
    post: (url: string, options?: RequestOptions) => this.requestFromPage('POST', url, options),
  }
  private readonly chrome: Page
  private readonly chromeContext: BrowserContext
  private readonly downloadSession: CDPSession
  private readonly downloadDirectory: string
  private readonly routes = new Map<string, { handler: RouteHandler; remaining: number }>()
  private readonly lifetime = new AbortController()
  private routeError?: unknown

  constructor(
    chrome: Page,
    chromeContext: BrowserContext,
    downloadSession: CDPSession,
    downloadDirectory: string,
  ) {
    super(chrome)
    this.chrome = chrome
    this.chromeContext = chromeContext
    this.downloadSession = downloadSession
    this.downloadDirectory = downloadDirectory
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

  async waitForNetworkIdle(options?: { timeout?: number }): Promise<void> {
    await this.chrome.waitForNetworkIdle({ timeout: options?.timeout ?? timeout })
  }

  url(): string {
    return this.chrome.url()
  }

  content(): Promise<string> {
    return this.chrome.content()
  }

  evaluate<T>(read: () => T): Promise<Awaited<T>> {
    return this.chrome.evaluate(read)
  }

  async screenshot(path: string): Promise<void> {
    await writeFile(path, await this.chrome.screenshot({ type: 'png' }))
  }

  on(event: 'pageerror', listener: (error: Error) => void): void
  on(event: 'console', listener: (message: ConsoleMessage) => void): void
  on(event: 'pageerror' | 'console', listener: ((error: Error) => void) | ((message: ConsoleMessage) => void)): void {
    if (event === 'pageerror') {
      this.chrome.on(event, (error) => {
        (listener as (error: Error) => void)(error instanceof Error ? error : new Error(String(error)))
      })
    } else this.chrome.on(event, listener as (message: ConsoleMessage) => void)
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

  waitForDownload(): Promise<Download> {
    return observeWait(new Promise<Download>((resolve, reject) => {
      let download: Protocol.Browser.DownloadWillBeginEvent | undefined
      const session = this.downloadSession
      const signal = this.lifetime.signal
      const cleanup = () => {
        clearTimeout(timer)
        signal.removeEventListener('abort', onClose)
        session.off('Browser.downloadWillBegin', onBegin)
        session.off('Browser.downloadProgress', onProgress)
      }
      const onClose = () => {
        cleanup()
        reject(signal.reason)
      }
      const onBegin = (event: Protocol.Browser.DownloadWillBeginEvent) => {
        download ??= event
      }
      const onProgress = (event: Protocol.Browser.DownloadProgressEvent) => {
        if (!download || download.guid !== event.guid || event.state === 'inProgress') return
        cleanup()
        if (event.state === 'canceled') {
          reject(new Error('Browser download was cancelled'))
          return
        }
        const { guid, suggestedFilename } = download
        resolve({
          suggestedFilename: () => suggestedFilename,
          path: () => event.filePath ?? join(this.downloadDirectory, guid),
        })
      }
      const timer = setTimeout(() => {
        cleanup()
        reject(new Error('Browser download did not complete'))
      }, timeout)
      if (signal.aborted) onClose()
      else {
        signal.addEventListener('abort', onClose, { once: true })
        session.on('Browser.downloadWillBegin', onBegin)
        session.on('Browser.downloadProgress', onProgress)
      }
    }))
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
  const directory = await mkdtemp(join(tmpdir(), 'forge-e2e-download-'))
  let context: BrowserContext | undefined
  let downloadSession: CDPSession | undefined
  const close = async () => {
    try { await downloadSession?.detach() }
    finally {
      try { await context?.close() }
      finally { await rm(directory, { recursive: true, force: true }) }
    }
  }

  try {
    context = await browser.createBrowserContext()
    const chrome = await context.newPage()
    chrome.setDefaultTimeout(timeout)
    downloadSession = await browser.target().createCDPSession()
    await downloadSession.send('Browser.setDownloadBehavior', {
      behavior: 'allowAndName',
      browserContextId: context.id,
      downloadPath: directory,
      eventsEnabled: true,
    })
    const page = new BrowserPage(chrome, context, downloadSession, directory)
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
