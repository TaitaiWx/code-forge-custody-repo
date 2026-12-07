import supertest from 'supertest'

export type RequestOptions = {
  headers?: Record<string, string>
  data?: object | string
}

function send(method: 'get' | 'post' | 'put' | 'patch' | 'delete', url: string, options: RequestOptions = {}) {
  const endpoint = new URL(url)
  const test = supertest(endpoint.origin)[method](endpoint.pathname + endpoint.search).timeout(10_000)
  if (options.headers) test.set(options.headers)
  if (options.data !== undefined) test.send(options.data)
  return test
}

export const request = {
  get: (url: string, options?: RequestOptions) => send('get', url, options),
  post: (url: string, options?: RequestOptions) => send('post', url, options),
  put: (url: string, options?: RequestOptions) => send('put', url, options),
  patch: (url: string, options?: RequestOptions) => send('patch', url, options),
  delete: (url: string, options?: RequestOptions) => send('delete', url, options),
}

export function responseCookies(headers: Record<string, string | string[] | undefined>): readonly string[] {
  const cookies = headers['set-cookie']
  if (!cookies) return []
  return Array.isArray(cookies) ? cookies : [cookies]
}

export function sessionCookieHeader(cookies: readonly string[]): string {
  return cookies.map((cookie) => cookie.split(';', 1)[0]).join('; ')
}

export async function signIn(baseURL: string, username: string, password: string) {
  const response = await request.post(baseURL + '/api/auth/login', { data: { username, password } })
  if (!response.ok) throw new Error(`Login to ${baseURL} failed with HTTP ${response.status}`)
  const cookieJar = sessionCookieHeader(responseCookies(response.headers))
  const cookies = cookieJar.split('; ')
  const csrf = cookies.find((cookie) => cookie.startsWith('forged_csrf='))?.slice('forged_csrf='.length)
  if (!csrf || !cookies.some((cookie) => cookie.startsWith('forged_session='))) {
    throw new Error(`Login to ${baseURL} did not issue session and CSRF cookies`)
  }
  return { baseURL, cookieJar, csrf }
}
