import { useEffect, useState } from 'react'
import { SavedReplies, type SavedReply } from '../api'

export default function SavedReplyMenu({ onInsert }: { onInsert: (text: string) => void }) {
  const [list, setList] = useState<SavedReply[]>([])
  const [open, setOpen] = useState(false)
  useEffect(() => {
    SavedReplies.list().then((l) => setList(l ?? [])).catch(() => setList([]))
  }, [])
  if (list.length === 0) return null
  return (
    <div className="relative inline-block">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="btn-ghost text-xs px-2 py-0.5"
        title="Insert a saved reply"
      >
        ↳ Saved replies
      </button>
      {open && (
        <div className="absolute z-50 mt-1 panel p-1 max-h-64 overflow-auto w-64">
          {list.map((r) => (
            <button
              key={r.id}
              type="button"
              onClick={() => { onInsert(r.body); setOpen(false) }}
              className="block w-full text-left px-2 py-1 rounded hover:bg-bg-hover"
            >
              <div className="text-xs font-mono text-fg">{r.title}</div>
              <div className="text-[10px] text-fg-subtle truncate">{r.body}</div>
            </button>
          ))}
        </div>
      )}
    </div>
  )
}
