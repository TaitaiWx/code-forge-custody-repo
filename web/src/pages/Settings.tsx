import { Button, Card, Input, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Keys, Tokens, ApiError, type SSHKey, type Token } from '../api'
import { confirm } from '../components/Confirm'

import { Link } from 'react-router-dom'
import viewStyles from './Settings.module.css'

export default function Settings() {
  return (
    <div className={viewStyles['section']}>
      <nav className={viewStyles['nav']}>
        <span className={viewStyles['detail']}>Authentication</span>
        <span>·</span>
        <Link to="/account" className={viewStyles['link']}>Account</Link>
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
    <section className={viewStyles['keys-section-section']}>
      <header>
        <h2 className={viewStyles['keys-section-subheading']}>SSH keys</h2>
        <p className={viewStyles['keys-section-description']}>
          Add a public key to push and pull over SSH.
        </p>
      </header>

      <form onSubmit={handleAdd} className={`panel ${viewStyles['keys-section-form']}`}>
        <div>
          <label className="label">Title</label>
          <Input value={title} onChange={(e) => setTitle(e.target.value)}  placeholder="my laptop" required />
        </div>
        <div>
          <label className="label">Public key</label>
          <Textarea
            value={publicKey}
            onChange={(e) => setPublicKey(e.target.value)}
            className={viewStyles['keys-section-editor']}
            placeholder="ssh-ed25519 AAAA..."
            required
          />
        </div>
        {error && (
          <div className={viewStyles['keys-section-status']}>
            {error}
          </div>
        )}
        <div className={viewStyles['keys-section-content']}>
          <Button variant="solid" size="small" type="submit"  disabled={submitting || !title.trim() || !publicKey.trim()}>
            {submitting ? 'Adding…' : 'Add SSH key'}
          </Button>
        </div>
      </form>

      <Card padding="none" className="rows">
        {keys === null ? (
          <div className={viewStyles['keys-section-detail']}>Loading…</div>
        ) : keys.length === 0 ? (
          <div className={viewStyles['keys-section-detail-centered']}>No keys yet.</div>
        ) : (
          keys.map((k) => (
            <div key={k.id} className={viewStyles['keys-section-row']}>
              <div className="flexible-content">
                <div className={viewStyles['keys-section-detail-small']}>{k.title}</div>
                <div className={viewStyles['keys-section-title']}>{k.fingerprint}</div>
                <div className={viewStyles['keys-section-detail-muted']}>
                  Added {new Date(k.created_at).toLocaleString()}
                  {k.last_used_at && <> · Last used {new Date(k.last_used_at).toLocaleString()}</>}
                </div>
              </div>
              <Button variant="ghost" color="neutral" size="small" onClick={() => handleDelete(k.id)} className={viewStyles['keys-section-action']}>
                Delete
              </Button>
            </div>
          ))
        )}
      </Card>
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
    <section className={viewStyles['keys-section-section']}>
      <header>
        <h2 className={viewStyles['keys-section-subheading']}>Personal access tokens</h2>
        <p className={viewStyles['keys-section-description']}>
          Use a token in place of your password for HTTPS git or API requests.
          The plaintext value is shown <strong>once</strong> at creation time.
        </p>
      </header>

      {revealed && (
        <Card padding="none" className={viewStyles['tokens-section-content']}>
          <div className={viewStyles['tokens-section-detail']}>New token "{revealed.name}" — copy now:</div>
          <code className={viewStyles['tokens-section-code']}>
            {revealed.plain}
          </code>
          <Button variant="ghost" color="neutral" size="small"
            onClick={() => setRevealed(null)}
            className={viewStyles['tokens-section-action']}
          >
            I've saved it
          </Button>
        </Card>
      )}

      <form onSubmit={handleAdd} className={`panel ${viewStyles['keys-section-form']}`}>
        <div>
          <label className="label">Token name</label>
          <Input
            value={name}
            onChange={(e) => setName(e.target.value)}

            placeholder="ci-pipeline"
            required
          />
        </div>
        {error && (
          <div className={viewStyles['keys-section-status']}>
            {error}
          </div>
        )}
        <div className={viewStyles['keys-section-content']}>
          <Button variant="solid" size="small" type="submit"  disabled={submitting || !name.trim()}>
            {submitting ? 'Creating…' : 'Create token'}
          </Button>
        </div>
      </form>

      <Card padding="none" className="rows">
        {tokens === null ? (
          <div className={viewStyles['keys-section-detail']}>Loading…</div>
        ) : tokens.length === 0 ? (
          <div className={viewStyles['keys-section-detail-centered']}>No tokens yet.</div>
        ) : (
          tokens.map((t) => (
            <div key={t.id} className={viewStyles['keys-section-row']}>
              <div className="flexible-content">
                <div className={viewStyles['keys-section-detail-small']}>{t.name}</div>
                <div className={viewStyles['keys-section-detail-muted']}>
                  Created {new Date(t.created_at).toLocaleString()}
                  {t.last_used_at && <> · Last used {new Date(t.last_used_at).toLocaleString()}</>} ·
                  scope: {t.scopes}
                </div>
              </div>
              <Button variant="ghost" color="neutral" size="small" onClick={() => handleDelete(t.id)} className={viewStyles['keys-section-action']}>
                Revoke
              </Button>
            </div>
          ))
        )}
      </Card>
    </section>
  )
}
