import { type ReactNode, useCallback, useEffect, useRef, useState } from 'react'
import { Button, ConfirmDialog, FormField, Input, Modal, ModalBody, ModalFooter } from 'minerva-design'
import { useT } from '../i18n'

type Options = {
  title?: string
  body?: ReactNode
  confirmLabel?: string
  cancelLabel?: string
  danger?: boolean
  requireText?: string
}

type Confirm = (input: Options | string) => Promise<boolean>
type Pending = Options & { resolve: (confirmed: boolean) => void }

let active: Confirm = async () => false
export const confirm: Confirm = (input) => active(input)

export function ConfirmProvider({ children }: { children: ReactNode }) {
  const t = useT()
  const requests = useRef<Pending[]>([])
  const [pending, setPending] = useState<Pending>()
  const [typed, setTyped] = useState('')

  const ask = useCallback<Confirm>((input) => new Promise((resolve) => {
    const options = typeof input === 'string' ? { title: input, danger: true } : input
    const request = { ...options, resolve }
    if (requests.current.push(request) === 1) setPending(request)
  }), [])

  useEffect(() => {
    active = ask
    const queue = requests.current
    return () => {
      if (active === ask) active = async () => false
      for (const request of queue.splice(0)) request.resolve(false)
    }
  }, [ask])

  function answer(confirmed: boolean) {
    if (!pending || requests.current[0] !== pending) return
    if (confirmed && pending.requireText && typed !== pending.requireText) return
    requests.current.shift()
    setTyped('')
    setPending(requests.current[0])
    pending.resolve(confirmed)
  }

  return (
    <>
      {children}
      {pending?.requireText ? (
        <Modal
          open size="small" role="alertdialog"
          title={pending.title ?? t('common.confirm')}
          description={pending.body}
          onOpenChange={(open) => { if (!open) answer(false) }}
        >
          <ModalBody>
            <FormField label={t('confirm.type', { text: pending.requireText })}>
              <Input value={typed} onChange={(event) => setTyped(event.target.value)} autoComplete="off" />
            </FormField>
          </ModalBody>
          <ModalFooter>
            <Button variant="outline" color="neutral" onClick={() => answer(false)}>{pending.cancelLabel ?? t('common.cancel')}</Button>
            <Button color={pending.danger ? 'danger' : 'primary'} disabled={typed !== pending.requireText} onClick={() => answer(true)}>
              {pending.confirmLabel ?? t('common.confirm')}
            </Button>
          </ModalFooter>
        </Modal>
      ) : pending && (
        <ConfirmDialog
          open
          onOpenChange={(open) => { if (!open) answer(false) }}
          onConfirm={() => answer(true)}
          title={pending.title ?? t('common.confirm')}
          description={pending.body}
          confirmLabel={pending.confirmLabel ?? t('common.confirm')}
          cancelLabel={pending.cancelLabel ?? t('common.cancel')}
          color={pending.danger ? 'danger' : 'primary'}
        />
      )}
    </>
  )
}
