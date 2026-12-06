// API wrappers for the forged backend.

import { repositoryFileSegment } from './repoPaths'

export class ApiError extends Error {
  constructor(public status: number, message: string, public data?: unknown) {
    super(message)
  }
}

function readCookie(name: string): string {
  const m = document.cookie.match(new RegExp('(?:^|; )' + name + '=([^;]+)'))
  return m ? decodeURIComponent(m[1]) : ''
}

// Bootstraps the CSRF cookie on first call by issuing a HEAD/GET that the
// backend will respond to with a Set-Cookie. Subsequent requests reuse it.
let csrfBootstrapped = false
async function ensureCSRF(): Promise<string> {
  let tok = readCookie('forged_csrf')
  if (!tok && !csrfBootstrapped) {
    csrfBootstrapped = true
    try { await fetch('/api/health', { credentials: 'include' }) } catch {}
    tok = readCookie('forged_csrf')
  }
  return tok
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = {}
  if (body) headers['Content-Type'] = 'application/json'
  const isWrite = method !== 'GET' && method !== 'HEAD' && method !== 'OPTIONS'
  if (isWrite) {
    const tok = await ensureCSRF()
    if (tok) headers['X-CSRF-Token'] = tok
  }
  const init: RequestInit = {
    method,
    credentials: 'include',
    headers,
    body: body ? JSON.stringify(body) : undefined,
  }
  const res = await fetch(path, init)
  if (res.status === 204) return undefined as T
  const text = await res.text()
  let data: unknown = null
  if (text) {
    try {
      data = JSON.parse(text)
    } catch {
      data = text
    }
  }
  if (!res.ok) {
    const errField = data !== null && typeof data === 'object' && 'error' in data
      ? (data as { error?: unknown }).error
      : undefined
    const msg = errField || data || res.statusText
    throw new ApiError(res.status, typeof msg === 'string' ? msg : JSON.stringify(msg), data)
  }
  return data as T
}

// Public so direct fetch() callers (file upload, asset upload, smart-http git,
// raw .delete with body) can also include the CSRF token.
export async function csrfHeader(): Promise<Record<string, string>> {
  const tok = await ensureCSRF()
  return tok ? { 'X-CSRF-Token': tok } : {}
}

export const api = {
  get: <T>(p: string) => request<T>('GET', p),
  post: <T>(p: string, body?: unknown) => request<T>('POST', p, body),
  put: <T>(p: string, body?: unknown) => request<T>('PUT', p, body),
  patch: <T>(p: string, body?: unknown) => request<T>('PATCH', p, body),
  // DELETE can carry an optional JSON body — RFC 7231 allows it (treated as
  // "implementation defined"). We use it for dismiss-reviewer which takes an
  // optional `reason` field.
  delete: <T>(p: string, body?: unknown) => request<T>('DELETE', p, body),
}

// --- types ---

export type User = {
  id: number
  username: string
  email: string
  is_admin: boolean
  email_verified?: boolean
}

export type Repo = {
  id: number
  owner: string
  name: string
  description: string
  is_private: boolean
  is_archived: boolean
  can_write?: boolean
  default_branch: string
  updated_at: string
  parent_id?: number | null
}

export type WikiPage = {
  name: string
  updated_at: string
  updated_by: string
}

export type Tag = {
  name: string
  commit: string
  object_id: string
  annotated: boolean
  message: string
  protected: boolean
  can_delete: boolean
}

export type TagCreateAccess = 'administrators' | 'writers' | 'nobody'
export type TagProtection = { id: number; pattern: string; allowed_to_create: TagCreateAccess; created_at: string }

export type Asset = {
  id: number
  name: string
  size: number
  content_type: string
  download_count: number
  url: string
  created_at: string
}

export type Release = {
  id: number
  tag: string
  name: string
  body: string
  is_draft: boolean
  is_prerelease: boolean
  author: string
  created_at: string
  updated_at: string
  assets?: Asset[]
}

export type Protection = {
  id: number
  pattern: string
  require_pr: boolean
  block_force_push: boolean
  block_deletion: boolean
  require_codeowner_review: boolean
  required_approvals: number
  created_at: string
}

export type ReviewComment = {
  id: number
  author: string
  file: string
  line: number
  side: 'old' | 'new'
  body: string
  created_at: string
  // migration 0020: thread-resolution state. Present on freshly-loaded rows
  // from upgraded servers; older servers omit (which we treat as unresolved).
  resolved_at?: string
  resolved_by?: number
  // migration 0020: review_id groups inline comments under a batch submit.
  review_id?: number
  start_line?: number
}

export type BlameLine = {
  line: number
  hash: string
  author: string
  timestamp: string
  text: string
}

export type SearchHit = {
  repo_id: number
  owner: string
  repo: string
  ref: string
  path: string
  snippet: string
  is_private: boolean
}

// Activity payloads are free-form JSON written by the server; the fields
// below are the ones the UI reads. Unknown extras are preserved as `unknown`.
export type ActivityPayload = {
  repo?: { owner: string; name: string }
  ref?: string
  tag?: string
  pr?: { number: number; title?: string }
  issue?: { number: number; title?: string }
  [key: string]: unknown
}

export type ActivityEntry = {
  id: number
  actor: string
  kind: string
  payload: ActivityPayload
  created_at: string
}

export type Artifact = {
  id: number
  name: string
  size: number
  job_id: number
  created_at: string
  url: string
}

export type Branch = { name: string; commit: string }

export type Commit = {
  Hash: string
  Author: string
  Email: string
  Timestamp: string
  Subject: string
  Body: string
}

export type TreeEntry = {
  Name: string
  Type: 'blob' | 'tree'
  Mode: string
  Hash: string
  Size: number
}

export type FileDiff = {
  from: string
  to: string
  action: 'added' | 'modified' | 'deleted' | 'renamed'
  patch: string
  old_hash: string
  new_hash: string
}

export type CommitDetail = {
  commit: Commit
  parents: string[]
  files: FileDiff[]
}

export type CompareDetail = {
  base: string
  head: string
  base_sha: string
  head_sha: string
  ahead: number
  behind: number
  commits: Commit[]
  files: FileDiff[]
}

export type SSHKey = {
  id: number
  title: string
  fingerprint: string
  public_key: string
  created_at: string
  last_used_at?: string
}

export type Token = {
  id: number
  name: string
  scopes: string
  created_at: string
  last_used_at?: string
}

export type Collaborator = {
  user_id: number
  username: string
  perm: 'read' | 'write' | 'admin'
}

export type MergeStyle = 'ff' | 'squash' | 'rebase'

export type SecretProtectionMode = 'disabled' | 'monitor' | 'block'
export const secretProtectionModes = ['disabled', 'monitor', 'block'] as const satisfies readonly SecretProtectionMode[]
export type SecretProtectionPolicy = {
  mode: SecretProtectionMode
  inherited_minimum: SecretProtectionMode
  effective_mode: SecretProtectionMode
}
export type SecretFinding = { rule: string; object?: string; kind: 'blob' | 'tag' | 'commit'; line: number }
export type SecretScanResult = { complete: boolean; findings: SecretFinding[] | null }
export type SecretHistoryScan = {
  generation: number
  status: 'queued' | 'running' | 'complete' | 'partial' | 'failed' | 'canceled'
  total_objects: number
  checked_objects: number
  skipped_objects: number
  finding_count: number
  requested_at: string
  snapshot_at?: string
  finished_at?: string
  cleanup_pending: boolean
  reason?: string
  complete: boolean
  findings: SecretFinding[]
  next_after?: string
}
export type SecretScanEvent = SecretScanResult & {
  id: number
  at: string
  actor: string
  origin: 'push' | 'web' | 'fork' | 'history'
  outcome: 'blocked' | 'reported' | 'scanned'
  reason?: 'scan_limit' | 'timeout' | 'unavailable'
}

export type MergeQueueSetting = { branch: string; workflow: string; dependency_scan_job?: string; sast_scan_job?: string }
export type MergeQueueEntry = {
  id: number
  pr_number: number
  target_branch: string
  head_sha: string
  candidate_sha?: string
  pipeline_id?: number
  status: 'queued' | 'checking' | 'merged' | 'failed' | 'canceled'
  reason?: string
}

export type PR = {
  id: number
  number: number
  title: string
  description: string
  source_branch: string
  source_branch_name?: string
  target_branch: string
  state: 'open' | 'merged' | 'closed'
  is_draft: boolean
  author: string
  merge_commit?: string
  created_at: string
  updated_at: string
  closed_at?: string
  // Auto-merge arm — present only on the GET /pulls/:n endpoint.
  auto_merge?: {
    style: MergeStyle
    armed_by: string
    armed_at: string
    head_sha: string
    requires_confirmation?: boolean
  }
  merge_queue_required?: boolean
  merge_queue_entry?: MergeQueueEntry
  can_manage_merge_queue?: boolean
  can_refresh_fork?: boolean
  organization_approvals?: { required: number; approved: number }
}

export type Issue = {
  id: number
  number: number
  title: string
  description: string
  state: 'open' | 'closed'
  author: string
  created_at: string
  updated_at: string
  closed_at?: string
}

export type Comment = {
  id: number
  author: string
  body: string
  created_at: string
}

export type WebhookTransformer = 'raw' | 'slack' | 'dingtalk' | 'feishu'

export type Webhook = {
  id: number
  url: string
  events: string
  active: boolean
  created_at: string
  last_status: number
  last_at?: string
  transformer?: WebhookTransformer
}

export type Pipeline = {
  id: number
  commit_sha: string
  ref: string
  workflow: string
  status: 'pending' | 'running' | 'success' | 'failure' | 'canceled'
  trigger: string
  created_at: string
  started_at?: string
  finished_at?: string
}

export type DependencyReportSummary = {
  job_id: number
  job_name: string
  job_status: string
  package_count: number
  finding_count: number
  created_at: string
  rescan?: {
    status: 'pending' | 'complete' | 'unavailable'
    checked_at?: string
    finding_count: number
  }
}

export type DependencyFinding = {
  id: string
  ecosystem: string
  package: string
  version: string
  source?: string
}

export type DependencyReport = DependencyReportSummary & {
  findings: DependencyFinding[]
  rescan_findings?: DependencyFinding[]
}

export type SASTReportSummary = {
  job_id: number
  job_name: string
  job_status: string
  scanner: string
  scanned_files: number
  complete: boolean
  finding_count: number
  created_at: string
}

export type SASTFinding = {
  tool: string
  rule: string
  severity: string
  path?: string
  line?: number
}

export type SASTReport = SASTReportSummary & { findings: SASTFinding[] }

export type Job = {
  id: number
  name: string
  image: string
  status: string
  exit_code: number
  started_at?: string
  finished_at?: string
}

export type LogLine = {
  seq: number
  timestamp: string
  stream: 'stdout' | 'stderr' | 'system'
  line: string
}

// --- endpoints ---

type LoginTOTPChallenge = { totp_required: true; totp_token: string }

export type LoginResult =
  | { kind: 'user'; user: User }
  | { kind: 'totp'; totpToken: string }

function loginResult(response: User | LoginTOTPChallenge): LoginResult {
  if ('totp_required' in response) return { kind: 'totp', totpToken: response.totp_token }
  return { kind: 'user', user: response }
}

export const Auth = {
  me: () => api.get<User>('/api/auth/me'),
  login: async (username: string, password: string): Promise<LoginResult> =>
    loginResult(await api.post<User | LoginTOTPChallenge>('/api/auth/login', { username, password })),
  loginTOTP: async (totpToken: string, code: string): Promise<LoginResult> => {
    try {
      const r = await api.post<User>('/api/auth/login/totp', { totp_token: totpToken, code })
      return { kind: 'user', user: r }
    } catch (e) {
      // Server returns 401 with {error, totp_token} on wrong code → re-prompt.
      if (e instanceof ApiError && e.status === 401 && e.data && typeof e.data === 'object'
        && 'totp_token' in e.data && typeof e.data.totp_token === 'string') {
        return { kind: 'totp', totpToken: e.data.totp_token }
      }
      throw e
    }
  },
  logout: () => api.post<void>('/api/auth/logout'),
}

export type Passkey = {
  id: number
  name: string
  rp_id: string
  created_at: string
  last_used_at?: string
}
type PasskeyChallenge<Options> = { challenge_id: string; public_key: Options }
type PasskeyVerification = { password: string; totp_code?: string }

export const Passkeys = {
  available: () => api.get<{ available: boolean }>('/api/auth/passkeys'),
  list: () => api.get<{ available: boolean; passkeys: Passkey[]; totp_enabled: boolean }>('/api/account/passkeys'),
  beginRegistration: (input: PasskeyVerification & { name: string }) =>
    api.post<PasskeyChallenge<PublicKeyCredentialCreationOptionsJSON>>('/api/account/passkeys/register/begin', input),
  finishRegistration: (challenge_id: string, credential: unknown) =>
    api.post<Passkey>('/api/account/passkeys/register/finish', { challenge_id, credential }),
  remove: (id: number, input: PasskeyVerification) => api.delete<void>(`/api/account/passkeys/${id}`, input),
  beginLogin: () => api.post<PasskeyChallenge<PublicKeyCredentialRequestOptionsJSON>>('/api/auth/passkeys/login/begin'),
  finishLogin: async (challenge_id: string, credential: unknown) =>
    loginResult(await api.post<User | LoginTOTPChallenge>('/api/auth/passkeys/login/finish', { challenge_id, credential })),
}

export type ExternalIdentity = { id: number; provider: string; email: string; created_at: string; available: boolean }
export type IdentityProvider = { kind: 'oidc' | 'saml'; name: string; display_name: string }
type IdentityCredentials = { password?: string; totp_code?: string }

export const Identities = {
  list: () => api.get<{ identities: ExternalIdentity[]; providers: IdentityProvider[]; recent: boolean; totp_enabled: boolean }>('/api/account/identities'),
  begin: (provider: IdentityProvider, credentials: IdentityCredentials) => api.post<{ authorization_url: string }>(
    `/api/account/identities/${provider.kind}/${encodeURIComponent(provider.name)}/begin`, credentials),
  preview: (token: string) => api.post<{ provider: string; email: string }>('/api/account/identities/preview', { token }),
  confirm: (token: string) => api.post<ExternalIdentity>('/api/account/identities/confirm', { token }),
  unlink: (id: number, credentials: IdentityCredentials) => api.delete<void>(`/api/account/identities/${id}`, credentials),
}

const repoBase = (o: string, n: string) => `/api/repos/${encodeURIComponent(o)}/${encodeURIComponent(n)}`

export const Repos = {
  list: () => api.get<Repo[]>('/api/repos'),
  create: (name: string, description: string, isPrivate: boolean) =>
    api.post<Repo>('/api/repos', { name, description, is_private: isPrivate }),
  get: (o: string, n: string) => api.get<Repo>(repoBase(o, n)),
  update: (o: string, n: string, body: { description: string; is_private: boolean; default_branch: string }) =>
    api.patch<Repo>(repoBase(o, n), body),
  remove: (o: string, n: string) => api.delete<void>(repoBase(o, n)),
  branches: (o: string, n: string) => api.get<Branch[]>(`${repoBase(o, n)}/branches`),
  commits: (o: string, n: string, ref?: string, limit = 30) => {
    const q = new URLSearchParams()
    if (ref) q.set('ref', ref)
    q.set('limit', String(limit))
    return api.get<Commit[]>(`${repoBase(o, n)}/commits?${q}`)
  },
  commit: (o: string, n: string, hash: string) =>
    api.get<CommitDetail>(`${repoBase(o, n)}/commits/${hash}`),
  compare: (o: string, n: string, base: string, head: string) =>
    api.get<CompareDetail>(`${repoBase(o, n)}/compare?base=${encodeURIComponent(base)}&head=${encodeURIComponent(head)}`),
  tree: (o: string, n: string, ref: string, path = '') =>
    api.get<TreeEntry[]>(`${repoBase(o, n)}/tree/${repositoryFileSegment(ref, path)}`),
  blobURL: (o: string, n: string, ref: string, path: string) =>
    `${repoBase(o, n)}/blob/${repositoryFileSegment(ref, path)}`,
  blobText: async (o: string, n: string, ref: string, path: string) => {
    const r = await fetch(`${repoBase(o, n)}/blob/${repositoryFileSegment(ref, path)}`, { credentials: 'include' })
    if (!r.ok) throw new ApiError(r.status, `HTTP ${r.status}`)
    return r.text()
  },
}

export const Keys = {
  list: () => api.get<SSHKey[]>('/api/user/keys'),
  add: (title: string, public_key: string) =>
    api.post<{ id: number }>('/api/user/keys', { title, public_key }),
  remove: (id: number) => api.delete<void>(`/api/user/keys/${id}`),
}

export const Tokens = {
  list: () => api.get<Token[]>('/api/user/tokens'),
  create: (name: string, scopes: string) =>
    api.post<{ token: Token; plain: string }>('/api/user/tokens', { name, scopes }),
  remove: (id: number) => api.delete<void>(`/api/user/tokens/${id}`),
}

export const Collabs = {
  list: (o: string, n: string) => api.get<Collaborator[]>(`${repoBase(o, n)}/collaborators`),
  add: (o: string, n: string, username: string, perm: string) =>
    api.post<Collaborator>(`${repoBase(o, n)}/collaborators`, { username, perm }),
  remove: (o: string, n: string, userID: number) =>
    api.delete<void>(`${repoBase(o, n)}/collaborators/${userID}`),
}

export const PRs = {
  list: (o: string, n: string, state = 'open') =>
    api.get<PR[]>(`${repoBase(o, n)}/prs?state=${state}`),
  create: (o: string, n: string, body: { title: string; description: string; source_branch: string; target_branch: string }) =>
    api.post<PR>(`${repoBase(o, n)}/prs`, body),
  get: (o: string, n: string, num: number) => api.get<PR>(`${repoBase(o, n)}/prs/${num}`),
  diff: (o: string, n: string, num: number) => api.get<CompareDetail>(`${repoBase(o, n)}/prs/${num}/diff`),
  comments: (o: string, n: string, num: number) =>
    api.get<Comment[]>(`${repoBase(o, n)}/prs/${num}/comments`),
  addComment: (o: string, n: string, num: number, body: string) =>
    api.post<Comment>(`${repoBase(o, n)}/prs/${num}/comments`, { body }),
  action: (o: string, n: string, num: number, action: 'merge' | 'close' | 'reopen') =>
    api.post<PR>(`${repoBase(o, n)}/prs/${num}/action`, { action }),
}

export const Issues = {
  list: (o: string, n: string, state = 'open') =>
    api.get<Issue[]>(`${repoBase(o, n)}/issues?state=${state}`),
  create: (o: string, n: string, body: { title: string; description: string }) =>
    api.post<Issue>(`${repoBase(o, n)}/issues`, body),
  get: (o: string, n: string, num: number) => api.get<Issue>(`${repoBase(o, n)}/issues/${num}`),
  comments: (o: string, n: string, num: number) =>
    api.get<Comment[]>(`${repoBase(o, n)}/issues/${num}/comments`),
  addComment: (o: string, n: string, num: number, body: string) =>
    api.post<Comment>(`${repoBase(o, n)}/issues/${num}/comments`, { body }),
  action: (o: string, n: string, num: number, action: 'close' | 'reopen') =>
    api.post<Issue>(`${repoBase(o, n)}/issues/${num}/action`, { action }),
}

export const Webhooks = {
  list: (o: string, n: string) => api.get<Webhook[]>(`${repoBase(o, n)}/webhooks`),
  create: (o: string, n: string, body: { url: string; secret: string; events: string; transformer?: string }) =>
    api.post<{ id: number }>(`${repoBase(o, n)}/webhooks`, body),
  remove: (o: string, n: string, id: number) =>
    api.delete<void>(`${repoBase(o, n)}/webhooks/${id}`),
}

export const Pipelines = {
  list: (o: string, n: string, limit = 50) =>
    api.get<Pipeline[]>(`${repoBase(o, n)}/pipelines?limit=${limit}`),
  get: (o: string, n: string, id: number) =>
    api.get<{ pipeline: Pipeline; jobs: Job[] }>(`${repoBase(o, n)}/pipelines/${id}`),
  jobLogs: (o: string, n: string, jobID: number, fromSeq = 0) =>
    api.get<LogLine[]>(`${repoBase(o, n)}/jobs/${jobID}/logs?from=${fromSeq}`),
  jobLogStreamURL: (o: string, n: string, jobID: number) =>
    `${repoBase(o, n)}/jobs/${jobID}/logs/stream`,
  cancel: (o: string, n: string, id: number) =>
    api.post<void>(`${repoBase(o, n)}/pipelines/${id}/cancel`),
  retry: (o: string, n: string, id: number) =>
    api.post<{ new_pipeline_id: number }>(`${repoBase(o, n)}/pipelines/${id}/retry`),
  artifacts: (o: string, n: string, id: number) =>
    api.get<Artifact[]>(`${repoBase(o, n)}/pipelines/${id}/artifacts`),
  dependencyReports: (o: string, n: string, id: number) =>
    api.get<DependencyReportSummary[]>(`${repoBase(o, n)}/pipelines/${id}/dependency-reports`),
  dependencyReport: (o: string, n: string, id: number, jobID: number) =>
    api.get<DependencyReport>(`${repoBase(o, n)}/pipelines/${id}/dependency-reports/${jobID}`),
  sastReports: (o: string, n: string, id: number) =>
    api.get<SASTReportSummary[]>(`${repoBase(o, n)}/pipelines/${id}/sast-reports`),
  sastReport: (o: string, n: string, id: number, jobID: number) =>
    api.get<SASTReport>(`${repoBase(o, n)}/pipelines/${id}/sast-reports/${jobID}`),
}

export const Tags = {
  list: (o: string, n: string) => api.get<Tag[]>(`${repoBase(o, n)}/tags`),
  create: (o: string, n: string, name: string, target: string) =>
    api.post<Tag>(`${repoBase(o, n)}/tags`, { name, target }),
  remove: (o: string, n: string, tag: Tag) =>
    api.delete<void>(`${repoBase(o, n)}/tags?${new URLSearchParams({ name: tag.name, object_id: tag.object_id })}`),
}

export const TagProtections = {
  list: (o: string, n: string) => api.get<TagProtection[]>(`${repoBase(o, n)}/tag-protections`),
  save: (o: string, n: string, pattern: string, allowed_to_create: TagCreateAccess) =>
    api.post<{ id: number }>(`${repoBase(o, n)}/tag-protections`, { pattern, allowed_to_create }),
  remove: (o: string, n: string, id: number) => api.delete<void>(`${repoBase(o, n)}/tag-protections/${id}`),
}

export type PushMirror = {
  id: number
  url: string
  username: string
  has_credential: boolean
  enabled: boolean
  prune_deleted: boolean
  overwrite_diverged: boolean
  status: 'pending' | 'running' | 'success' | 'failed' | 'diverged' | 'paused'
  last_error?: string
  last_success_at?: string
  next_run_at_ms: number
}

type PushMirrorChanges = Partial<Pick<PushMirror, 'username' | 'enabled' | 'prune_deleted' | 'overwrite_diverged'>> & {
  token?: string
}

export const PushMirrors = {
  list: (o: string, n: string) =>
    api.get<{ available: boolean; mirrors: PushMirror[] }>(`${repoBase(o, n)}/push-mirrors`),
  create: (o: string, n: string, body: PushMirrorChanges & { url: string }) =>
    api.post<PushMirror>(`${repoBase(o, n)}/push-mirrors`, body),
  update: (o: string, n: string, id: number, body: PushMirrorChanges) =>
    api.patch<PushMirror>(`${repoBase(o, n)}/push-mirrors/${id}`, body),
  sync: (o: string, n: string, id: number) =>
    api.post<PushMirror>(`${repoBase(o, n)}/push-mirrors/${id}/sync`),
  remove: (o: string, n: string, id: number) =>
    api.delete<void>(`${repoBase(o, n)}/push-mirrors/${id}`),
}

export const Releases = {
  list: (o: string, n: string) => api.get<Release[]>(`${repoBase(o, n)}/releases`),
  create: (o: string, n: string, body: { tag: string; name: string; body: string; is_draft: boolean; is_prerelease: boolean }) =>
    api.post<Release>(`${repoBase(o, n)}/releases`, body),
  get: (o: string, n: string, tag: string) =>
    api.get<Release>(`${repoBase(o, n)}/releases/${encodeURIComponent(tag)}`),
  update: (o: string, n: string, tag: string, body: { name: string; body: string; is_draft: boolean; is_prerelease: boolean }) =>
    api.patch<Release>(`${repoBase(o, n)}/releases/${encodeURIComponent(tag)}`, body),
  remove: (o: string, n: string, tag: string) =>
    api.delete<void>(`${repoBase(o, n)}/releases/${encodeURIComponent(tag)}`),
  uploadAsset: async (o: string, n: string, tag: string, file: File) => {
    const r = await fetch(`${repoBase(o, n)}/releases/${encodeURIComponent(tag)}/assets/${encodeURIComponent(file.name)}`, {
      method: 'PUT',
      credentials: 'include',
      headers: { 'Content-Type': file.type || 'application/octet-stream', ...(await csrfHeader()) },
      body: file,
    })
    if (!r.ok) throw new ApiError(r.status, await r.text())
    return r.json() as Promise<{ id: number; size: number }>
  },
}

export const Protections = {
  list: (o: string, n: string) => api.get<Protection[]>(`${repoBase(o, n)}/protections`),
  create: (o: string, n: string, body: Omit<Protection, 'id' | 'created_at'>) =>
    api.post<{ id: number }>(`${repoBase(o, n)}/protections`, body),
  remove: (o: string, n: string, id: number) =>
    api.delete<void>(`${repoBase(o, n)}/protections/${id}`),
}

export const Reviews = {
  list: (o: string, n: string, num: number) =>
    api.get<ReviewComment[]>(`${repoBase(o, n)}/prs/${num}/reviews`),
  add: (o: string, n: string, num: number, body: { file: string; line: number; side: 'old' | 'new'; body: string }) =>
    api.post<ReviewComment>(`${repoBase(o, n)}/prs/${num}/reviews`, body),

  // Batch submit (migration 0020): one verdict + body + N inline comments, atomic.
  submit: (
    o: string,
    n: string,
    num: number,
    body: {
      verdict: 'approve' | 'request_changes' | 'comment'
      head_sha?: string
      body: string
      comments: { file: string; line: number; start_line?: number; side?: 'old' | 'new'; body: string }[]
    },
  ) =>
    api.post<{
      review: BatchReview
      comments: ReviewComment[]
    }>(`${repoBase(o, n)}/pulls/${num}/reviews/submit`, body),

  // Chronological log of batch submissions.
  listSubmitted: (o: string, n: string, num: number) =>
    api.get<BatchReview[]>(`${repoBase(o, n)}/pulls/${num}/reviews/list`),

  // Thread (file, line) resolve / unresolve.
  resolveThread: (o: string, n: string, num: number, body: { file: string; line: number }) =>
    api.post<{ affected: number; resolved: boolean }>(`${repoBase(o, n)}/pulls/${num}/threads/resolve`, body),
  unresolveThread: (o: string, n: string, num: number, body: { file: string; line: number }) =>
    api.post<{ affected: number; resolved: boolean }>(`${repoBase(o, n)}/pulls/${num}/threads/unresolve`, body),

  // Dismiss a reviewer's verdict (admin / repo writer).
  dismiss: (o: string, n: string, num: number, reviewerID: number, body: { reason?: string }) =>
    api.delete<void>(`${repoBase(o, n)}/pulls/${num}/reviewers/${reviewerID}/verdict`, body),
}

// Auto-merge (migration 0024). Arm: pipeline-pass triggers merge. Disarm: cancel.
export const AutoMerge = {
  enable: (
    o: string,
    n: string,
    num: number,
    body: { style?: MergeStyle; title?: string; body?: string; head_sha?: string; confirm?: boolean },
  ) =>
    api.put<{ armed: true; style: string; armed_by: string; head_sha: string }>(
      `${repoBase(o, n)}/pulls/${num}/auto-merge`,
      body,
    ),
  disable: (o: string, n: string, num: number) =>
    api.delete<void>(`${repoBase(o, n)}/pulls/${num}/auto-merge`),
}

export const MergeQueue = {
  settings: (o: string, n: string) => api.get<MergeQueueSetting[]>(`${repoBase(o, n)}/merge-queue`),
  configure: (o: string, n: string, setting: MergeQueueSetting) =>
    api.put<MergeQueueSetting>(`${repoBase(o, n)}/merge-queue`, setting),
  history: (o: string, n: string, branch: string) =>
    api.get<MergeQueueEntry[]>(`${repoBase(o, n)}/merge-queue?branch=${encodeURIComponent(branch)}`),
  add: (o: string, n: string, num: number) =>
    api.put<MergeQueueEntry>(`${repoBase(o, n)}/pulls/${num}/merge-queue`),
  remove: (o: string, n: string, num: number) =>
    api.delete<void>(`${repoBase(o, n)}/pulls/${num}/merge-queue`),
}

export const SecretProtection = {
  get: (o: string, n: string) =>
    api.get<SecretProtectionPolicy & { events: SecretScanEvent[] }>(`${repoBase(o, n)}/secret-protection`),
  set: (o: string, n: string, mode: SecretProtectionMode) =>
    api.put<SecretProtectionPolicy>(`${repoBase(o, n)}/secret-protection`, { mode }),
  scan: (o: string, n: string) =>
    api.post<SecretHistoryScan>(`${repoBase(o, n)}/secret-protection/scan?background=1`),
  history: (o: string, n: string, cursor?: { generation: number; after: string }) =>
    api.get<SecretHistoryScan | null>(`${repoBase(o, n)}/secret-protection/scan${cursor
      ? `?generation=${cursor.generation}&after=${encodeURIComponent(cursor.after)}` : ''}`),
}

// Manual job trigger (when: manual gate).
export const ManualJob = {
  trigger: (o: string, n: string, pipelineID: number, jobID: number) =>
    api.post<void>(`${repoBase(o, n)}/pipelines/${pipelineID}/jobs/${jobID}/trigger`),
}

export type BatchReview = {
  id: number
  pr_id: number
  author_id: number
  author: string
  verdict: 'approve' | 'request_changes' | 'comment'
  body: string
  head_sha: string
  submitted_at: string
}

export const Stars = {
  status: (o: string, n: string) =>
    api.get<{ starred: boolean; count: number }>(`${repoBase(o, n)}/star`),
  star: (o: string, n: string) =>
    api.post<{ starred: boolean; count: number }>(`${repoBase(o, n)}/star`),
  unstar: (o: string, n: string) =>
    api.delete<{ starred: boolean; count: number }>(`${repoBase(o, n)}/star`),
}

export const FileOps = {
  history: (o: string, n: string, ref: string, path: string) =>
    api.get<Commit[]>(`${repoBase(o, n)}/history/${repositoryFileSegment(ref, path)}`),
  blame: (o: string, n: string, ref: string, path: string) =>
    api.get<BlameLine[]>(`${repoBase(o, n)}/blame/${repositoryFileSegment(ref, path)}`),
  languages: (o: string, n: string) =>
    api.get<{ languages: Record<string, number>; total: number }>(`${repoBase(o, n)}/languages`),
  activity: (o: string, n: string, limit = 30) =>
    api.get<ActivityEntry[]>(`${repoBase(o, n)}/activity?limit=${limit}`),
  archive: (o: string, n: string, archived: boolean) =>
    api.post<Repo>(`${repoBase(o, n)}/archive`, { archived }),
}

export const Search = {
  query: (q: string) => api.get<SearchHit[]>(`/api/search?q=${encodeURIComponent(q)}`),

  // Semantic search (migration 0022). Per-repo; runs the query through the
  // embedding model and ranks by cosine similarity against indexed files.
  // Returns `indexed_count: 0` when no files are indexed yet — surface the
  // `hint` field to suggest running /ai/reindex.
  semantic: (o: string, n: string, query: string, topK = 10) =>
    api.post<{
      hits: { file: string; score: number; sha256: string; snippet: string }[]
      indexed_count: number
      model?: string
      hint?: string
    }>(`${repoBase(o, n)}/search/semantic`, { query, top_k: topK }),

  // Kick off the background indexer. Returns immediately; results visible
  // via /search/semantic on subsequent queries.
  reindex: (o: string, n: string) =>
    api.post<{ queued: boolean; max_files_pass: number; current_indexed: number; hint?: string }>(
      `${repoBase(o, n)}/ai/reindex`,
    ),
}

export const Diagnoses = {
  // GET pipeline diagnoses (migration 0022). Newest first.
  list: (o: string, n: string, pipelineID: number) =>
    api.get<{ id: number; body: string; model: string; created_at: string; job_id?: number }[]>(
      `${repoBase(o, n)}/pipelines/${pipelineID}/diagnoses`,
    ),
}

export const Profile = {
  get: (username: string) =>
    api.get<{ user: User; repos: Repo[]; starred: Repo[]; activity: ActivityEntry[] }>(`/api/users/${encodeURIComponent(username)}`),
}

export const Health = () => api.get<{ status: string; db: boolean; runtime?: 'go' | 'rust'; version?: string; go_version: string; goroutines: number; num_cpu: number; git_present: boolean }>('/api/health')

export type Label = { id: number; name: string; color: string; description: string }
export type Milestone = { id: number; title: string; description: string; state: 'open' | 'closed'; due_at?: string; created_at: string }
export type Reviewer = { user_id: number; username: string; state: 'pending' | 'approved' | 'changes_requested'; decided_at?: string; stale?: boolean }
export type Secret = { id: number; name: string; updated_at: string }
export type Notif = { id: number; kind: string; summary: string; url: string; created_at: string; read_at?: string | null; repo_id?: number }

export const AI = {
  status: () => api.get<{ enabled: boolean; model: string }>('/api/ai/status'),
  reviewPR: (o: string, n: string, num: number) =>
    api.post<{ comments: ReviewComment[]; model: string }>(`${repoBase(o, n)}/prs/${num}/ai-review`),
  explain: (language: string, code: string) =>
    api.post<{ explanation: string; model: string }>('/api/ai/explain', { language, code }),
  diagnosePipeline: (o: string, n: string, id: number) =>
    api.post<{ diagnosis: string; model: string }>(`${repoBase(o, n)}/pipelines/${id}/ai-diagnose`),
  commitMessage: (diff: string) =>
    api.post<{ message: string; model: string }>('/api/ai/commit-msg', { diff }),

  // Server-computed-diff commit-msg (migration 0022): client sends base+head
  // refs; server runs the diff. Saves uploading megabytes of patch text.
  commitMessageFromDiff: (o: string, n: string, body: { base: string; head: string }) =>
    api.post<{ message: string; model: string }>(`${repoBase(o, n)}/ai/commit-msg-from-diff`, body),

  // Stale-PR nudge: server gathers age/idle/reviewers/CI and asks the model
  // what the PR is blocked on. Drafts only — nothing is posted.
  nudgePR: (o: string, n: string, num: number, lang?: 'zh' | 'en') =>
    api.post<AIPRNudge>(`${repoBase(o, n)}/prs/${num}/ai-nudge`, { lang }),

  // Risk files: churn over the default branch + test-pair heuristic, then
  // the model picks the riskiest files and suggests refactors.
  riskFiles: (o: string, n: string, body: { days?: number; lang?: 'zh' | 'en' }) =>
    api.post<AIRiskReport>(`${repoBase(o, n)}/ai/risk-files`, body),
}

export type AIPRNudge = {
  headline: string
  blocked_on: 'author' | 'reviewer' | 'ci' | 'scope' | 'unknown'
  review_comment: string
  nudge_message: string
  next_action: string
  stats: {
    days_open: number
    days_idle: number
    reviewers: { username: string; state: string }[]
    comment_count: number
    files_changed: number
    additions: number
    deletions: number
    pipeline_state?: string
  }
  model: string
}

export type AIRiskReport = {
  headline: string
  picks: { path: string; why_risky: string; refactor_suggestion: string }[]
  files: { path: string; commits: number; authors: number; has_test_pair: boolean; last_modified: string }[]
  lookback_days: number
  model: string
}

export const Labels = {
  list: (o: string, n: string) => api.get<Label[]>(`${repoBase(o, n)}/labels`),
  create: (o: string, n: string, body: { name: string; color: string; description: string }) =>
    api.post<{ id: number }>(`${repoBase(o, n)}/labels`, body),
  remove: (o: string, n: string, id: number) =>
    api.delete<void>(`${repoBase(o, n)}/labels/${id}`),
  setIssue: (o: string, n: string, num: number, label_ids: number[]) =>
    api.put<void>(`${repoBase(o, n)}/issues/${num}/labels`, { label_ids }),
  setPR: (o: string, n: string, num: number, label_ids: number[]) =>
    api.put<void>(`${repoBase(o, n)}/prs/${num}/labels`, { label_ids }),
}

export const Milestones = {
  list: (o: string, n: string, state?: string) =>
    api.get<Milestone[]>(`${repoBase(o, n)}/milestones${state ? '?state=' + state : ''}`),
  create: (o: string, n: string, body: { title: string; description: string; due_at?: string }) =>
    api.post<{ id: number }>(`${repoBase(o, n)}/milestones`, body),
}

export const Reviewers = {
  list: (o: string, n: string, num: number) =>
    api.get<Reviewer[]>(`${repoBase(o, n)}/prs/${num}/reviewers`),
  request: (o: string, n: string, num: number, username: string) =>
    api.post<void>(`${repoBase(o, n)}/prs/${num}/reviewers`, { username }),
  remove: (o: string, n: string, num: number, userID: number) =>
    api.delete<void>(`${repoBase(o, n)}/prs/${num}/reviewers/${userID}`),
  action: (o: string, n: string, num: number, action: 'approve' | 'request_changes', head_sha?: string) =>
    api.post<void>(`${repoBase(o, n)}/prs/${num}/review-action`, { action, head_sha }),
}

export const Secrets = {
  list: (o: string, n: string) => api.get<Secret[]>(`${repoBase(o, n)}/secrets`),
  put: (o: string, n: string, name: string, value: string) =>
    api.put<{ id: number }>(`${repoBase(o, n)}/secrets`, { name, value }),
  remove: (o: string, n: string, name: string) =>
    api.delete<void>(`${repoBase(o, n)}/secrets/${encodeURIComponent(name)}`),
}

export const Watches = {
  status: (o: string, n: string) => api.get<{ watching: boolean }>(`${repoBase(o, n)}/watch`),
  watch: (o: string, n: string) => api.post<{ watching: boolean }>(`${repoBase(o, n)}/watch`),
  unwatch: (o: string, n: string) => api.delete<{ watching: boolean }>(`${repoBase(o, n)}/watch`),
}

export const Notifications = {
  list: (unreadOnly = false, limit = 50) =>
    api.get<Notif[]>(`/api/notifications?limit=${limit}${unreadOnly ? '&unread=1' : ''}`),
  unreadCount: () => api.get<{ unread: number }>('/api/notifications/unread-count'),
  markRead: (id: number) => api.post<void>(`/api/notifications/${id}/read`),
  markAllRead: () => api.post<void>('/api/notifications/read-all'),
}

// --- Round 6 ---

export type EntityHit = { kind: 'user' | 'repo'; id: number; name: string; description: string }

export const TOTP = {
  status: () => api.get<{ enabled: boolean }>('/api/account/totp'),
  enroll: () => api.post<{ secret: string; otpauth_url: string }>('/api/account/totp/enroll'),
  verify: (code: string) => api.post<void>('/api/account/totp/verify', { code }),
  disable: (code: string) => api.post<void>('/api/account/totp/disable', { code }),
}

export const GPG = {
  list: () => api.get<{ id: number; key_id: string; fingerprint: string; emails: string; created_at: string }[]>('/api/account/gpg-keys'),
  add: (public_key: string) => api.post<{ id: number; key_id: string; fingerprint: string }>('/api/account/gpg-keys', { public_key }),
  remove: (id: number) => api.delete<void>(`/api/account/gpg-keys/${id}`),
}

export const PRDrafts = {
  setDraft: (o: string, n: string, num: number, draft: boolean) =>
    api.post<PR>(`${repoBase(o, n)}/prs/${num}/draft`, { draft }),
}

export const Verify = {
  commit: (o: string, n: string, hash: string) =>
    api.get<{ verified: boolean; signed: boolean; signer: string; method: string }>(`${repoBase(o, n)}/commits/${hash}/verify`),
}

export const SiteSearch = {
  entities: (q: string) => api.get<EntityHit[]>(`/api/search/entities?q=${encodeURIComponent(q)}`),
}

export const Maintenance = {
  status: () => api.get<{ enabled: boolean; message: string }>('/api/admin/maintenance'),
  set: (enabled: boolean, message: string) =>
    api.post<{ enabled: boolean; message: string }>('/api/admin/maintenance', { enabled, message }),
}

// --- Round 7 ---

export type Reaction = { emoji: string; count: number; mine: boolean }
export type DiscoverRepo = { owner: string; name: string; description: string; stars: number; updated_at: string; topics?: string[]; license?: string }
export type ImportStatus = { id: number; url: string; status: 'pending' | 'running' | 'success' | 'failure'; error: string; created_at: string; finished_at?: string; target_repo_id?: number }

export const Files = {
  edit: (o: string, n: string, body: { branch: string; path: string; content: string; message: string }) =>
    api.put<{ sha: string; branch: string }>(`${repoBase(o, n)}/files`, body),
  remove: async (o: string, n: string, body: { branch: string; path: string; message: string }) => {
    const r = await fetch(`${repoBase(o, n)}/files`, {
      method: 'DELETE',
      credentials: 'include',
      headers: { 'Content-Type': 'application/json', ...(await csrfHeader()) },
      body: JSON.stringify(body),
    })
    if (!r.ok) throw new ApiError(r.status, await r.text())
    return r.json() as Promise<{ sha: string; branch: string }>
  },
}

export const Reactions = {
  list: (kind: 'pr' | 'issue' | 'review', id: number) =>
    api.get<Reaction[]>(`/api/comments/${kind}/${id}/reactions`),
  add: (kind: 'pr' | 'issue' | 'review', id: number, emoji: string) =>
    api.post<Reaction[]>(`/api/comments/${kind}/${id}/reactions`, { emoji }),
  remove: async (kind: 'pr' | 'issue' | 'review', id: number, emoji: string) => {
    const r = await fetch(`/api/comments/${kind}/${id}/reactions?emoji=${encodeURIComponent(emoji)}`, {
      method: 'DELETE', credentials: 'include', headers: await csrfHeader(),
    })
    if (!r.ok) throw new ApiError(r.status, await r.text())
    return r.json() as Promise<Reaction[]>
  },
}

export const Discover = {
  list: (sort: 'stars' | 'recent' = 'stars', limit = 30) =>
    api.get<DiscoverRepo[]>(`/api/discover?sort=${sort}&limit=${limit}`),
}

export const Import = {
  start: (body: { url: string; name?: string; token?: string }) =>
    api.post<{ import_id: number }>('/api/import', body),
  status: (id: number) => api.get<ImportStatus>(`/api/import/${id}`),
  list: () => api.get<ImportStatus[]>('/api/imports'),
}

// (Audit declared further down with full Round 23 surface; this stub kept the
// CSV-export URL helper around — moved in there.)

// --- Round 8: orgs, transfer, saved replies, body reactions ---

export type Org = { id: number; name: string; description: string; created_at: string; parent_id?: number }
export type OrgMember = { username: string; role: 'owner' | 'admin' | 'member'; joined_at: string }
type OrgCILimits = { pipeline_limit: number; runner_job_limit: number }
export type OrgCICapacity = OrgCILimits & {
  reserved_pipelines: number
  queued_pipelines: number
  running_runner_jobs: number
  queued_runner_jobs: number
}
export type OrgStorageUsage = {
  quota_bytes: number
  used_bytes: number
  git_bytes: number
  lfs_bytes: number
  release_bytes: number
  artifact_bytes: number
  cache_bytes: number
  package_bytes: number
  reserved_bytes: number
}
export type OrgUsageHistory = {
  org_id: number
  tracked_since: string
  from: string
  until: string
  days: {
    date: string
    storage: (OrgStorageUsage & { observed_at: string }) | null
    ci: {
      attempts_started: number
      attempts_finished: number
      interrupted_attempts: number
      local_run_ms: number
      runner_run_ms: number
    } | null
  }[]
}
export type OrgUsageStatement = {
  format_version: number
  month: string
  period_closed: boolean
  storage_sample_days: number
  ci_covered_days: number
  storage_byte_days: string
  ci_local_run_ms: string
  ci_runner_run_ms: string
  open_ci_attempts: number
  finalized_at: string | null
  report: OrgUsageHistory
}
export type SavedReply = { id: number; title: string; body: string }

export type GroupMergeApprovals = {
  group_id: number
  editable: boolean
  rules: { group_id: number; group: string; branch: string; required_approvals: number }[]
}

export const Orgs = {
  create: (name: string, description: string) => api.post<Org>('/api/orgs', { name, description }),
  get: (name: string) => api.get<{ org: Org; members: OrgMember[]; repos: Repo[] }>(`/api/orgs/${encodeURIComponent(name)}`),
  subgroups: (name: string) => api.get<Org[]>(`/api/groups/subgroups?${new URLSearchParams({ parent_path: name })}`),
  secretProtection: (name: string) =>
    api.get<SecretProtectionPolicy & { editable: boolean }>(`/api/groups/secret-protection?${new URLSearchParams({ path: name })}`),
  setSecretProtection: (name: string, mode: SecretProtectionMode) =>
    api.put<SecretProtectionPolicy & { editable: boolean }>(`/api/groups/secret-protection?${new URLSearchParams({ path: name })}`, { mode }),
  mergeApprovals: (name: string) =>
    api.get<GroupMergeApprovals>(`/api/groups/merge-approvals?${new URLSearchParams({ path: name })}`),
  setMergeApproval: (name: string, branch: string, required_approvals: number) =>
    api.put<GroupMergeApprovals>(`/api/groups/merge-approvals?${new URLSearchParams({ path: name })}`, { branch, required_approvals }),
  ciCapacity: (name: string) => api.get<OrgCICapacity>(`/api/orgs/${encodeURIComponent(name)}/ci-capacity`),
  setCILimits: (name: string, limits: OrgCILimits) => api.put<void>(`/api/orgs/${encodeURIComponent(name)}/ci-capacity`, limits),
  storageUsage: (name: string) => api.get<OrgStorageUsage>(`/api/orgs/${encodeURIComponent(name)}/storage`),
  usageHistory: (name: string, range?: { from: string; until: string }) =>
    api.get<OrgUsageHistory>(`/api/orgs/${encodeURIComponent(name)}/usage${range ? '?' + new URLSearchParams(range) : ''}`),
  monthlyUsage: (name: string, month: string) =>
    api.get<OrgUsageStatement>(`/api/orgs/${encodeURIComponent(name)}/usage/monthly/${encodeURIComponent(month)}`),
  finalizeMonthlyUsage: (name: string, month: string) =>
    api.put<OrgUsageStatement>(`/api/orgs/${encodeURIComponent(name)}/usage/monthly/${encodeURIComponent(month)}`),
  setStorageQuota: (name: string, quota_bytes: number) => api.put<void>(`/api/orgs/${encodeURIComponent(name)}/storage`, { quota_bytes }),
  update: (name: string, description: string) => api.patch<Org>(`/api/orgs/${encodeURIComponent(name)}`, { description }),
  addMember: (org: string, username: string, role: 'owner' | 'admin' | 'member') =>
    api.post<void>(`/api/orgs/${encodeURIComponent(org)}/members`, { username, role }),
  removeMember: (org: string, username: string) =>
    api.delete<void>(`/api/orgs/${encodeURIComponent(org)}/members/${encodeURIComponent(username)}`),
  mine: () => api.get<Org[]>('/api/my/orgs'),
}

export const RepoTransfer = {
  transfer: (o: string, n: string, newOwner: string) =>
    api.post<Repo>(`${repoBase(o, n)}/transfer`, { new_owner: newOwner }),
}

export const SavedReplies = {
  list: () => api.get<SavedReply[]>('/api/account/saved-replies'),
  create: (title: string, body: string) =>
    api.post<{ id: number }>('/api/account/saved-replies', { title, body }),
  remove: (id: number) => api.delete<void>(`/api/account/saved-replies/${id}`),
}

export const BodyReactions = {
  pr: {
    list: (o: string, n: string, num: number) =>
      api.get<Reaction[]>(`${repoBase(o, n)}/prs/${num}/reactions`),
    add: (o: string, n: string, num: number, emoji: string) =>
      api.post<Reaction[]>(`${repoBase(o, n)}/prs/${num}/reactions`, { emoji }),
    remove: (o: string, n: string, num: number, emoji: string) =>
      (async () => {
        const r = await fetch(`${repoBase(o, n)}/prs/${num}/reactions?emoji=${encodeURIComponent(emoji)}`, {
          method: 'DELETE', credentials: 'include', headers: await csrfHeader(),
        })
        if (!r.ok) throw new ApiError(r.status, await r.text())
        return r.json() as Promise<Reaction[]>
      })(),
  },
  issue: {
    list: (o: string, n: string, num: number) =>
      api.get<Reaction[]>(`${repoBase(o, n)}/issues/${num}/reactions`),
    add: (o: string, n: string, num: number, emoji: string) =>
      api.post<Reaction[]>(`${repoBase(o, n)}/issues/${num}/reactions`, { emoji }),
    remove: (o: string, n: string, num: number, emoji: string) =>
      (async () => {
        const r = await fetch(`${repoBase(o, n)}/issues/${num}/reactions?emoji=${encodeURIComponent(emoji)}`, {
          method: 'DELETE', credentials: 'include', headers: await csrfHeader(),
        })
        if (!r.ok) throw new ApiError(r.status, await r.text())
        return r.json() as Promise<Reaction[]>
      })(),
  },
}

export const Forks = {
  fork: (o: string, n: string, name?: string) =>
    api.post<Repo>(`${repoBase(o, n)}/fork`, { name: name || '' }),
}

export const Wiki = {
  list: (o: string, n: string) => api.get<WikiPage[]>(`${repoBase(o, n)}/wiki/pages`),
  get: (o: string, n: string, page: string) =>
    api.get<{ name: string; content: string }>(`${repoBase(o, n)}/wiki/pages/${encodeURIComponent(page)}`),
  put: (o: string, n: string, page: string, body: { content: string; message: string }) =>
    api.put<{ sha: string }>(`${repoBase(o, n)}/wiki/pages/${encodeURIComponent(page)}`, body),
  remove: (o: string, n: string, page: string) =>
    api.delete<void>(`${repoBase(o, n)}/wiki/pages/${encodeURIComponent(page)}`),
}

export const Dispatch = {
  trigger: (o: string, n: string, branch: string) =>
    api.post<{ pipeline_id: number }>(`${repoBase(o, n)}/pipelines/dispatch`, { branch }),
}

export type Page<T> = { items: T[]; total: number; limit: number; offset: number }

export type AdminCreateUserResp = {
  id: number; username: string; email: string; is_admin: boolean
  generated_password?: string
}

export type SiteSettings = {
  site_name: string
  allow_registration: boolean
  default_repo_private?: boolean
  maintenance?: boolean
  maintenance_msg?: string
}

export type AdminUser = {
  id: number
  username: string
  email: string
  is_admin: boolean
  created_at: string
  last_login_at: string
}

export type AdminActivity = {
  id: number
  actor: string
  kind: string
  payload: ActivityPayload | null
  created_at: string
}

export const Admin = {
  users: (limit = 50, offset = 0) =>
    api.get<Page<AdminUser>>(`/api/admin/users?limit=${limit}&offset=${offset}`),
  createUser: (body: { username: string; email: string; password?: string; admin?: boolean }) =>
    api.post<AdminCreateUserResp>('/api/admin/users', body),
  repos: (limit = 50, offset = 0) =>
    api.get<Page<Repo>>(`/api/admin/repos?limit=${limit}&offset=${offset}`),
  activity: (limit = 100, offset = 0) =>
    api.get<Page<AdminActivity>>(`/api/admin/activity?limit=${limit}&offset=${offset}`),
  deleteUser: (username: string) => api.delete<void>(`/api/admin/users/${encodeURIComponent(username)}`),
  resetPassword: (username: string) =>
    api.post<{ username: string; generated_password: string }>(
      `/api/admin/users/${encodeURIComponent(username)}/reset-password`),
  toggleAdmin: (username: string, admin: boolean) =>
    api.post<{ username: string; is_admin: boolean }>(
      `/api/admin/users/${encodeURIComponent(username)}/admin`, { admin }),
  disableTOTP: (username: string) =>
    api.post<void>(`/api/admin/users/${encodeURIComponent(username)}/disable-totp`),
  revokePasskeys: (username: string) =>
    api.delete<void>(`/api/admin/users/${encodeURIComponent(username)}/passkeys`),
  siteSettings: () => api.get<SiteSettings>('/api/admin/site-settings'),
  updateSiteSettings: (body: Partial<SiteSettings>) =>
    api.patch<SiteSettings>('/api/admin/site-settings', body),
}

// User autocomplete (signed-in users only).
export const UserSearch = {
  query: (q: string) => api.get<{ username: string; email: string; is_admin: boolean }[]>(
    `/api/users/search?q=${encodeURIComponent(q)}`),
}

// Repo-scoped AI Q&A (RAG-grounded).
export type AskAnswer = {
  answer: string
  sources: { path: string; snippet: string }[]
  model: string
}
export const RepoAsk = {
  ask: (o: string, n: string, question: string, ref?: string) =>
    api.post<AskAnswer>(`${repoBase(o, n)}/ai/ask`, { question, ref: ref || '' }),

  // streamAsk uses fetch + ReadableStream so we can render the answer as it
  // arrives. onChunk is called for each text delta; onDone is called once with
  // the final source list. Throws on non-2xx.
  streamAsk: async (
    o: string, n: string, question: string,
    onChunk: (text: string) => void,
    onDone: (sources: { path: string; snippet: string }[], model: string, error?: string) => void,
    ref?: string,
  ) => {
    const tok = await csrfHeader()
    const r = await fetch(`${repoBase(o, n)}/ai/ask/stream`, {
      method: 'POST',
      credentials: 'include',
      headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream', ...tok },
      body: JSON.stringify({ question, ref: ref || '' }),
    })
    if (!r.ok) {
      const text = await r.text()
      throw new ApiError(r.status, text)
    }
    if (!r.body) throw new ApiError(0, 'no body')
    const reader = r.body.getReader()
    const dec = new TextDecoder()
    let buf = ''
    while (true) {
      const { done, value } = await reader.read()
      if (done) break
      buf += dec.decode(value, { stream: true })
      // SSE frames are separated by \n\n.
      let idx
      while ((idx = buf.indexOf('\n\n')) >= 0) {
        const frame = buf.slice(0, idx)
        buf = buf.slice(idx + 2)
        for (const line of frame.split('\n')) {
          if (!line.startsWith('data:')) continue
          const payload = line.slice(5).trim()
          if (!payload) continue
          try {
            const obj = JSON.parse(payload)
            if (obj.chunk) onChunk(obj.chunk)
            if (obj.done) onDone(obj.sources || [], obj.model || '', obj.error)
          } catch {
            // ignore malformed frames
          }
        }
      }
    }
  },
}

// Workflow scaffold (commits .forge/workflow.yaml on the default branch).
export const RepoCI = {
  scaffold: (o: string, n: string) =>
    api.post<{ sha: string; branch: string; file: string }>(`${repoBase(o, n)}/init-workflow`),
}

// Generic SSE streamer used by AI commit-msg / explain / diagnose. Calls
// onChunk for each text delta and onDone once with the model name + error.
async function streamSSE(
  url: string,
  body: unknown,
  onChunk: (s: string) => void,
  onDone: (model: string, err?: string) => void,
): Promise<void> {
  const tok = await csrfHeader()
  const r = await fetch(url, {
    method: 'POST',
    credentials: 'include',
    headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream', ...tok },
    body: JSON.stringify(body),
  })
  if (!r.ok) {
    const text = await r.text()
    throw new ApiError(r.status, text)
  }
  if (!r.body) throw new ApiError(0, 'no body')
  const reader = r.body.getReader()
  const dec = new TextDecoder()
  let buf = ''
  while (true) {
    const { done, value } = await reader.read()
    if (done) break
    buf += dec.decode(value, { stream: true })
    let idx
    while ((idx = buf.indexOf('\n\n')) >= 0) {
      const frame = buf.slice(0, idx)
      buf = buf.slice(idx + 2)
      for (const line of frame.split('\n')) {
        if (!line.startsWith('data:')) continue
        try {
          const obj = JSON.parse(line.slice(5).trim())
          if (obj.chunk) onChunk(obj.chunk)
          if (obj.done) onDone(obj.model || '', obj.error)
        } catch {}
      }
    }
  }
}

// AI streaming endpoints (all share the same SSE protocol).
export const AIStream = {
  commitMsg: (diff: string, onChunk: (s: string) => void, onDone: (model: string, err?: string) => void) =>
    streamSSE('/api/ai/commit-msg/stream', { diff }, onChunk, onDone),

  explain: (language: string, code: string, onChunk: (s: string) => void, onDone: (model: string, err?: string) => void) =>
    streamSSE('/api/ai/explain/stream', { language, code }, onChunk, onDone),

  diagnosePipeline: (o: string, n: string, id: number, onChunk: (s: string) => void, onDone: (model: string, err?: string) => void) =>
    streamSSE(`${repoBase(o, n)}/pipelines/${id}/ai-diagnose/stream`, {}, onChunk, onDone),
}

// Public site settings (login + register pages call this without auth).
export const SiteInfo = {
  get: () => api.get<{ site_name: string; allow_registration: boolean }>('/api/site-settings'),
}

// OIDC SSO providers.
export type OIDCProvider = { name: string; display_name: string }
export const OIDC = {
  list: () => api.get<OIDCProvider[]>('/api/auth/oidc/providers'),
  startURL: (name: string, returnTo?: string) =>
    `/api/auth/oidc/${encodeURIComponent(name)}/start${returnTo ? '?return=' + encodeURIComponent(returnTo) : ''}`,
}

export const Setup = {
  status: () => api.get<{ needs_setup: boolean }>('/api/setup/status'),
  init: (body: { username: string; email: string; password: string }) =>
    api.post<User>('/api/setup/init', body),
  sshFingerprint: () =>
    api.get<{ fingerprint: string; public_key: string; host: string }>('/api/setup/ssh-fingerprint'),
}

export type EmptyRepoState = {
  empty: boolean
  owner: string
  name: string
  http_url: string
  ssh_url: string
  default_branch: string
}

export const RepoOnboard = {
  emptyState: (o: string, n: string) =>
    api.get<EmptyRepoState>(`${repoBase(o, n)}/empty-state`),
  initREADME: (o: string, n: string, body?: { content?: string; message?: string; branch?: string }) =>
    api.post<{ sha: string; branch: string; file: string }>(`${repoBase(o, n)}/init`, body || {}),
}

export type CloneURLs = {
  http_url: string
  http_url_authed: string
  ssh_url: string
  ssh_host: string
}

export const RepoClone = {
  urls: (o: string, n: string) =>
    api.get<CloneURLs>(`${repoBase(o, n)}/clone-urls`),
}

export const AdminTest = {
  smtp: (to?: string) => api.post<{ sent: boolean; to: string }>('/api/admin/test-smtp', { to: to || '' }),
  ai: () => api.post<{ ok: boolean; model: string; reply: string }>('/api/admin/test-ai'),
}

export const Register = {
  signup: (body: { username: string; email: string; password: string }) =>
    api.post<User>('/api/auth/register', body),
}

export const Account = {
  updateEmail: (email: string) => api.patch<User>('/api/account', { email }),
  changePassword: (current: string, next: string) =>
    api.post<void>('/api/account/password', { current, new: next }),
  deleteAccount: (current: string) =>
    api.post<void>('/api/account/delete', { current }),
}

// --- Round 11: account recovery ---

export type ActiveSession = {
  id: string
  current: boolean
  ip: string
  user_agent: string
  created_at: string
  last_seen_at: string
  expires_at: string
}

export const Recovery = {
  forgot: (body: { username?: string; email?: string }) =>
    api.post<{ sent: boolean }>('/api/auth/forgot-password', body),
  reset: (token: string, new_password: string) =>
    api.post<void>('/api/auth/reset-password', { token, new_password }),
  verifyEmail: (token: string) =>
    api.post<void>('/api/auth/verify-email', { token }),
}

export const EmailVerify = {
  send: () => api.post<{ sent: boolean; link?: string }>('/api/account/email/send-verification'),
}

export const RecoveryCodes = {
  status: () => api.get<{ unused: number; total: number }>('/api/account/totp/recovery-codes'),
  generate: () => api.post<{ codes: string[] }>('/api/account/totp/recovery-codes'),
}

export const Sessions = {
  list: () => api.get<ActiveSession[]>('/api/account/sessions'),
  revoke: (prefix: string) => api.delete<void>(`/api/account/sessions/${prefix}`),
  revokeOthers: () => api.post<{ revoked: number }>('/api/account/sessions/revoke-others'),
}

export type Delivery = {
  id: number
  event: string
  status: 'pending' | 'success' | 'failed'
  attempts: number
  attempt_max: number
  last_status: number
  last_error: string
  next_run_at: string
  created_at: string
  finished_at?: string
}

export const Deliveries = {
  list: (o: string, n: string, hookID: number, limit = 30) =>
    api.get<Delivery[]>(`${repoBase(o, n)}/webhooks/${hookID}/deliveries?limit=${limit}`),
}

// --- Round 9: system console ---

export type SystemStats = {
  runtime?: 'go'
  hostname: string
  go_version: string
  num_cpu: number
  goroutines: number
  uptime_sec: number
  heap_alloc_bytes: number
  heap_sys_bytes: number
  heap_inuse_bytes: number
  stack_inuse_bytes: number
  num_gc: number
  gc_pause_ms_recent: number
  load_avg_1: number
  load_avg_5: number
  load_avg_15: number
  disk_total_bytes: number
  disk_free_bytes: number
  disk_used_bytes: number
  disk_used_pct: number
  db_size_bytes: number
  repos_bytes: number
  assets_bytes: number
  artifacts_bytes: number
  started_at: string
} | {
  runtime: 'rust'
  version: string
  hostname: string | null
  num_cpu: number
  uptime_sec: number
  threads: number | null
  resident_bytes: number | null
  peak_resident_bytes: number | null
  load_avg: [number, number, number] | null
  disk: { total_bytes: number; available_bytes: number; used_bytes: number } | null
  db_size_bytes: number | null
  repos_bytes: number
  assets_bytes: number
  artifacts_bytes: number
  started_at: string
}

export type RepoSize = { owner: string; name: string; bytes: number }
export type SystemLog = { seq: number; time: string; level: string; msg: string; attrs: string }
export type BackupFile = { name: string; bytes: number; entries?: number; created_at: string; healthy?: boolean; error?: string }

export type SystemQueues = {
  ci?: {
    runtime?: 'go'
    workers: number
    queue_depth: number
    queue_cap: number
    use_docker: boolean
    active_cancels: number
    issued_tokens: number
  } | {
    runtime: 'rust'
    queue_depth: number
    running_jobs: number
    online_runners: number
  }
  webhooks?: { pending: number; recent_failed: number }
  imports?: { active: number }
}

export type SystemServices = {
  http_addr: string
  ssh_addr: string
  git: boolean
  docker: boolean
  ai_enabled: boolean
  ai_model: string
  db_open: boolean
  smtp_enabled: boolean
}

// Redacted effective configuration; values are strings, numbers or booleans.
export type SystemConfig = Record<string, string | number | boolean>

export const SystemAPI = {
  stats: () => api.get<SystemStats>('/api/admin/system/stats'),
  storage: () => api.get<{ top_repos: RepoSize[]; refreshed_at: string; cache_ttl_secs: number }>('/api/admin/system/storage'),
  queues: () => api.get<SystemQueues>('/api/admin/system/queues'),
  services: () => api.get<SystemServices>('/api/admin/system/services'),
  logs: (limit = 200) => api.get<SystemLog[]>(`/api/admin/system/logs?limit=${limit}`),
  logsSince: (seq: number) => api.get<SystemLog[]>(`/api/admin/system/logs?since=${seq}`),
  config: () => api.get<SystemConfig>('/api/admin/system/config'),
  backupList: (verify = false) => api.get<BackupFile[]>(`/api/admin/system/backups${verify ? '?verify=1' : ''}`),
  backupCreate: () => api.post<BackupFile>('/api/admin/system/backups'),
  backupDelete: (name: string) => api.delete<void>(`/api/admin/system/backups/${encodeURIComponent(name)}`),
  backupDownloadURL: (name: string) => `/api/admin/system/backups/${encodeURIComponent(name)}/download`,
  backupPrune: (keep: number) => api.post<{ removed: string[]; kept: number }>(`/api/admin/system/backups/prune?keep=${keep}`),
}

// =============================================================================
// Round 23: OSS-collab + packages + audit + Actions compat APIs
// =============================================================================

export const RepoTopics = {
  list: (o: string, n: string) =>
    api.get<{ topics: string[] }>(`${repoBase(o, n)}/topics`),
  set: (o: string, n: string, topics: string[]) =>
    api.put<{ topics: string[] }>(`${repoBase(o, n)}/topics`, { topics }),
}

export const Topics = {
  popular: (limit = 30) =>
    api.get<{ topic: string; count: number }[]>(`/api/topics/popular?limit=${limit}`),
  reposByTopic: (topic: string, limit = 50) =>
    api.get<{ id: number; owner: string; name: string; description: string; updated_at: string }[]>(
      `/api/topics/${encodeURIComponent(topic)}?limit=${limit}`),
}

export type RepoLicense = { spdx: string; path: string }
export const RepoLicenseAPI = {
  get: (o: string, n: string) => api.get<RepoLicense>(`${repoBase(o, n)}/license`),
  refresh: (o: string, n: string) => api.post<RepoLicense>(`${repoBase(o, n)}/license/refresh`),
}

export type Contributor = {
  email: string
  name: string
  user_id?: number
  login?: string
  commits: number
  last_seen: string
}
export const RepoContributors = {
  list: (o: string, n: string, limit = 100) =>
    api.get<Contributor[]>(`${repoBase(o, n)}/contributors?limit=${limit}`),
  refresh: (o: string, n: string) =>
    api.post<Contributor[]>(`${repoBase(o, n)}/contributors/refresh`),
}

export type GlobalActivity = {
  id: number; repo_id: number; repo_owner: string; repo_name: string
  actor_id: number; actor_login: string; action: string; detail: string
  created_at: string
}
export const GlobalActivityAPI = {
  list: (limit = 50) => api.get<GlobalActivity[]>(`/api/activity/global?limit=${limit}`),
}

export type IssueTemplate = { name: string; title?: string; body: string; filename: string }
export const RepoTemplates = {
  issue: (o: string, n: string) => api.get<IssueTemplate[]>(`${repoBase(o, n)}/templates/issue`),
  pr: (o: string, n: string) => api.get<IssueTemplate | null>(`${repoBase(o, n)}/templates/pr`),
}

export type ServiceComponent = {
  name: string
  title?: string
  description?: string
  type: string
  lifecycle: string
  owner: string
  system?: string
}

export type ServiceCatalogEntry = {
  repository: Repo
  component?: ServiceComponent
  revision?: string
  issue?: 'missing' | 'invalid' | 'unavailable'
}

export type RepoCatalogEntry = ServiceCatalogEntry & {
  registered: boolean
  can_manage: boolean
  can_bootstrap: boolean
  latest_pipeline?: { id: number; ref: string; commit_sha: string; status: string }
  latest_deployment?: {
    environment: string
    commit_sha: string
    state: string
    observation?: { observed_at: string; sync_status?: string; health_status?: string }
  }
}

export const ServiceCatalog = {
  list: (query: URLSearchParams) => api.get<{ items: ServiceCatalogEntry[]; next?: number }>(`/api/catalog?${query}`),
  get: (owner: string, repo: string) => api.get<RepoCatalogEntry>(`${repoBase(owner, repo)}/catalog`),
  register: (owner: string, repo: string) => api.put<RepoCatalogEntry>(`${repoBase(owner, repo)}/catalog`),
  unregister: (owner: string, repo: string) => api.delete<void>(`${repoBase(owner, repo)}/catalog`),
  bootstrap: (owner: string, repo: string, serviceOwner: string) =>
    api.post<{ revision: string }>(`${repoBase(owner, repo)}/catalog/bootstrap`, { owner: serviceOwner }),
}

export type ForkSource = { id: number; owner: string; name: string; is_root: boolean }
export const CrossForkPR = {
  sources: (o: string, n: string) => api.get<ForkSource[]>(`${repoBase(o, n)}/fork-sources`),
  create: (
    o: string, n: string,
    body: { title: string; description: string; source_owner: string; source_name: string; source_branch: string; target_branch: string },
  ) => api.post<{ id: number; number: number; head_ref: string; source_repo: { id: number; owner: string; name: string } }>(
    `${repoBase(o, n)}/cross-fork-prs`, body),
  refresh: (o: string, n: string, num: number) =>
    api.post<{ head_sha: string }>(`${repoBase(o, n)}/pulls/${num}/refresh-fork`),
}

export type AuditEvent = {
  id: number; ts: string; actor_id: number; actor_name: string
  action: string; target_type: string; target_id: number; target_name: string
  ip: string; user_agent: string; detail: string
}
type AuditFilters = { action?: string; actor_id?: number; target_type?: string; target_id?: number; limit?: number; cursor?: number; since?: string; until?: string }

function auditEventsURL(params: AuditFilters & { format?: 'csv' }) {
  const query = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== '' && value !== 0) query.set(key, String(value))
  }
  return query.size ? `/api/admin/audit?${query}` : '/api/admin/audit'
}

export const Audit = {
  list: (params: AuditFilters = {}) => api.get<AuditEvent[]>(auditEventsURL(params)),
  exportCSV: (params: AuditFilters = {}) => auditEventsURL({ ...params, format: 'csv' }),
}

// ----- Packages + registry tokens -----

export type RegistryToken = {
  id: number; name: string; scope: string; created_at: string; last_used_at: string
}
export const RegistryTokens = {
  list: () => api.get<RegistryToken[]>('/api/registry/tokens'),
  create: (name: string, scope?: string) =>
    api.post<{ id: number; name: string; scope: string; token: string; hint: string }>(
      '/api/registry/tokens', { name, scope: scope || '' }),
  delete: (id: number) => api.delete<void>(`/api/registry/tokens/${id}`),
}

export type Package = {
  id: number; registry: string; scope: string; name: string; owner: string
  visibility: string; description: string; updated_at: string; version_count: number
}
export type PackageVersion = {
  id: number; package_id: number; version: string; digest: string; size: number
  metadata: string; uploaded_by: number; uploaded_at: string
}
export const Packages = {
  listMine: () => api.get<Package[]>('/api/packages'),
  listOwner: (owner: string) => api.get<Package[]>(`/api/packages/${encodeURIComponent(owner)}`),
  get: (owner: string, registry: string, name: string, scope?: string) => {
    const q = scope ? `?scope=${encodeURIComponent(scope)}` : ''
    return api.get<{ package: Package; versions: PackageVersion[] }>(
      `/api/packages/${owner}/${registry}/${name}${q}`)
  },
}

// =============================================================================
// Round 24: storage durability — trash, scrubber status, quotas
// =============================================================================

export type TrashItem = {
  kind: 'repo' | 'user' | 'package'
  id: number
  owner: string
  name: string
  deleted_at: string
  purge_at: string
  size_bytes: number
}
export type StorageJob = {
  id: number; kind: string; started_at: string; finished_at?: string
  status: 'running' | 'ok' | 'failed'
  items_seen: number; items_acted: number; notes: string
}
export type UnhealthyRepo = {
  repo_id: number; owner: string; name: string
  last_fsck_at: string; last_fsck_msg: string
}
export type BackupMirrorRun = {
  id: number
  target: string
  backup_file: string
  started_at: string
  finished_at: string
  status: string
  bytes_sent: number
  notes: string
}
export type StorageOverview = {
  recent_jobs: StorageJob[]
  backup_mirrors: BackupMirrorRun[]
  unhealthy_repos: UnhealthyRepo[]
  last_run: Record<string, StorageJob | null>
}

export const Storage = {
  overview: () => api.get<StorageOverview>('/api/admin/storage'),
  trash: () => api.get<TrashItem[]>('/api/admin/trash'),
  restore: (kind: string, id: number) =>
    api.post<void>(`/api/admin/trash/${kind}/${id}/restore`),
  setUserQuota: (userId: number, bytes: number) =>
    api.put<void>(`/api/admin/users/${userId}/quota`, { quota_bytes: bytes }),
  myQuota: () => api.get<{ used_bytes: number; limit_bytes: number; unlimited: boolean }>(
    '/api/account/quota'),
  clearHealth: (repoId: number) =>
    api.post<void>(`/api/admin/repos/${repoId}/health/clear`),
}

// =============================================================================
// Round 25: enterprise hardening — org policies, sessions, login history,
// audit sinks, 2FA enforcement.
// =============================================================================

export type OrgPolicy = {
  org_id: number
  require_2fa: boolean
  require_sso: boolean
  allow_public_repos: boolean
  allow_repo_creation: boolean
  default_repo_visibility: 'public' | 'private'
  allow_outside_collabs: boolean
}
export const OrgPolicies = {
  get: (name: string) => api.get<OrgPolicy>(`/api/orgs/${encodeURIComponent(name)}/policy`),
  update: (name: string, p: OrgPolicy) =>
    api.put<void>(`/api/orgs/${encodeURIComponent(name)}/policy`, p),
}

export type LoginRecord = {
  id: number; user_id: number; ts: string; ip: string; user_agent: string
  method: 'password' | 'oidc' | 'ldap' | 'totp' | 'recovery_code'
  success: boolean; fail_reason?: string
}
export const LoginHistory = {
  list: (limit = 50) => api.get<LoginRecord[]>(`/api/account/login-history?limit=${limit}`),
}

export type AuditSink = {
  id: number; kind: 'file' | 'syslog' | 'webhook'; target: string
  enabled: boolean; filter: string
  created_at: string; last_ok_at?: string; last_err_at?: string; last_err_msg?: string
}
export const AuditSinks = {
  list: () => api.get<AuditSink[]>('/api/admin/audit-sinks'),
  create: (kind: string, target: string, opts: { enabled?: boolean; secret?: string; filter?: string } = {}) =>
    api.post<{ id: number }>('/api/admin/audit-sinks', {
      kind, target,
      enabled: opts.enabled ?? true,
      secret: opts.secret ?? '',
      filter: opts.filter ?? '',
    }),
  update: (id: number, body: Partial<AuditSink> & { secret?: string }) =>
    api.put<void>(`/api/admin/audit-sinks/${id}`, body),
  delete: (id: number) => api.delete<void>(`/api/admin/audit-sinks/${id}`),
}

export const SiteSecurity = {
  setRequire2FA: (require_2fa: boolean) =>
    api.put<void>('/api/admin/site/require-2fa', { require_2fa }),
}

// =============================================================================
// Round 26: insights, notification preferences
// =============================================================================

export type RepoInsights = {
  commits_per_week: { week_start: string; count: number }[]
  top_contributors: Contributor[]
  languages: { lang: string; bytes: number; pct: number }[]
  total_commits: number
  total_contributors: number
  default_branch: string
  license?: { spdx: string; path: string }
}
export const RepoInsightsAPI = {
  get: (o: string, n: string) => api.get<RepoInsights>(`${repoBase(o, n)}/insights`),
}

export type NotifPrefs = {
  user_id: number
  pr_assigned: boolean; pr_review_request: boolean; pr_comment: boolean; pr_merged: boolean
  issue_assigned: boolean; issue_comment: boolean; issue_closed: boolean
  push: boolean; ci_failed: boolean; ci_succeeded: boolean
  digest_cadence: 'off' | 'daily' | 'weekly'
}
export const NotifPrefsAPI = {
  get: () => api.get<NotifPrefs>('/api/account/notif-prefs'),
  set: (p: NotifPrefs) => api.put<void>('/api/account/notif-prefs', p),
}

// =============================================================================
// Round 29: Environments + Deployments + SAML
// =============================================================================

export type Environment = {
  id: number
  repo_id: number
  name: string
  url?: string
  description?: string
  require_approval: boolean
  branch_pattern?: string
  created_at: string
  updated_at: string
}

export type Deployment = {
  id: number
  repo_id: number
  environment_id: number
  environment_name: string
  commit_sha: string
  gitops_revision?: string
  branch?: string
  state: 'pending' | 'in_progress' | 'success' | 'failed' | 'rejected'
  pipeline_id?: number
  triggered_by?: number
  triggered_by_name?: string
  approved_by?: number
  approved_by_name?: string
  log_url?: string
  description?: string
  created_at: string
  updated_at: string
  finished_at?: string
}

export type EnvironmentRow = { environment: Environment; latest?: Deployment; delivery_provider?: 'argocd' }

export type DeploymentDelivery = {
  provider: 'argocd'
  application: string
  desired_revision?: string
  observed_revision?: string
  sync_status?: string
  health_status?: string
  operation_phase?: string
  sync_request?: 'dispatching' | 'submitted' | 'unknown'
  observed_at?: string
  ready: boolean
  can_sync: boolean
}

export const Environments = {
  list: (o: string, n: string) =>
    api.get<EnvironmentRow[]>(`${repoBase(o, n)}/environments`),
  upsert: (o: string, n: string, env: Partial<Environment> & { name: string }) =>
    api.post<Environment>(`${repoBase(o, n)}/environments`, env),
  remove: (o: string, n: string, name: string) =>
    api.delete<void>(`${repoBase(o, n)}/environments/${encodeURIComponent(name)}`),
}

export const Deployments = {
  list: (o: string, n: string, env?: string) => {
    const q = env ? `?env=${encodeURIComponent(env)}` : ''
    return api.get<Deployment[]>(`${repoBase(o, n)}/deployments${q}`)
  },
  create: (o: string, n: string, env: string, body: { commit_sha: string; gitops_revision?: string; branch?: string; description?: string; log_url?: string }) =>
    api.post<Deployment>(`${repoBase(o, n)}/environments/${encodeURIComponent(env)}/deployments`, body),
  update: (o: string, n: string, id: number, body: { state: string; log_url?: string }) =>
    api.patch<Deployment>(`${repoBase(o, n)}/deployments/${id}`, body),
  approve: (o: string, n: string, id: number) =>
    api.post<Deployment>(`${repoBase(o, n)}/deployments/${id}/approve`),
  reject: (o: string, n: string, id: number) =>
    api.post<Deployment>(`${repoBase(o, n)}/deployments/${id}/reject`),
  delivery: (o: string, n: string, id: number) =>
    api.get<DeploymentDelivery>(`${repoBase(o, n)}/deployments/${id}/delivery`),
  sync: (o: string, n: string, id: number) =>
    api.post<DeploymentDelivery>(`${repoBase(o, n)}/deployments/${id}/sync`),
}

export type SAMLProvider = { name: string; display_name: string }
export const SAML = {
  list: () => api.get<SAMLProvider[]>('/api/auth/saml/providers'),
  startURL: (name: string) => `/api/auth/saml/${name}/start`,
}

// Admin SSO providers — runtime CRUD without restart.
export type SSOProviderRow = {
  kind: 'oidc' | 'saml'
  name: string
  display_name: string
  source: 'env' | 'db'
}
export type SSOProviderConfig = Record<string, unknown>
export const SSOAdmin = {
  list: () => api.get<SSOProviderRow[]>('/api/admin/sso/providers'),
  upsert: (body: { kind: 'oidc' | 'saml'; name: string; display_name: string; config: SSOProviderConfig }) =>
    api.post<{ id: number }>('/api/admin/sso/providers', body),
  remove: (kind: string, name: string) =>
    api.delete<void>(`/api/admin/sso/providers/${kind}/${encodeURIComponent(name)}`),
}

// Admin alerts — threshold rules + webhook delivery.
export type Alert = {
  id: number
  name: string
  metric: string
  op: '>' | '<'
  threshold: number
  webhook_url: string
  transformer: 'raw' | 'slack'
  state: 'ok' | 'firing'
  last_value: number
  last_fired_at: string
  last_recovered_at: string
  enabled: boolean
}
export const Alerts = {
  list: () => api.get<Alert[]>('/api/admin/alerts'),
  upsert: (body: {
    name: string
    metric: string
    op: '>' | '<'
    threshold: number
    webhook_url: string
    transformer?: 'raw' | 'slack'
    enabled?: boolean
  }) => api.post<{ id: number }>('/api/admin/alerts', body),
  remove: (id: number) => api.delete<void>(`/api/admin/alerts/${id}`),
  test: (id: number) => api.post<{ status: string }>(`/api/admin/alerts/${id}/test`),
}
