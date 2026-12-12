import { Button, Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { BodyReactions, Reactions, type Reaction } from '../api'
import { useT } from '../i18n'
import viewStyles from './ReactionsPicker.module.css'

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
  const t = useT()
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
    <div className={viewStyles['row']}>
      {list.map((r) => (
        <Button variant="ghost" color="neutral" size="small"
          key={r.emoji}
          onClick={() => toggle(r.emoji, r.mine)}
          className={
            `${viewStyles['action']} ` +
            (r.mine
              ? viewStyles['selected']
              : viewStyles['muted'])
          }
          title={r.emoji}
        >
          <span>{codeToChar[r.emoji] || r.emoji}</span>
          <span className={viewStyles['identifier']}>{r.count}</span>
        </Button>
      ))}
      <div className={viewStyles['content']}>
        <Button variant="ghost" color="neutral" size="small" onClick={() => setOpen((v) => !v)} className={viewStyles['action-compact']}>{t('work.reaction')}</Button>
        {open && (
          <Card padding="none" className={viewStyles['row-flow']}>
            {EMOJIS.map((e) => {
              const mine = list.find((x) => x.emoji === e.code)?.mine || false
              return (
                <Button variant="ghost" color="neutral" size="small"
                  key={e.code}
                  onClick={() => { toggle(e.code, mine); setOpen(false) }}
                  className={viewStyles['action-emoji']}
                  title={e.code}
                >
                  {e.char}
                </Button>
              )
            })}
          </Card>
        )}
      </div>
    </div>
  )
}
