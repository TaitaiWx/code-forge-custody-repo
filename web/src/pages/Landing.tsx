import { Card } from 'minerva-design'
import { Link } from 'react-router-dom'
import { useT } from '../i18n'
import viewStyles from './Landing.module.css'

// Public landing page shown to anonymous visitors at "/" when registration
// is allowed. Otherwise the router still bounces to /login as before.
//
// Intentionally minimal — we're not selling a SaaS, we're showing the
// self-hoster what comes in the binary.
export default function Landing() {
  const t = useT()
  return (
    <div className={viewStyles['stack']}>
      {/* Top bar */}
      <header className={viewStyles['header']}>
        <div className={viewStyles['toolbar']}>
          <div className={viewStyles['detail']}>forged</div>
          <div className={viewStyles['row']}>
            <Link to="/login" className={viewStyles['link']}>{t('landing.signin')}</Link>
            <Link to="/register" className={`btn-primary ${viewStyles['link-compact']}`}>{t('landing.register')}</Link>
          </div>
        </div>
      </header>

      {/* Hero */}
      <section className={viewStyles['section']}>
        <h1 className={viewStyles['heading']}>
          {t('landing.h1.line1')}<br />
          <span className={viewStyles['detail-2']}>{t('landing.h1.line2')}</span>
        </h1>
        <p className={viewStyles['description']}>
          {t('landing.subtitle')}
        </p>
        <div className={viewStyles['row-flow']}>
          <Link to="/register" className={`btn-primary ${viewStyles['link-small']}`}>{t('landing.cta.try')}</Link>
          <Link to="/discover" className={`btn-secondary ${viewStyles['link-small']}`}>{t('landing.cta.explore')}</Link>
        </div>
        <div className={viewStyles['detail-flow']}>
          curl -fsSL https://github.com/fengwenxuan/forged/releases/latest/download/install.sh | sudo bash
        </div>
      </section>

      {/* Feature grid */}
      <section className={viewStyles['section-small']}>
        <Feature title={t('landing.f1.title')} body={t('landing.f1.body')} />
        <Feature title={t('landing.f2.title')} body={t('landing.f2.body')} />
        <Feature title={t('landing.f3.title')} body={t('landing.f3.body')} />
        <Feature title={t('landing.f4.title')} body={t('landing.f4.body')} />
        <Feature title={t('landing.f5.title')} body={t('landing.f5.body')} />
        <Feature title={t('landing.f6.title')} body={t('landing.f6.body')} />
      </section>

      {/* Specs */}
      <section className={viewStyles['section-2']}>
        <h2 className={viewStyles['subheading']}>{t('landing.specs.title')}</h2>
        <div className={viewStyles['grid']}>
          <Spec label={t('landing.specs.binary')} value="16 MB" />
          <Spec label={t('landing.specs.memory')} value="20 MB idle" />
          <Spec label={t('landing.specs.deps')} value="git CLI" />
          <Spec label={t('landing.specs.platforms')} value="Linux / macOS · amd64+arm64" />
        </div>
      </section>

      <footer className={viewStyles['footer']}>
        <div className={viewStyles['detail-compact']}>
          forged · {t('landing.footerTagline')}
        </div>
      </footer>
    </div>
  )
}

function Feature({ title, body }: { title: string; body: string }) {
  return (
    <Card padding="none" className={viewStyles['feature-content']}>
      <div className={viewStyles['feature-content-2']}>{title}</div>
      <p className={viewStyles['feature-description']}>{body}</p>
    </Card>
  )
}

function Spec({ label, value }: { label: string; value: string }) {
  return (
    <Card padding="none" className={viewStyles['spec-content']}>
      <div className={viewStyles['spec-detail']}>{label}</div>
      <div className={viewStyles['spec-content-flow']}>{value}</div>
    </Card>
  )
}
