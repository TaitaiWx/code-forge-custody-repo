import { toast as minervaToast, useToast as useMinervaToast } from 'minerva-design'

export { ToastProvider } from 'minerva-design'

function notificationActions(api: typeof minervaToast) {
  return {
    info: api.info,
    success: api.success,
    error: (message: string) => api.danger(message, { duration: 6000 }),
  }
}

export const toast = notificationActions(minervaToast)

export function useToast() {
  return notificationActions(useMinervaToast())
}
