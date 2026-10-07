import { FormEvent, useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { AI, ApiError, RepoAsk } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'
import Markdown from './Markdown'

type AskAnswer = {
  answer: string
  sources: { path: string; snippet: string }[]
  model: string
  streaming?: boolean
}

// Collapsible "Ask AI about this repo" widget. Only enabled when the
// instance has an AI provider configured. Calls /repos/.../ai/ask which
// runs RAG over the FTS5 index and streams a grounded answer.
export default function AskRepoAI({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const toast = useToast()
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [open, setOpen] = useState(false)
  const [question, setQuestion] = useState('')
  const [busy, setBusy] = useState(false)
  const [resp, setResp] = useState<AskAnswer | null>(null)

  useEffect(() => {
    AI.status().then((s) => setEnabled(s.enabled)).catch(() => setEnabled(false))
  }, [])

  if (enabled === null || enabled === false) return null

  async function ask(e: FormEvent) {
    e.preventDefault()
    if (!question.trim()) return
    setBusy(true)
    // Seed an empty streaming response so the answer area renders immediately.
    setResp({ answer: '', sources: [], model: '', streaming: true })
    try {
      let buf = ''
      await RepoAsk.streamAsk(
        owner, name, question.trim(),
        (chunk) => {
          buf += chunk
          setResp((prev) => prev ? { ...prev, answer: buf } : prev)
        },
        (sources, model, err) => {
          setResp((prev) => prev ? { ...prev, sources, model, streaming: false, answer: prev.answer || '' } : prev)
          if (err) toast.error(err)
        },
      )
    } catch (e) {
      // Streaming failed (e.g. proxy stripped SSE) — fall back to non-streaming.
      try {
        const r = await RepoAsk.ask(owner, name, question.trim())
        setResp({ ...r, streaming: false })
      } catch (e2) {
        toast.error(e2 instanceof ApiError ? e2.message : 'Failed')
        setResp(null)
      }
    } finally { setBusy(false) }
  }

  return (
    <details open={open} onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)} className="panel p-4 border-accent/30 bg-accent/5">
      <summary className="cursor-pointer text-sm font-semibold flex items-center gap-2">
        <span>✦ {t('ai.ask.title')}</span>
        <span className="text-xs text-fg-subtle font-normal">{t('ai.ask.help')}</span>
      </summary>
      <form onSubmit={ask} className="mt-3 space-y-2">
        <input
          value={question}
          onChange={(e) => setQuestion(e.target.value)}
          placeholder={t('ai.ask.placeholder')}
          className="input"
          maxLength={1000}
          autoFocus
        />
        <div className="flex justify-end">
          <button type="submit" disabled={busy || !question.trim()} className="btn-primary text-sm">
            {busy ? t('ai.ask.thinking') : t('ai.ask.submit')}
          </button>
        </div>
      </form>
      {resp && (
        <div className="mt-3 space-y-3">
          <div className="bg-bg-subtle border border-line rounded-md p-3 min-h-[3rem]">
            {resp.answer ? <Markdown>{resp.answer}</Markdown> : (
              <span className="text-fg-subtle text-sm italic">{t('ai.ask.streaming')}</span>
            )}
            {resp.streaming && resp.answer && (
              <span className="inline-block w-1.5 h-4 bg-accent ml-0.5 animate-pulse align-middle" />
            )}
          </div>
          {resp.sources.length > 0 && (
            <div className="text-xs">
              <div className="text-fg-muted mb-1">{t('ai.ask.sources')}</div>
              <ul className="space-y-1">
                {resp.sources.map((s, i) => (
                  <li key={i} className="font-mono text-[11px]">
                    <Link to={`/${owner}/${name}/blob/HEAD/${s.path}`} className="text-accent hover:underline">{s.path}</Link>
                    <span className="text-fg-subtle ml-2 break-all">{s.snippet}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          {resp.model && <div className="text-[10px] text-fg-subtle">model: {resp.model}</div>}
        </div>
      )}
    </details>
  )
}
