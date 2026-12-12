import './index.css'
import React from 'react'
import { createRoot } from 'react-dom/client'
import { BrowserRouter } from 'react-router-dom'
import { ConfigProvider } from 'minerva-design'
import App from './App'
import { ToastProvider } from './components/Toast'
import { ConfirmProvider } from './components/Confirm'
import { I18nProvider, useLang } from './i18n'
import { ThemeProvider, useTheme } from './theme'

function ForgeApp() {
  const { theme } = useTheme()
  const [language] = useLang()
  return (
    <ConfigProvider theme={theme} locale={{ language }}>
      <ToastProvider position="bottom-right">
        <ConfirmProvider>
          <BrowserRouter>
            <App />
          </BrowserRouter>
        </ConfirmProvider>
      </ToastProvider>
    </ConfigProvider>
  )
}

// 全站光标场与滚动进度：写入根元素，供氛围层探照灯与视差使用
function trackField() {
  if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
  const element = document.documentElement
  let frame = 0
  let x = .72
  let y = .28
  let px = window.innerWidth * .72
  let py = window.innerHeight * .28
  let scroll = 0
  const apply = () => {
    frame = 0
    element.style.setProperty('--mx', x.toFixed(4))
    element.style.setProperty('--my', y.toFixed(4))
    element.style.setProperty('--cursor-x', px.toFixed(1) + 'px')
    element.style.setProperty('--cursor-y', py.toFixed(1) + 'px')
    element.style.setProperty('--scroll-y', scroll.toFixed(1) + 'px')
  }
  const queue = () => { if (!frame) frame = requestAnimationFrame(apply) }
  window.addEventListener('pointermove', (event) => {
    x = event.clientX / window.innerWidth
    y = event.clientY / window.innerHeight
    px = event.clientX
    py = event.clientY
    queue()
  }, { passive: true })
  window.addEventListener('scroll', () => { scroll = window.scrollY; queue() }, { passive: true })
  apply()
}
trackField()

const root = createRoot(document.getElementById('root')!)
root.render(
  <React.StrictMode>
    <ThemeProvider>
      <I18nProvider>
        <ForgeApp />
      </I18nProvider>
    </ThemeProvider>
  </React.StrictMode>,
)
