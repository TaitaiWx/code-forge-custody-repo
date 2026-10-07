import { useEffect, useState } from 'react'
import { BodyReactions, Reactions, type Reaction } from '../api'

const EMOJIS: { code: string; char: string }[] = [
  { code: '+1', char: '👍' },
  { code: '-1', char: '👎' },
  { code: 'heart', char: '❤️' },
  { code: 'tada', char: '🎉' },
  { code: 'rocket', char: '🚀' },
  { code: 'eyes', char: '👀' },
  { code: 'confused', char: '😕' },
  { code: 'laugh', char: '😄' },
]

const codeToChar = Object.fromEntries(EMOJIS.map((e) => [e.code, e.char]))

type CommentMode = { kind: 'pr' | 'issue' | 'review'; id: number }
type BodyMode = { body: 'pr' | 'issue'; owner: string; repo: string; num: number }
type Props = CommentMode | BodyMode

function isBody(p: Props): p is BodyMode {
  return (p as BodyMode).body !== undefined
}

export default function ReactionsPicker(props: Props) {
  const [list, setList] = useState<Reaction[]>([])
  const [open, setOpen] = useState(false)

  async function refresh() {
    try {
      if (isBody(props)) {
        const api = props.body === 'pr' ? BodyReactions.pr : BodyReactions.issue
        setList((await api.list(props.owner, props.repo, props.num)) ?? [])
      } else {
        setList((await Reactions.list(props.kind, props.id)) ?? [])
      }
    } catch {}
  }
  useEffect(() => {
    refresh()
    // re-fetch when target changes
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [JSON.stringify(props)])

  async function toggle(emoji: string, currentlyMine: boolean) {
    try {
      if (isBody(props)) {
        const api = props.body === 'pr' ? BodyReactions.pr : BodyReactions.issue
        if (currentlyMine) setList(await api.remove(props.owner, props.repo, props.num, emoji))
        else setList(await api.add(props.owner, props.repo, props.num, emoji))
      } else {
        if (currentlyMine) setList(await Reactions.remove(props.kind, props.id, emoji))
        else setList(await Reactions.add(props.kind, props.id, emoji))
      }
    } catch {}
  }

  return (
    <div className="flex items-center gap-1 mt-2 flex-wrap">
      {list.map((r) => (
        <button
          key={r.emoji}
          onClick={() => toggle(r.emoji, r.mine)}
          className={
            'inline-flex items-center gap-1 px-2 py-0.5 rounded text-xs border ' +
            (r.mine
              ? 'bg-accent/15 border-accent/40 text-fg'
              : 'bg-bg-panel border-line text-fg-muted hover:border-accent/40')
          }
          title={r.emoji}
        >
          <span>{codeToChar[r.emoji] || r.emoji}</span>
          <span className="font-mono">{r.count}</span>
        </button>
      ))}
      <div className="relative">
        <button onClick={() => setOpen((v) => !v)} className="btn-ghost text-xs px-2 py-0.5">+ react</button>
        {open && (
          <div className="absolute z-50 mt-1 panel p-1 flex gap-0.5">
            {EMOJIS.map((e) => {
              const mine = list.find((x) => x.emoji === e.code)?.mine || false
              return (
                <button
                  key={e.code}
                  onClick={() => { toggle(e.code, mine); setOpen(false) }}
                  className="text-base px-1 hover:bg-bg-hover rounded"
                  title={e.code}
                >
                  {e.char}
                </button>
              )
            })}
          </div>
        )}
      </div>
    </div>
  )
}
