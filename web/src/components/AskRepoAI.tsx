import { Button, Input } from 'minerva-design'
import { FormEvent, useEffect, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { AI, ApiError, RepoAsk, type AskAnswer } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'
import Markdown from './Markdown'
import viewStyles from './AskRepoAI.module.css'
import { repositoryFilePage } from '../repoPaths'

export default function AskRepoAI({ owner, name, branch }: { owner: string; name: string; branch: string }) {
  const t = useT()
  const toast = useToast()
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [question, setQuestion] = useState('')
  const request = useRef<AbortController | null>(null)
  const [busy, setBusy] = useState(false)
  const [resp, setResp] = useState<AskAnswer | null>(null)

  useEffect(() => {
    AI.status().then((s) => setEnabled(s.enabled)).catch(() => setEnabled(false))
    return () => request.current?.abort()
  }, [])

  useEffect(() => {
    request.current?.abort()
    request.current = null
    setBusy(false)
    setResp(null)
    setQuestion('')
  }, [owner, name, branch])

  if (enabled === null || enabled === false) return null

  async function ask(e: FormEvent) {
    e.preventDefault()
    if (!question.trim() || request.current) return
    const controller = new AbortController()
    request.current = controller
    setBusy(true)
    const initial = { answer: '', sources: [], model: '' }
    setResp(initial)
    let answer = ''
    let frame = 0
    try {
      await RepoAsk.streamAsk(owner, name, question.trim(), branch, controller.signal,
        chunk => {
          answer += chunk
          if (!frame) frame = requestAnimationFrame(() => {
            frame = 0
            if (!controller.signal.aborted) setResp({ ...initial, answer })
          })
        },
        (model, error, sources = []) => {
          if (controller.signal.aborted) return
          if (error) throw new Error(error)
          setResp({ answer, sources, model })
        },
      )
    } catch (error) {
      if (!controller.signal.aborted) {
        toast.error(error instanceof ApiError && error.status === 422 ? t('ai.ask.noSources') : t('common.failed'))
        setResp(null)
      }
    } finally {
      cancelAnimationFrame(frame)
      if (request.current === controller) {
        request.current = null
        setBusy(false)
      }
    }
  }

  return (
    <section className={`panel ${viewStyles.ask}`}>
      <h3 className={viewStyles.title}>
        <span>✦ {t('ai.ask.title')}</span>
        <span className={viewStyles['caption']}>{t('ai.ask.help')}</span>
      </h3>
      <form onSubmit={ask} className={viewStyles['form']}>
        <Input
          disabled={busy}
          value={question}
          onChange={(e) => setQuestion(e.target.value)}
          aria-label={t('ai.ask.title')}
          placeholder={t('ai.ask.placeholder')}
          maxLength={1000}
        />
        <div className={viewStyles['content']}>
          {busy && <Button type="button" size="small" variant="ghost" onClick={() => {
            request.current?.abort()
            setResp(null)
          }}>{t('common.cancel')}</Button>}
          <Button variant="solid" size="small" type="submit" disabled={busy || !question.trim()} className={viewStyles['action']}>
            {busy ? t('ai.ask.thinking') : t('ai.ask.submit')}
          </Button>
        </div>
      </form>
      {resp && (
        <div className={viewStyles['section']}>
          <div className={viewStyles['content-answer']}>
            {resp.answer ? (busy ? <span style={{ whiteSpace: 'pre-wrap' }}>{resp.answer}</span> : <Markdown>{resp.answer}</Markdown>) : (
              <span className={viewStyles['caption-muted']}>{t('ai.ask.streaming')}</span>
            )}
            {busy && resp.answer && (
              <span className={viewStyles['detail']} />
            )}
          </div>
          {resp.sources.length > 0 && (
            <div className={viewStyles['detail-compact']}>
              <div className={viewStyles['detail-muted']}>{t('ai.ask.sources')}</div>
              <ul className={viewStyles['list']}>
                {resp.sources.map((s, i) => (
                  <li key={i} className={viewStyles['item']}>
                    <Link to={repositoryFilePage(owner, name, 'blob', branch, s.path)} className="accent-link">{s.path}</Link>
                    <span className={viewStyles['caption-snippet']}>{s.snippet}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          {resp.model && <div className={viewStyles['detail-model']}>{resp.model}</div>}
        </div>
      )}
    </section>
  )
}
