import { createContext, ReactNode, useCallback, useContext, useEffect, useState } from 'react'

type ToastKind = 'info' | 'success' | 'error' | 'warn'
type Toast = { id: number; kind: ToastKind; msg: string }

type Ctx = {
  push: (msg: string, kind?: ToastKind) => void
  info: (msg: string) => void
  success: (msg: string) => void
  error: (msg: string) => void
  warn: (msg: string) => void
}

const noop = () => {}
const noopCtx: Ctx = { push: noop, info: noop, success: noop, error: noop, warn: noop }
const ToastCtx = createContext<Ctx>(noopCtx)

let nextID = 1

// `toast` is a module-level handle that mirrors the live ToastProvider.
// Lets non-React code (or arrow callbacks deep in JSX) call toast.error(...)
// without first calling useToast(). Initialized to no-op until the provider
// mounts, then re-bound. Safe even if multiple providers mount (last wins).
export const toast: Ctx = {
  push: (m, k) => activeCtx.push(m, k),
  info: (m) => activeCtx.info(m),
  success: (m) => activeCtx.success(m),
  error: (m) => activeCtx.error(m),
  warn: (m) => activeCtx.warn(m),
}
let activeCtx: Ctx = noopCtx

export function ToastProvider({ children }: { children: ReactNode }) {
  const [toasts, setToasts] = useState<Toast[]>([])
  const push = useCallback((msg: string, kind: ToastKind = 'info') => {
    const id = nextID++
    setToasts((prev) => [...prev, { id, kind, msg }])
    const dur = kind === 'error' || kind === 'warn' ? 6000 : 4000
    setTimeout(() => setToasts((prev) => prev.filter((t) => t.id !== id)), dur)
  }, [])
  const ctx: Ctx = {
    push,
    info: (m) => push(m, 'info'),
    success: (m) => push(m, 'success'),
    error: (m) => push(m, 'error'),
    warn: (m) => push(m, 'warn'),
  }
  useEffect(() => {
    activeCtx = ctx
    return () => {
      if (activeCtx === ctx) activeCtx = noopCtx
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])
  return (
    <ToastCtx.Provider value={ctx}>
      {children}
      <div className="fixed bottom-4 right-4 z-[100] flex flex-col gap-2 max-w-sm w-[calc(100vw-2rem)] sm:w-auto">
        {toasts.map((t) => (
          <div
            key={t.id}
            role="status"
            className={
              'rounded-md border px-3 py-2 text-sm shadow-lg backdrop-blur-sm cursor-pointer ' +
              (t.kind === 'success' ? 'bg-emerald-950/80 border-emerald-700/60 text-emerald-100' :
               t.kind === 'error'   ? 'bg-red-950/80 border-red-700/60 text-red-100' :
               t.kind === 'warn'    ? 'bg-amber-950/80 border-amber-700/60 text-amber-100' :
                                      'bg-bg-panel border-line text-fg')
            }
            onClick={() => setToasts((prev) => prev.filter((x) => x.id !== t.id))}
          >
            {t.msg}
          </div>
        ))}
      </div>
    </ToastCtx.Provider>
  )
}

export function useToast() { return useContext(ToastCtx) }
