import { createContext, ReactNode, useCallback, useContext, useEffect, useState } from 'react'
import { useT } from '../i18n'

// Replaces window.confirm — same call signature but async + styled + i18n.
//   const ok = await confirm({ title: '删除仓库?', body: '不可恢复。', danger: true })
//
// Module-level singleton (mirrors ToastProvider's pattern) so non-React code
// and arrow callbacks deep in JSX can call confirm() without useConfirm().

type Opts = {
  title?: string
  body?: ReactNode
  confirmLabel?: string
  cancelLabel?: string
  danger?: boolean
  // For typing-confirmation: requires the user to type `requireText` before confirm enables.
  requireText?: string
}

type Ctx = (opts: Opts | string) => Promise<boolean>

function normalize(opts: Opts | string): Opts {
  return typeof opts === 'string' ? { title: opts, danger: true } : opts
}

let active: Ctx = async (opts) => {
  const o = normalize(opts)
  // Pre-mount fallback: degrade gracefully to the browser confirm.
  // Should never run after ToastProvider/ConfirmProvider mount.
  return window.confirm(o.title || 'OK?')
}

export const confirm: Ctx = (opts) => active(opts)

const ConfirmCtx = createContext<Ctx>(active)

type Pending = Opts & { resolve: (v: boolean) => void }

export function ConfirmProvider({ children }: { children: ReactNode }) {
  const t = useT()
  const [pending, setPending] = useState<Pending | null>(null)
  const [typed, setTyped] = useState('')

  const ask = useCallback<Ctx>((opts) => {
    const o = normalize(opts)
    return new Promise<boolean>((resolve) => {
      setTyped('')
      setPending({ ...o, resolve })
    })
  }, [])

  useEffect(() => { active = ask; return () => { active = async () => false } }, [ask])

  function close(v: boolean) {
    if (!pending) return
    pending.resolve(v)
    setPending(null)
  }

  // Esc to cancel, Enter to confirm (when valid).
  useEffect(() => {
    if (!pending) return
    function onKey(e: KeyboardEvent) {
      if (e.key === 'Escape') close(false)
      else if (e.key === 'Enter' && !e.isComposing) {
        // Don't auto-confirm a typing-required dialog — too easy to nuke things.
        if (pending && pending.requireText) return
        close(true)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [pending])

  return (
    <ConfirmCtx.Provider value={ask}>
      {children}
      {pending && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-[200] flex items-center justify-center bg-bg/70 backdrop-blur-sm p-4"
          onClick={() => close(false)}
        >
          <div
            className="panel w-full max-w-md p-5 space-y-4 shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            {pending.title && <div className="text-base font-semibold text-fg">{pending.title}</div>}
            {pending.body && <div className="text-sm text-fg-muted">{pending.body}</div>}
            {pending.requireText && (
              <div>
                <label className="label">
                  Type <code className="font-mono text-fg">{pending.requireText}</code>
                </label>
                <input
                  autoFocus
                  value={typed}
                  onChange={(e) => setTyped(e.target.value)}
                  className="input font-mono"
                />
              </div>
            )}
            <div className="flex justify-end gap-2 pt-2">
              <button onClick={() => close(false)} className="btn-ghost">
                {pending.cancelLabel ?? t('common.cancel')}
              </button>
              <button
                onClick={() => close(true)}
                disabled={!!pending.requireText && typed !== pending.requireText}
                className={pending.danger ? 'btn-secondary text-red-400 border-red-900/50' : 'btn-primary'}
                autoFocus={!pending.requireText}
              >
                {pending.confirmLabel ?? t('common.confirm')}
              </button>
            </div>
          </div>
        </div>
      )}
    </ConfirmCtx.Provider>
  )
}

export function useConfirm() { return useContext(ConfirmCtx) }
