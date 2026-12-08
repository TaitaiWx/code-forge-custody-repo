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
    <ConfigProvider
      theme={theme === 'dark' ? 'github-dark' : 'light'}
      primaryColor={theme === 'dark' ? '#ff7549' : '#d34b23'}
      locale={{ language }}
    >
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
