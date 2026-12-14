import { Alert, Button, LoadingState } from 'minerva-design'
import { Fragment, useEffect, useMemo, useState } from 'react'
import { PublicHeader } from '../components/AuthLayout'
import { Icon } from '../components/Icon'
import { usePointerGlow } from '../components/SpotlightSurface'
import { useDocumentTitle } from '../hooks'
import { useLang } from '../i18n'
import styles from './ApiDocs.module.css'

type HttpMethod = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'

interface OpenApiSchema {
  type?: string
  format?: string
  enum?: readonly (string | number)[]
  minimum?: number
  maximum?: number
  description?: string
  required?: readonly string[]
  properties?: Readonly<Record<string, OpenApiSchema>>
  items?: OpenApiSchema
  $ref?: string
}

interface OpenApiParameter {
  name: string
  'in': string
  required?: boolean
  description?: string
  schema?: OpenApiSchema
}

interface OpenApiResponse {
  description?: string
}

interface OpenApiOperation {
  tags?: readonly string[]
  summary?: string
  description?: string
  parameters?: readonly OpenApiParameter[]
  requestBody?: {
    required?: boolean
    description?: string
    content?: Readonly<Record<string, { schema?: OpenApiSchema }>>
  }
  responses?: Readonly<Record<string, OpenApiResponse>>
}

interface OpenApiDocument {
  info?: {
    title?: string
    version?: string
    description?: string
  }
  tags?: readonly { name: string; description?: string }[]
  paths?: Readonly<Record<string, Readonly<Record<string, OpenApiOperation>>>>
  components?: {
    schemas?: Readonly<Record<string, OpenApiSchema>>
  }
}

interface ParsedEndpoint {
  id: string
  method: HttpMethod
  path: string
  tag: string
  summary: string
  description?: string
  parameters: readonly OpenApiParameter[]
  bodySchema?: OpenApiSchema
  bodyRequired: boolean
  responses: readonly { status: string; description: string }[]
}

const METHODS: readonly HttpMethod[] = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE']

const TAG_LABELS: Readonly<Record<string, { zh: string; en: string }>> = {
  auth: { zh: '认证与会话', en: 'Authentication & Sessions' },
  repos: { zh: '仓库管理', en: 'Repositories' },
  git: { zh: 'Git 与代码浏览', en: 'Git & Source' },
  prs: { zh: '合并请求', en: 'Pull Requests' },
  issues: { zh: '问题跟踪', en: 'Issues' },
  ci: { zh: '流水线与 Runner', en: 'CI Pipelines' },
  ai: { zh: 'AI 协作与评审', en: 'AI Assistance' },
  admin: { zh: '平台管理', en: 'Administration' },
  other: { zh: '其他接口', en: 'General' },
}

const COPY = {
  zh: {
    pageTitle: 'API 参考文档',
    lead: '面向自动化脚本、CI 集成与第三方客户端的原生 HTTP JSON 接口参考。所有路径均基于当前实例实时生成，支持直接复制请求示例或在线试调。',
    searchPlaceholder: '搜索路径、方法或说明...',
    tocQuick: '快速开始',
    tocGuide: '鉴权与基础约定',
    tocGroups: '接口分类',
    allGroups: '全部接口',
    allMethods: '全部',
    endpointsUnit: '个接口',
    versionLabel: '版本',
    baseUrlTitle: '服务基址',
    baseUrlDesc: '所有 REST 接口均挂载在当前实例根路径下，请求与响应默认使用 UTF-8 JSON 编码。',
    tokenAuthTitle: '个人访问令牌 (PAT)',
    tokenAuthDesc: '适用于 CLI、CI 脚本与外部集成，在请求头中携带 Bearer 令牌即可访问授权资源。',
    sessionAuthTitle: '浏览器会话与 CSRF',
    sessionAuthDesc: '已登录浏览器可通过 Cookie 自动鉴权；写操作（POST/PUT/PATCH/DELETE）需携带 forged_csrf 对应的请求头。',
    copy: '复制',
    copied: '已复制',
    tabSpec: '接口定义',
    tabCurl: 'cURL',
    tabJs: 'JavaScript',
    tabTry: '在线试调',
    paramsHeading: '路径与查询参数',
    bodyHeading: '请求体 (application/json)',
    responsesHeading: '响应状态码',
    colName: '字段',
    colIn: '位置',
    colType: '类型',
    colDesc: '说明 / 约束',
    colStatus: '状态码',
    required: '必填',
    noParams: '该接口无需额外路径或查询参数。',
    sendRequest: '发送实时请求',
    sending: '请求中...',
    tryHint: '请求将直接发往当前实例并携带当前浏览器登录态。',
    responseHeader: '实时响应',
    noResults: '没有匹配的接口，请尝试调整搜索词或 HTTP 方法筛选。',
    loadError: '加载接口文档失败，请稍后重试。',
    retry: '重新加载',
    bodyLabel: 'JSON 请求体',
  },
  en: {
    pageTitle: 'API Reference',
    lead: 'Native HTTP JSON API reference for automation scripts, CI pipelines, and integrations. Endpoints are rendered live from this instance with copyable snippets and an inline request runner.',
    searchPlaceholder: 'Filter paths, methods, or summaries...',
    tocQuick: 'Overview',
    tocGuide: 'Authentication & Basics',
    tocGroups: 'Resource Groups',
    allGroups: 'All endpoints',
    allMethods: 'ALL',
    endpointsUnit: 'endpoints',
    versionLabel: 'Version',
    baseUrlTitle: 'Base URL',
    baseUrlDesc: 'All REST endpoints are served from this instance root using UTF-8 JSON payloads.',
    tokenAuthTitle: 'Personal Access Token',
    tokenAuthDesc: 'Recommended for CLI tools, CI runners, and external clients using Bearer authorization.',
    sessionAuthTitle: 'Browser Session & CSRF',
    sessionAuthDesc: 'Signed-in browsers authenticate via session cookies; mutating calls also include X-CSRF-Token.',
    copy: 'Copy',
    copied: 'Copied',
    tabSpec: 'Specification',
    tabCurl: 'cURL',
    tabJs: 'JavaScript',
    tabTry: 'Try it',
    paramsHeading: 'Path & Query Parameters',
    bodyHeading: 'Request Body (application/json)',
    responsesHeading: 'Responses',
    colName: 'Field',
    colIn: 'In',
    colType: 'Type',
    colDesc: 'Description / Constraints',
    colStatus: 'Status',
    required: 'required',
    noParams: 'No additional path or query parameters.',
    sendRequest: 'Send live request',
    sending: 'Sending...',
    tryHint: 'Dispatches directly to this instance using your current session if signed in.',
    responseHeader: 'Live Response',
    noResults: 'No endpoints match your current search or HTTP method filter.',
    loadError: 'Failed to load API reference.',
    retry: 'Retry',
    bodyLabel: 'JSON Body',
  },
} as const

function isHttpMethod(raw: string): raw is HttpMethod {
  return (METHODS as readonly string[]).includes(raw)
}

function resolveSchema(schema: OpenApiSchema | undefined, schemas: Readonly<Record<string, OpenApiSchema>> | undefined): OpenApiSchema | undefined {
  if (!schema) return undefined
  if (schema.$ref && schemas) {
    const refName = schema.$ref.split('/').pop()
    if (refName && schemas[refName]) return schemas[refName]
  }
  return schema
}

function extractPathParamNames(path: string): string[] {
  const names: string[] = []
  const matches = path.matchAll(/\{([^}]+)\}/g)
  for (const m of matches) {
    if (m[1] && !names.includes(m[1])) names.push(m[1])
  }
  return names
}

function parseEndpoints(doc: OpenApiDocument): ParsedEndpoint[] {
  const list: ParsedEndpoint[] = []
  const schemas = doc.components?.schemas
  for (const [path, operations] of Object.entries(doc.paths ?? {})) {
    for (const [rawMethod, op] of Object.entries(operations)) {
      const upper = rawMethod.toUpperCase()
      if (!isHttpMethod(upper)) continue
      const primaryTag = op.tags?.[0] ?? 'other'
      const explicitParams = [...(op.parameters ?? [])]
      const seenNames = new Set(explicitParams.map((p) => p.name))
      for (const name of extractPathParamNames(path)) {
        if (!seenNames.has(name)) {
          explicitParams.unshift({
            name,
            in: 'path',
            required: true,
            schema: { type: 'string' },
          })
        }
      }
      const rawBodySchema = op.requestBody?.content?.['application/json']?.schema
      const bodySchema = resolveSchema(rawBodySchema, schemas)
      const responses = Object.entries(op.responses ?? {}).map(([status, detail]) => ({
        status,
        description: detail.description ?? '',
      }))
      list.push({
        id: `${upper}-${path}`,
        method: upper,
        path,
        tag: primaryTag,
        summary: op.summary ?? path,
        description: op.description,
        parameters: explicitParams,
        bodySchema,
        bodyRequired: Boolean(op.requestBody?.required),
        responses,
      })
    }
  }
  return list
}

function formatSchemaType(schema: OpenApiSchema | undefined): string {
  if (!schema) return 'string'
  if (schema.type === 'array') {
    return `${formatSchemaType(schema.items)}[]`
  }
  if (schema.format) return `${schema.type ?? 'string'} (${schema.format})`
  return schema.type ?? 'object'
}

function formatConstraints(schema: OpenApiSchema | undefined): string {
  if (!schema) return ''
  const parts: string[] = []
  if (schema.description) parts.push(schema.description)
  if (schema.enum?.length) parts.push(`enum: ${schema.enum.join(' | ')}`)
  if (schema.minimum !== undefined || schema.maximum !== undefined) {
    const min = schema.minimum !== undefined ? String(schema.minimum) : '-∞'
    const max = schema.maximum !== undefined ? String(schema.maximum) : '+∞'
    parts.push(`range: [${min}, ${max}]`)
  }
  return parts.join(' · ')
}

function sampleValueForSchema(schema: OpenApiSchema | undefined): unknown {
  if (!schema) return ''
  if (schema.enum?.length) return schema.enum[0]
  switch (schema.type) {
    case 'integer':
    case 'number':
      return schema.minimum ?? 1
    case 'boolean':
      return true
    case 'array':
      return [sampleValueForSchema(schema.items)]
    case 'object': {
      const obj: Record<string, unknown> = {}
      for (const [k, prop] of Object.entries(schema.properties ?? {})) {
        obj[k] = sampleValueForSchema(prop)
      }
      return obj
    }
    default:
      return 'example'
  }
}

function buildSampleBody(endpoint: ParsedEndpoint): string {
  if (endpoint.bodySchema?.properties) {
    const sample = sampleValueForSchema(endpoint.bodySchema)
    return JSON.stringify(sample, null, 2)
  }
  if (endpoint.method === 'POST' || endpoint.method === 'PUT' || endpoint.method === 'PATCH') {
    return '{}'
  }
  return ''
}

function renderPathSegments(path: string) {
  const segments = path.split(/(\{[^}]+\})/g)
  return segments.map((part, idx) =>
    part.startsWith('{') && part.endsWith('}')
      ? <span key={idx} className={styles.pathParam}>{part}</span>
      : <Fragment key={idx}>{part}</Fragment>,
  )
}

function buildCurlSnippet(origin: string, endpoint: ParsedEndpoint, sampleBody: string): string {
  const lines = [`curl -X ${endpoint.method} "${origin}${endpoint.path}" \\`]
  lines.push(`  -H "Authorization: Bearer $FORGED_TOKEN"`)
  if (sampleBody) {
    lines[lines.length - 1] += ' \\'
    lines.push(`  -H "Content-Type: application/json" \\`)
    lines.push(`  -d '${sampleBody.replace(/'/g, "'\\''")}'`)
  }
  return lines.join('\n')
}

function buildFetchSnippet(origin: string, endpoint: ParsedEndpoint, sampleBody: string): string {
  const hasBody = Boolean(sampleBody)
  const headers = hasBody
    ? `    'Authorization': \`Bearer \${token}\`,\n    'Content-Type': 'application/json',`
    : `    'Authorization': \`Bearer \${token}\`,`
  const bodyLine = hasBody ? `\n  body: JSON.stringify(${sampleBody.replace(/\n/g, '\n  ')}),` : ''
  return `const res = await fetch('${origin}${endpoint.path}', {\n  method: '${endpoint.method}',\n  headers: {\n${headers}\n  },${bodyLine}\n})\nconst data = await res.json()`
}

function statusTone(code: string): 'ok' | 'warn' | 'err' {
  if (code.startsWith('2')) return 'ok'
  if (code.startsWith('4') || code.startsWith('3')) return 'warn'
  return 'err'
}

function readCsrfCookie(): string {
  const match = document.cookie.split('; ').find((row) => row.startsWith('forged_csrf='))
  return match ? decodeURIComponent(match.slice('forged_csrf='.length)) : ''
}

function CopyButton({ value, label, copiedLabel }: { value: string; label: string; copiedLabel: string }) {
  const [copied, setCopied] = useState(false)
  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1600)
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  }
  return (
    <button type="button" className={styles.copyBtn} onClick={handleCopy}>
      <Icon name={copied ? 'check' : 'copy'} size={12} />
      <span>{copied ? copiedLabel : label}</span>
    </button>
  )
}

function EndpointCard({
  endpoint,
  origin,
  copy,
}: {
  endpoint: ParsedEndpoint
  origin: string
  copy: (typeof COPY)['zh'] | (typeof COPY)['en']
}) {
  const [open, setOpen] = useState(false)
  const [tab, setTab] = useState<'spec' | 'curl' | 'js' | 'try'>('spec')
  const sampleBody = useMemo(() => buildSampleBody(endpoint), [endpoint])
  const [paramValues, setParamValues] = useState<Record<string, string>>({})
  const [bodyInput, setBodyInput] = useState(sampleBody)
  const [sending, setSending] = useState(false)
  const [liveResult, setLiveResult] = useState<{ status: number; ms: number; body: string } | null>(null)

  const curlCode = useMemo(() => buildCurlSnippet(origin, endpoint, sampleBody), [origin, endpoint, sampleBody])
  const jsCode = useMemo(() => buildFetchSnippet(origin, endpoint, sampleBody), [origin, endpoint, sampleBody])

  async function runLiveRequest() {
    setSending(true)
    const started = performance.now()
    try {
      let resolvedPath = endpoint.path
      const query = new URLSearchParams()
      for (const param of endpoint.parameters) {
        const val = (paramValues[param.name] ?? '').trim()
        if (param.in === 'path') {
          resolvedPath = resolvedPath.replace(`{${param.name}}`, encodeURIComponent(val || param.name))
        } else if (param.in === 'query' && val) {
          query.set(param.name, val)
        }
      }
      const queryStr = query.toString()
      const url = queryStr ? `${resolvedPath}?${queryStr}` : resolvedPath
      const headers: Record<string, string> = {}
      const mutating = endpoint.method !== 'GET'
      if (mutating) {
        const csrf = readCsrfCookie()
        if (csrf) headers['X-CSRF-Token'] = csrf
        if (bodyInput.trim()) headers['Content-Type'] = 'application/json'
      }
      const res = await fetch(url, {
        method: endpoint.method,
        headers,
        body: mutating && bodyInput.trim() ? bodyInput : undefined,
      })
      const rawText = await res.text()
      let formatted = rawText
      try {
        if (rawText) formatted = JSON.stringify(JSON.parse(rawText), null, 2)
      } catch {
        // Keep raw text when response is not JSON.
      }
      setLiveResult({
        status: res.status,
        ms: Math.round(performance.now() - started),
        body: formatted || `(${res.status} ${res.statusText})`,
      })
    } catch (err) {
      setLiveResult({
        status: 0,
        ms: Math.round(performance.now() - started),
        body: err instanceof Error ? err.message : 'Request failed',
      })
    } finally {
      setSending(false)
    }
  }

  const bodyFields = endpoint.bodySchema?.properties ? Object.entries(endpoint.bodySchema.properties) : []
  const requiredFields = new Set(endpoint.bodySchema?.required ?? [])

  return (
    <article className={styles.endpointCard} data-open={open ? 'true' : undefined}>
      <button
        type="button"
        className={styles.endpointTrigger}
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <span className={styles.methodBadge} data-method={endpoint.method}>{endpoint.method}</span>
        <div className={styles.endpointMain}>
          <code className={styles.endpointPath}>{renderPathSegments(endpoint.path)}</code>
          <span className={styles.endpointSummary}>{endpoint.summary}</span>
        </div>
        <span className={styles.chevron} aria-hidden="true">
          <Icon name="chevronDown" size={15} />
        </span>
      </button>

      {open && (
        <div className={styles.endpointBody}>
          <div className={styles.detailTabs}>
            <div className={styles.detailTabList} role="tablist">
              <button type="button" role="tab" aria-selected={tab === 'spec'} data-active={tab === 'spec'} className={styles.detailTab} onClick={() => setTab('spec')}>
                {copy.tabSpec}
              </button>
              <button type="button" role="tab" aria-selected={tab === 'curl'} data-active={tab === 'curl'} className={styles.detailTab} onClick={() => setTab('curl')}>
                {copy.tabCurl}
              </button>
              <button type="button" role="tab" aria-selected={tab === 'js'} data-active={tab === 'js'} className={styles.detailTab} onClick={() => setTab('js')}>
                {copy.tabJs}
              </button>
              <button type="button" role="tab" aria-selected={tab === 'try'} data-active={tab === 'try'} className={styles.detailTab} onClick={() => setTab('try')}>
                {copy.tabTry}
              </button>
            </div>
          </div>

          <div className={styles.detailPane}>
            {tab === 'spec' && (
              <>
                <div className={styles.specBlock}>
                  <h4 className={styles.specHeading}>{copy.paramsHeading}</h4>
                  {endpoint.parameters.length === 0 ? (
                    <p className={styles.guideDesc}>{copy.noParams}</p>
                  ) : (
                    <div className={styles.tableWrap}>
                      <table className={styles.specTable}>
                        <thead>
                          <tr>
                            <th>{copy.colName}</th>
                            <th>{copy.colIn}</th>
                            <th>{copy.colType}</th>
                            <th>{copy.colDesc}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {endpoint.parameters.map((param) => (
                            <tr key={`${param.in}-${param.name}`}>
                              <td className={styles.mono}>
                                {param.name}
                                {param.required && <span className={styles.reqBadge}>{copy.required}</span>}
                              </td>
                              <td className={styles.mono}>{param.in}</td>
                              <td className={styles.mono}>{formatSchemaType(param.schema)}</td>
                              <td>{param.description || formatConstraints(param.schema) || '—'}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>

                {bodyFields.length > 0 && (
                  <div className={styles.specBlock}>
                    <h4 className={styles.specHeading}>
                      {copy.bodyHeading}
                      {endpoint.bodyRequired && <span className={styles.reqBadge}>{copy.required}</span>}
                    </h4>
                    <div className={styles.tableWrap}>
                      <table className={styles.specTable}>
                        <thead>
                          <tr>
                            <th>{copy.colName}</th>
                            <th>{copy.colType}</th>
                            <th>{copy.colDesc}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {bodyFields.map(([fieldName, propSchema]) => (
                            <tr key={fieldName}>
                              <td className={styles.mono}>
                                {fieldName}
                                {requiredFields.has(fieldName) && <span className={styles.reqBadge}>{copy.required}</span>}
                              </td>
                              <td className={styles.mono}>{formatSchemaType(propSchema)}</td>
                              <td>{formatConstraints(propSchema) || '—'}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  </div>
                )}

                {endpoint.responses.length > 0 && (
                  <div className={styles.specBlock}>
                    <h4 className={styles.specHeading}>{copy.responsesHeading}</h4>
                    <div className={styles.tableWrap}>
                      <table className={styles.specTable}>
                        <thead>
                          <tr>
                            <th>{copy.colStatus}</th>
                            <th>{copy.colDesc}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {endpoint.responses.map((resp) => (
                            <tr key={resp.status}>
                              <td>
                                <span className={styles.statusPill} data-tone={statusTone(resp.status)}>
                                  {resp.status}
                                </span>
                              </td>
                              <td>{resp.description || '—'}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  </div>
                )}
              </>
            )}

            {tab === 'curl' && (
              <div className={styles.codeBlock}>
                <div className={styles.codeBar}>
                  <span>bash · cURL</span>
                  <CopyButton value={curlCode} label={copy.copy} copiedLabel={copy.copied} />
                </div>
                <pre><code>{curlCode}</code></pre>
              </div>
            )}

            {tab === 'js' && (
              <div className={styles.codeBlock}>
                <div className={styles.codeBar}>
                  <span>JavaScript · fetch</span>
                  <CopyButton value={jsCode} label={copy.copy} copiedLabel={copy.copied} />
                </div>
                <pre><code>{jsCode}</code></pre>
              </div>
            )}

            {tab === 'try' && (
              <div className={styles.tryGrid}>
                {endpoint.parameters.length > 0 && (
                  <div className={styles.tryFieldRow}>
                    {endpoint.parameters.map((param) => (
                      <div key={`${param.in}-${param.name}`} className={styles.tryField}>
                        <label htmlFor={`${endpoint.id}-${param.name}`}>
                          {param.name} ({param.in})
                        </label>
                        <input
                          id={`${endpoint.id}-${param.name}`}
                          className={styles.tryInput}
                          placeholder={param.schema?.enum?.[0] ? String(param.schema.enum[0]) : param.name}
                          value={paramValues[param.name] ?? ''}
                          onChange={(e) => setParamValues((prev) => ({ ...prev, [param.name]: e.target.value }))}
                        />
                      </div>
                    ))}
                  </div>
                )}
                {endpoint.method !== 'GET' && (
                  <div className={styles.tryField}>
                    <label htmlFor={`${endpoint.id}-body`}>{copy.bodyLabel}</label>
                    <textarea
                      id={`${endpoint.id}-body`}
                      className={styles.tryTextarea}
                      value={bodyInput}
                      onChange={(e) => setBodyInput(e.target.value)}
                    />
                  </div>
                )}
                <div className={styles.tryActions}>
                  <Button
                    size="small"
                    variant="solid"
                    color="primary"
                    disabled={sending}
                    onClick={runLiveRequest}
                  >
                    {sending ? copy.sending : copy.sendRequest}
                  </Button>
                  <span className={styles.tryHint}>{copy.tryHint}</span>
                </div>
                {liveResult && (
                  <div className={styles.codeBlock}>
                    <div className={styles.codeBar}>
                      <span>
                        {copy.responseHeader} · HTTP {liveResult.status || 'ERR'} · {liveResult.ms} ms
                      </span>
                      <CopyButton value={liveResult.body} label={copy.copy} copiedLabel={copy.copied} />
                    </div>
                    <pre><code>{liveResult.body}</code></pre>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      )}
    </article>
  )
}

export default function ApiDocs({ standalone = false }: { standalone?: boolean }) {
  const [lang] = useLang()
  const copy = COPY[lang]
  useDocumentTitle(copy.pageTitle)
  const heroGlow = usePointerGlow<HTMLElement>()

  const [doc, setDoc] = useState<OpenApiDocument | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reloadTick, setReloadTick] = useState(0)
  const [query, setQuery] = useState('')
  const [selectedTag, setSelectedTag] = useState<string>('all')
  const [selectedMethod, setSelectedMethod] = useState<HttpMethod | 'ALL'>('ALL')

  useEffect(() => {
    let active = true
    setError(null)
    fetch('/api/openapi.json', { headers: { Accept: 'application/json' } })
      .then(async (res) => {
        if (!res.ok) throw new Error(`HTTP ${res.status}`)
        return (await res.json()) as OpenApiDocument
      })
      .then((parsed) => {
        if (active) setDoc(parsed)
      })
      .catch(() => {
        if (active) setError(copy.loadError)
      })
    return () => { active = false }
  }, [reloadTick, copy.loadError])

  const allEndpoints = useMemo(() => (doc ? parseEndpoints(doc) : []), [doc])

  const tagOrder = useMemo(() => {
    const order = (doc?.tags ?? []).map((t) => t.name)
    for (const ep of allEndpoints) {
      if (!order.includes(ep.tag)) order.push(ep.tag)
    }
    return order
  }, [doc, allEndpoints])

  const filteredBySearchAndMethod = useMemo(() => {
    const q = query.trim().toLowerCase()
    return allEndpoints.filter((ep) => {
      if (selectedMethod !== 'ALL' && ep.method !== selectedMethod) return false
      if (!q) return true
      return (
        ep.path.toLowerCase().includes(q)
        || ep.summary.toLowerCase().includes(q)
        || ep.method.toLowerCase().includes(q)
        || ep.tag.toLowerCase().includes(q)
      )
    })
  }, [allEndpoints, query, selectedMethod])

  const countsByTag = useMemo(() => {
    const map = new Map<string, number>()
    for (const ep of filteredBySearchAndMethod) {
      map.set(ep.tag, (map.get(ep.tag) ?? 0) + 1)
    }
    return map
  }, [filteredBySearchAndMethod])

  const visibleGroups = useMemo(() => {
    const grouped = new Map<string, ParsedEndpoint[]>()
    for (const ep of filteredBySearchAndMethod) {
      if (selectedTag !== 'all' && ep.tag !== selectedTag) continue
      const bucket = grouped.get(ep.tag)
      if (bucket) bucket.push(ep)
      else grouped.set(ep.tag, [ep])
    }
    return tagOrder
      .filter((tag) => grouped.has(tag))
      .map((tag) => ({
        tag,
        label: TAG_LABELS[tag]?.[lang] ?? tag,
        endpoints: grouped.get(tag) ?? [],
      }))
  }, [filteredBySearchAndMethod, selectedTag, tagOrder, lang])

  const totalVisible = useMemo(
    () => visibleGroups.reduce((acc, g) => acc + g.endpoints.length, 0),
    [visibleGroups],
  )

  const origin = typeof window !== 'undefined' ? window.location.origin : ''

  const bodyContent = (
    <div className={standalone ? styles.container : styles.embeddedContainer}>
      <aside className={styles.sidebar} aria-label={copy.tocGroups}>
        <div className={styles.searchWrap}>
          <span className={styles.searchIcon} aria-hidden="true">
            <Icon name="search" size={14} />
          </span>
          <input
            type="search"
            className={styles.searchInput}
            placeholder={copy.searchPlaceholder}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            aria-label={copy.searchPlaceholder}
          />
        </div>

        <div className={styles.tocSection}>
          <p className={styles.tocTitle}>{copy.tocQuick}</p>
          <ul className={styles.tocList}>
            <li>
              <button
                type="button"
                className={styles.tocItem}
                data-active={selectedTag === 'all' ? 'true' : undefined}
                onClick={() => setSelectedTag('all')}
              >
                <span>{copy.allGroups}</span>
                <span className={styles.tocCount}>{filteredBySearchAndMethod.length}</span>
              </button>
            </li>
          </ul>
        </div>

        <div className={styles.tocSection}>
          <p className={styles.tocTitle}>{copy.tocGroups}</p>
          <ul className={styles.tocList}>
            {tagOrder.map((tag) => {
              const count = countsByTag.get(tag) ?? 0
              const label = TAG_LABELS[tag]?.[lang] ?? tag
              return (
                <li key={tag}>
                  <button
                    type="button"
                    className={styles.tocItem}
                    data-active={selectedTag === tag ? 'true' : undefined}
                    onClick={() => setSelectedTag(tag)}
                  >
                    <span>{label}</span>
                    <span className={styles.tocCount}>{count}</span>
                  </button>
                </li>
              )
            })}
          </ul>
        </div>
      </aside>

      <main className={styles.main}>
        <header
          ref={heroGlow.ref}
          onPointerMove={heroGlow.onPointerMove}
          onPointerLeave={heroGlow.onPointerLeave}
          className={styles.hero}
        >
          <div className={styles.heroTop}>
            <h1 className={styles.heroTitle}>{copy.pageTitle}</h1>
            <div className={styles.heroMeta}>
              <span className={styles.metaPill}>
                {copy.versionLabel} <strong>v{doc?.info?.version ?? '1.0.0'}</strong>
              </span>
              <span className={styles.metaPill}>
                <strong>{allEndpoints.length}</strong> {copy.endpointsUnit}
              </span>
            </div>
          </div>
          <p className={styles.heroLead}>{copy.lead}</p>
        </header>

        <section className={styles.guideGrid} aria-label={copy.tocGuide}>
          <div className={styles.guideCard}>
            <div className={styles.guideHead}>
              <h3><Icon name="code" size={14} />{copy.baseUrlTitle}</h3>
              <CopyButton value={`${origin}/api`} label={copy.copy} copiedLabel={copy.copied} />
            </div>
            <p className={styles.guideDesc}>{copy.baseUrlDesc}</p>
            <div className={styles.codeLine}>
              <code>{origin}/api</code>
            </div>
          </div>

          <div className={styles.guideCard}>
            <div className={styles.guideHead}>
              <h3><Icon name="key" size={14} />{copy.tokenAuthTitle}</h3>
              <CopyButton value="Authorization: Bearer <token>" label={copy.copy} copiedLabel={copy.copied} />
            </div>
            <p className={styles.guideDesc}>{copy.tokenAuthDesc}</p>
            <div className={styles.codeLine}>
              <code>Authorization: Bearer &lt;token&gt;</code>
            </div>
          </div>

          <div className={styles.guideCard}>
            <div className={styles.guideHead}>
              <h3><Icon name="admin" size={14} />{copy.sessionAuthTitle}</h3>
              <CopyButton value="X-CSRF-Token: <forged_csrf>" label={copy.copy} copiedLabel={copy.copied} />
            </div>
            <p className={styles.guideDesc}>{copy.sessionAuthDesc}</p>
            <div className={styles.codeLine}>
              <code>X-CSRF-Token: &lt;forged_csrf&gt;</code>
            </div>
          </div>
        </section>

        <div className={styles.filterBar}>
          <div className={styles.methodTabs} role="tablist" aria-label="HTTP method filter">
            <button
              type="button"
              role="tab"
              aria-selected={selectedMethod === 'ALL'}
              data-active={selectedMethod === 'ALL'}
              className={styles.methodTab}
              onClick={() => setSelectedMethod('ALL')}
            >
              {copy.allMethods}
            </button>
            {METHODS.map((m) => (
              <button
                key={m}
                type="button"
                role="tab"
                aria-selected={selectedMethod === m}
                data-active={selectedMethod === m}
                className={styles.methodTab}
                onClick={() => setSelectedMethod(m)}
              >
                {m}
              </button>
            ))}
          </div>
          <span className={styles.resultCount}>
            {totalVisible} {copy.endpointsUnit}
          </span>
        </div>

        {error ? (
          <Alert
            color="danger"
            variant="subtle"
            size="small"
            action={<Button size="small" variant="ghost" onClick={() => setReloadTick((n) => n + 1)}>{copy.retry}</Button>}
          >
            {error}
          </Alert>
        ) : !doc ? (
          <LoadingState size="small" />
        ) : visibleGroups.length === 0 ? (
          <div className={styles.emptyState}>{copy.noResults}</div>
        ) : (
          visibleGroups.map((group) => (
            <section key={group.tag} id={`docs-${group.tag}`} className={styles.group}>
              <header className={styles.groupHeader}>
                <div className={styles.groupTitleWrap}>
                  <h2>{group.label}</h2>
                  <code className={styles.groupTagCode}>/{group.tag}</code>
                </div>
                <span className={styles.tocCount}>{group.endpoints.length}</span>
              </header>
              <div className={styles.endpointList}>
                {group.endpoints.map((endpoint) => (
                  <EndpointCard key={endpoint.id} endpoint={endpoint} origin={origin} copy={copy} />
                ))}
              </div>
            </section>
          ))
        )}
      </main>
    </div>
  )

  if (!standalone) return bodyContent

  return (
    <div className={styles.page}>
      <div className={styles.headerWrap}>
        <PublicHeader landing />
      </div>
      {bodyContent}
    </div>
  )
}
