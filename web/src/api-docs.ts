declare function SwaggerUIBundle(config: {
  url: string
  dom_id: string
  layout: string
  deepLinking: boolean
  validatorUrl: null
}): void

function preference(key: string) {
  try { return localStorage.getItem(key) } catch { return null }
}

const theme = matchMedia('(prefers-color-scheme: dark)')
function applyTheme() {
  const saved = preference('forged_theme')
  document.documentElement.classList.toggle('dark-mode', saved === 'dark' || (saved !== 'light' && theme.matches))
}
applyTheme()
theme.addEventListener('change', applyTheme)
window.addEventListener('storage', (event) => {
  if (event.key === 'forged_theme' || event.key === null) applyTheme()
})

const lang = preference('forged_lang')
if (lang === 'zh' || (lang !== 'en' && !navigator.language.toLowerCase().startsWith('en'))) {
  const nav = document.querySelector('.mast nav')
  if (nav) {
    nav.setAttribute('lang', 'zh-CN')
    nav.setAttribute('aria-label', 'API 导航')
    nav.querySelector('.brand')?.setAttribute('aria-label', '返回 Forged 首页')
    const label = nav.querySelector('.download span')
    if (label) label.textContent = '下载 OpenAPI'
  }
}

SwaggerUIBundle({
  url: '/api/openapi.json',
  dom_id: '#swagger',
  layout: 'BaseLayout',
  deepLinking: true,
  validatorUrl: null,
})
