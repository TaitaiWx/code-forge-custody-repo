import { Link } from 'react-router-dom'
import { useT } from '../i18n'

// Public landing page shown to anonymous visitors at "/" when registration
// is allowed. Otherwise the router still bounces to /login as before.
//
// Intentionally minimal — we're not selling a SaaS, we're showing the
// self-hoster what comes in the binary.
export default function Landing() {
  const t = useT()
  return (
    <div className="min-h-screen flex flex-col">
      {/* Top bar */}
      <header className="bg-bg-subtle">
        <div className="max-w-5xl mx-auto px-6 h-12 flex items-center justify-between">
          <div className="font-mono text-sm font-semibold">forged</div>
          <div className="flex items-center gap-3 text-sm">
            <Link to="/login" className="text-fg-muted hover:text-fg">{t('landing.signin')}</Link>
            <Link to="/register" className="btn-primary text-xs">{t('landing.register')}</Link>
          </div>
        </div>
      </header>

      {/* Hero */}
      <section className="max-w-5xl mx-auto px-6 py-20">
        <h1 className="text-4xl md:text-5xl font-semibold tracking-tight">
          {t('landing.h1.line1')}<br />
          <span className="text-accent">{t('landing.h1.line2')}</span>
        </h1>
        <p className="mt-5 text-lg text-fg-muted max-w-2xl">
          {t('landing.subtitle')}
        </p>
        <div className="mt-7 flex gap-3">
          <Link to="/register" className="btn-primary text-sm">{t('landing.cta.try')}</Link>
          <Link to="/discover" className="btn-secondary text-sm">{t('landing.cta.explore')}</Link>
        </div>
        <div className="mt-4 text-xs text-fg-subtle font-mono break-all">
          curl -fsSL https://github.com/fengwenxuan/forged/releases/latest/download/install.sh | sudo bash
        </div>
      </section>

      {/* Feature grid */}
      <section className="max-w-5xl mx-auto px-6 pb-20 grid md:grid-cols-2 gap-6 text-sm">
        <Feature title={t('landing.f1.title')} body={t('landing.f1.body')} />
        <Feature title={t('landing.f2.title')} body={t('landing.f2.body')} />
        <Feature title={t('landing.f3.title')} body={t('landing.f3.body')} />
        <Feature title={t('landing.f4.title')} body={t('landing.f4.body')} />
        <Feature title={t('landing.f5.title')} body={t('landing.f5.body')} />
        <Feature title={t('landing.f6.title')} body={t('landing.f6.body')} />
      </section>

      {/* Specs */}
      <section className="max-w-5xl mx-auto px-6 pb-20">
        <h2 className="text-lg font-semibold mb-4">{t('landing.specs.title')}</h2>
        <div className="grid md:grid-cols-4 gap-4 text-sm">
          <Spec label={t('landing.specs.binary')} value="16 MB" />
          <Spec label={t('landing.specs.memory')} value="20 MB idle" />
          <Spec label={t('landing.specs.deps')} value="git CLI" />
          <Spec label={t('landing.specs.platforms')} value="Linux / macOS · amd64+arm64" />
        </div>
      </section>

      <footer className="mt-auto bg-bg-subtle">
        <div className="max-w-5xl mx-auto px-6 py-6 text-xs text-fg-subtle font-mono">
          forged · {t('landing.footerTagline')}
        </div>
      </footer>
    </div>
  )
}

function Feature({ title, body }: { title: string; body: string }) {
  return (
    <div className="panel p-5">
      <div className="text-base font-semibold">{title}</div>
      <p className="mt-2 text-fg-muted leading-relaxed">{body}</p>
    </div>
  )
}

function Spec({ label, value }: { label: string; value: string }) {
  return (
    <div className="panel p-3">
      <div className="text-[11px] text-fg-subtle uppercase tracking-wide">{label}</div>
      <div className="mt-1 font-mono">{value}</div>
    </div>
  )
}
