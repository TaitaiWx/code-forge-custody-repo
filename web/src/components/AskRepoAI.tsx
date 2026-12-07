import { Button, Input } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { AI, ApiError, RepoAsk } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'
import Markdown from './Markdown'
import viewStyles from './AskRepoAI.module.css'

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
    <details open={open} onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)} className={`panel ${viewStyles['details']}`}>
      <summary className={viewStyles['expander']}>
        <span>✦ {t('ai.ask.title')}</span>
        <span className={viewStyles['caption']}>{t('ai.ask.help')}</span>
      </summary>
      <form onSubmit={ask} className={viewStyles['form']}>
        <Input
          value={question}
          onChange={(e) => setQuestion(e.target.value)}
          placeholder={t('ai.ask.placeholder')}

          maxLength={1000}
          autoFocus
        />
        <div className={viewStyles['content']}>
          <Button variant="solid" size="small" type="submit" disabled={busy || !question.trim()} className={viewStyles['action']}>
            {busy ? t('ai.ask.thinking') : t('ai.ask.submit')}
          </Button>
        </div>
      </form>
      {resp && (
        <div className={viewStyles['section']}>
          <div className={viewStyles['content-2']}>
            {resp.answer ? <Markdown>{resp.answer}</Markdown> : (
              <span className={viewStyles['caption-muted']}>{t('ai.ask.streaming')}</span>
            )}
            {resp.streaming && resp.answer && (
              <span className={viewStyles['detail']} />
            )}
          </div>
          {resp.sources.length > 0 && (
            <div className={viewStyles['detail-compact']}>
              <div className={viewStyles['detail-muted']}>{t('ai.ask.sources')}</div>
              <ul className={viewStyles['list']}>
                {resp.sources.map((s, i) => (
                  <li key={i} className={viewStyles['item']}>
                    <Link to={`/${owner}/${name}/blob/HEAD/${s.path}`} className="accent-link">{s.path}</Link>
                    <span className={viewStyles['caption-2']}>{s.snippet}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          {resp.model && <div className={viewStyles['detail-2']}>model: {resp.model}</div>}
        </div>
      )}
    </details>
  )
}
