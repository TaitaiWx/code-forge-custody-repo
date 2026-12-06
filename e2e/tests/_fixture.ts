import { test as base, expect } from '@playwright/test'
import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { mkdtempSync, rmSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'

const BIN = path.resolve(process.env.FORGED_BIN || path.join(__dirname, '..', '..', 'forged'))
const PASSWORD = 'testpass1234'

async function pickPort(): Promise<number> {
  const listener = createServer()
  return new Promise((resolve, reject) => {
    listener.once('error', reject)
    listener.listen(0, '127.0.0.1', () => {
      const address = listener.address()
      listener.close((error) => {
        if (error) reject(error)
        else if (typeof address === 'object' && address) resolve(address.port)
        else reject(new Error('Could not allocate an HTTP port'))
      })
    })
  })
}

export type BootOpts = {
  rateLimit?: { rps: number; burst: number }
  pushMirrorOrigins?: string
  passkeys?: boolean
}

type Instance = { proc: ChildProcess; stopped: Promise<void>; dataDir: string; cleanupDatabase: () => void }

export type ForgeHandle = Instance & {
  port: number
  csrf: string
  cookieJar: string
  baseURL: string
}

function fixtureEnv(dataDir: string, opts: BootOpts): NodeJS.ProcessEnv {
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('FORGED_')))
  Object.assign(env, {
    FORGED_DB_DRIVER: 'sqlite',
    FORGED_REPOSITORY_LAYOUT: 'id',
    FORGED_CI_DOCKER: 'false',
    FORGED_CI_LOCAL_RUNNER_DIR: path.join(dataDir, 'runner'),
    FORGED_BACKUP_SCHEDULE_HOURS: '0',
    FORGED_PUSH_MIRROR_ORIGINS: opts.pushMirrorOrigins ?? '',
  })
  if (opts.rateLimit) {
    env.FORGED_RATE_LIMIT_RPS = String(opts.rateLimit.rps)
    env.FORGED_RATE_LIMIT_BURST = String(opts.rateLimit.burst)
  } else {
    env.FORGED_DISABLE_RATE_LIMIT = '1'
  }
  return env
}

function prepareDatabase(env: NodeJS.ProcessEnv): () => void {
  const database = process.env.FORGED_TEST_E2E_POSTGRES_URL
  if (!database) return () => {}

  const dsn = new URL(database)
  if (dsn.searchParams.has('search_path') || dsn.searchParams.has('options')) {
    throw new Error('The browser fixture manages the PostgreSQL search path')
  }
  const schema = `forged_browser_${randomBytes(12).toString('hex')}`
  const administrative = new URL(dsn)
  const password = administrative.searchParams.get('password') ?? decodeURIComponent(administrative.password)
  administrative.password = ''
  administrative.searchParams.delete('password')
  const sql = (statement: string) => execFileSync('psql', [
    '-X', '-w', '--dbname', administrative.toString(), '-v', 'ON_ERROR_STOP=1', '-c', statement,
  ], { env: { ...env, PGPASSWORD: password || env.PGPASSWORD }, stdio: 'pipe', timeout: 15_000 })
  sql(`CREATE SCHEMA ${schema}`)
  dsn.searchParams.set('search_path', `${schema},public`)
  env.FORGED_DB_DRIVER = 'postgres'
  env.FORGED_DATABASE_URL = dsn.toString()
  return () => { sql(`DROP SCHEMA ${schema} CASCADE`) }
}

export async function bootForged(opts: BootOpts = {}): Promise<ForgeHandle> {
  const dataDir = mkdtempSync(path.join(tmpdir(), 'forged-e2e-'))
  const env = fixtureEnv(dataDir, opts)
  let instance: Instance | undefined
  let cleanupDatabase = () => {}
  let diagnostics = ''
  try {
    cleanupDatabase = prepareDatabase(env)
    execFileSync(BIN, [
      '--data-dir', dataDir, 'init', '--admin', 'admin', '--email', 'admin@test.local', '--password-stdin',
    ], { input: PASSWORD + '\n', env, stdio: 'pipe', timeout: 20_000 })
    const port = await pickPort()
    const baseURL = `http://${opts.passkeys ? 'localhost' : '127.0.0.1'}:${port}`
    if (opts.passkeys) env.FORGED_PUBLIC_URL = baseURL
    const proc = spawn(BIN, [
      '--data-dir', dataDir, 'serve', '--http', `127.0.0.1:${port}`, '--no-ssh',
    ], { env, stdio: ['ignore', 'ignore', 'pipe'] })
    const stopped = new Promise<void>((resolve) => proc.once('close', () => resolve()))
    proc.on('error', (error) => { diagnostics += error.message })
    proc.stderr?.on('data', (chunk: Buffer) => {
      diagnostics = (diagnostics + chunk.toString()).slice(-8192)
    })
    instance = { proc, stopped, dataDir, cleanupDatabase }

    const deadline = Date.now() + 15_000
    let ready = false
    while (Date.now() < deadline && proc.pid && proc.exitCode === null && proc.signalCode === null) {
      try {
        const response = await fetch(`${baseURL}/readyz`, { signal: AbortSignal.timeout(1500) })
        await response.body?.cancel()
        if (response.ok) {
          ready = true
          break
        }
      } catch {
        // The listener may not be open yet.
      }
      await delay(200)
    }
    if (!ready) throw new Error(`Forge did not become ready at ${baseURL}`)

    const login = await fetch(`${baseURL}/api/auth/login`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: 'admin', password: PASSWORD }),
      signal: AbortSignal.timeout(5000),
    })
    if (!login.ok) throw new Error(`Fixture login failed with HTTP ${login.status}`)
    const cookies = login.headers.getSetCookie().map((cookie) => cookie.split(';')[0])
    await login.body?.cancel()
    const cookieJar = cookies.join('; ')
    const csrf = cookies.find((cookie) => cookie.startsWith('forged_csrf='))?.slice('forged_csrf='.length)
    if (!csrf || !cookies.some((cookie) => cookie.startsWith('forged_session='))) {
      throw new Error('Fixture login did not issue session and CSRF cookies')
    }
    return { ...instance, port, csrf, cookieJar, baseURL }
  } catch (error) {
    if (instance) await shutdownForged(instance)
    else {
      try { cleanupDatabase() }
      finally { rmSync(dataDir, { recursive: true, force: true }) }
    }
    throw new Error(`Could not start the Rust Forge fixture: ${error}\n${diagnostics}`, { cause: error })
  }
}

export async function shutdownForged({ proc, stopped, dataDir, cleanupDatabase }: Instance): Promise<void> {
  const kill = setTimeout(() => proc.kill('SIGKILL'), 5000)
  try {
    proc.kill('SIGTERM')
    await stopped
  } finally {
    clearTimeout(kill)
    try { cleanupDatabase() }
    finally { rmSync(dataDir, { recursive: true, force: true }) }
  }
}

export const test = base.extend<{}, { forge: ForgeHandle }>({
  forge: [async ({}, use) => {
    const instance = await bootForged()
    try {
      await use(instance)
    } finally {
      await shutdownForged(instance)
    }
  }, { scope: 'worker' }],
})

export { expect }
