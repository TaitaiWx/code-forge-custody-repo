import { FormEvent, useEffect, useState } from 'react'
import { Keys, Tokens, ApiError, type SSHKey, type Token } from '../api'
import { confirm } from '../components/Confirm'

import { Link } from 'react-router-dom'

export default function Settings() {
  return (
    <div className="space-y-10">
      <nav className="text-sm text-fg-muted flex gap-3">
        <span className="text-fg">Authentication</span>
        <span>·</span>
        <Link to="/account" className="hover:text-fg">Account</Link>
      </nav>
      <KeysSection />
      <TokensSection />
    </div>
  )
}

function KeysSection() {
  const [keys, setKeys] = useState<SSHKey[] | null>(null)
  const [title, setTitle] = useState('')
  const [publicKey, setPublicKey] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  async function refresh() {
    try {
      const list = await Keys.list()
      setKeys(list ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed to load keys')
    }
  }
  useEffect(() => {
    refresh()
  }, [])

  async function handleAdd(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      await Keys.add(title.trim(), publicKey.trim())
      setTitle('')
      setPublicKey('')
      await refresh()
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'Add failed')
    } finally {
      setSubmitting(false)
    }
  }

  async function handleDelete(id: number) {
    if (!(await confirm('Delete this key?'))) return
    try {
      await Keys.remove(id)
      refresh()
    } catch {}
  }

  return (
    <section className="space-y-4">
      <header>
        <h2 className="text-lg font-semibold">SSH keys</h2>
        <p className="text-sm text-fg-muted mt-1">
          Add a public key to push and pull over SSH.
        </p>
      </header>

      <form onSubmit={handleAdd} className="panel p-5 space-y-4">
        <div>
          <label className="label">Title</label>
          <input value={title} onChange={(e) => setTitle(e.target.value)} className="input" placeholder="my laptop" required />
        </div>
        <div>
          <label className="label">Public key</label>
          <textarea
            value={publicKey}
            onChange={(e) => setPublicKey(e.target.value)}
            className="input font-mono text-xs h-24"
            placeholder="ssh-ed25519 AAAA..."
            required
          />
        </div>
        {error && (
          <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">
            {error}
          </div>
        )}
        <div className="flex justify-end">
          <button type="submit" className="btn-primary" disabled={submitting || !title.trim() || !publicKey.trim()}>
            {submitting ? 'Adding…' : 'Add SSH key'}
          </button>
        </div>
      </form>

      <div className="panel rows">
        {keys === null ? (
          <div className="p-4 text-sm text-fg-subtle">Loading…</div>
        ) : keys.length === 0 ? (
          <div className="p-6 text-center text-sm text-fg-muted">No keys yet.</div>
        ) : (
          keys.map((k) => (
            <div key={k.id} className="p-4 flex items-start gap-4">
              <div className="flex-1 min-w-0">
                <div className="text-sm text-fg font-medium">{k.title}</div>
                <div className="text-xs text-fg-subtle mt-1 font-mono truncate">{k.fingerprint}</div>
                <div className="text-[11px] text-fg-subtle mt-1">
                  Added {new Date(k.created_at).toLocaleString()}
                  {k.last_used_at && <> · Last used {new Date(k.last_used_at).toLocaleString()}</>}
                </div>
              </div>
              <button onClick={() => handleDelete(k.id)} className="btn-ghost text-red-400">
                Delete
              </button>
            </div>
          ))
        )}
      </div>
    </section>
  )
}

function TokensSection() {
  const [tokens, setTokens] = useState<Token[] | null>(null)
  const [name, setName] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [revealed, setRevealed] = useState<{ name: string; plain: string } | null>(null)

  async function refresh() {
    try {
      const list = await Tokens.list()
      setTokens(list ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed to load tokens')
    }
  }
  useEffect(() => {
    refresh()
  }, [])

  async function handleAdd(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const r = await Tokens.create(name.trim(), 'repo')
      setRevealed({ name: r.token.name, plain: r.plain })
      setName('')
      await refresh()
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'Create failed')
    } finally {
      setSubmitting(false)
    }
  }

  async function handleDelete(id: number) {
    if (!(await confirm('Revoke this token? Existing git operations using it will break.'))) return
    try {
      await Tokens.remove(id)
      refresh()
    } catch {}
  }

  return (
    <section className="space-y-4">
      <header>
        <h2 className="text-lg font-semibold">Personal access tokens</h2>
        <p className="text-sm text-fg-muted mt-1">
          Use a token in place of your password for HTTPS git or API requests.
          The plaintext value is shown <strong>once</strong> at creation time.
        </p>
      </header>

      {revealed && (
        <div className="panel p-5 border-emerald-900/50 bg-emerald-950/20">
          <div className="text-sm font-medium">New token "{revealed.name}" — copy now:</div>
          <code className="block mt-2 p-3 bg-bg-subtle border border-line rounded font-mono text-xs break-all">
            {revealed.plain}
          </code>
          <button
            onClick={() => setRevealed(null)}
            className="btn-ghost text-xs mt-3"
          >
            I've saved it
          </button>
        </div>
      )}

      <form onSubmit={handleAdd} className="panel p-5 space-y-4">
        <div>
          <label className="label">Token name</label>
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            className="input"
            placeholder="ci-pipeline"
            required
          />
        </div>
        {error && (
          <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">
            {error}
          </div>
        )}
        <div className="flex justify-end">
          <button type="submit" className="btn-primary" disabled={submitting || !name.trim()}>
            {submitting ? 'Creating…' : 'Create token'}
          </button>
        </div>
      </form>

      <div className="panel rows">
        {tokens === null ? (
          <div className="p-4 text-sm text-fg-subtle">Loading…</div>
        ) : tokens.length === 0 ? (
          <div className="p-6 text-center text-sm text-fg-muted">No tokens yet.</div>
        ) : (
          tokens.map((t) => (
            <div key={t.id} className="p-4 flex items-start gap-4">
              <div className="flex-1 min-w-0">
                <div className="text-sm text-fg font-medium">{t.name}</div>
                <div className="text-[11px] text-fg-subtle mt-1">
                  Created {new Date(t.created_at).toLocaleString()}
                  {t.last_used_at && <> · Last used {new Date(t.last_used_at).toLocaleString()}</>} ·
                  scope: {t.scopes}
                </div>
              </div>
              <button onClick={() => handleDelete(t.id)} className="btn-ghost text-red-400">
                Revoke
              </button>
            </div>
          ))
        )}
      </div>
    </section>
  )
}
