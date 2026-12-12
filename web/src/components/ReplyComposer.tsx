import { Button, Textarea } from 'minerva-design'
import { useState, type FormEvent, type ReactNode } from 'react'
import { useLang } from '../i18n'
import Markdown from './Markdown'
import SavedReplyMenu from './SavedReplyMenu'
import styles from './ReplyComposer.module.css'

type Props = {
  id?: string
  value: string
  onChange: (value: string) => void
  onSubmit: (e: FormEvent) => void
  label: string
  placeholder: string
  submitLabel: string
  submitting?: boolean
  disabled?: boolean
  leadingActions?: ReactNode
}

export default function ReplyComposer({
  id,
  value,
  onChange,
  onSubmit,
  label,
  placeholder,
  submitLabel,
  submitting = false,
  disabled = false,
  leadingActions,
}: Props) {
  const [lang] = useLang()
  const [mode, setMode] = useState<'write' | 'preview'>('write')

  const writeLabel = lang === 'zh' ? '编辑' : 'Write'
  const previewLabel = lang === 'zh' ? '预览' : 'Preview'
  const emptyPreview = lang === 'zh' ? '暂无可预览内容' : 'Nothing to preview yet.'

  function handleFormSubmit(e: FormEvent) {
    onSubmit(e)
    setMode('write')
  }

  return (
    <form onSubmit={handleFormSubmit} className={styles.composer}>
      <div className={styles.tabBar}>
        <div className={styles.tabs} role="tablist" aria-label={label}>
          <button
            type="button"
            role="tab"
            aria-selected={mode === 'write'}
            className={styles.tab}
            onClick={() => setMode('write')}
          >
            {writeLabel}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === 'preview'}
            className={styles.tab}
            onClick={() => setMode('preview')}
          >
            {previewLabel}
          </button>
        </div>
        <span className={styles.tabHint}>Markdown</span>
      </div>

      <div className={styles.editorArea}>
        {mode === 'write' ? (
          <>
            {id && <label htmlFor={id} className={styles.srLabel}>{label}</label>}
            <Textarea
              id={id}
              value={value}
              onChange={(e) => onChange(e.target.value)}
              aria-label={id ? undefined : label}
              placeholder={placeholder}
              className={styles.textarea}
            />
          </>
        ) : (
          <div className={styles.previewBox}>
            {value.trim() ? (
              <Markdown>{value}</Markdown>
            ) : (
              <p className={styles.previewEmpty}>{emptyPreview}</p>
            )}
          </div>
        )}
      </div>

      <div className={styles.divider} aria-hidden="true" />

      <div className={styles.footerBar}>
        <div className={styles.footerLeading}>
          {leadingActions}
          <SavedReplyMenu onInsert={(text) => {
            onChange(value ? `${value}\n\n${text}` : text)
            setMode('write')
          }} />
        </div>
        <div className={styles.footerTrailing}>
          <Button variant="solid" size="small" type="submit" disabled={disabled || submitting || !value.trim()}>
            {submitLabel}
          </Button>
        </div>
      </div>
    </form>
  )
}
