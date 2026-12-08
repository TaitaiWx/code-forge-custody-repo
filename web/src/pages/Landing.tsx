import { useState } from 'react'
import { Link } from 'react-router-dom'
import ForgeScene from '../components/ForgeScene'
import { ForgeMark, Icon, type IconName } from '../components/Icon'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import styles from './Landing.module.css'

const installCommand = 'curl -fsSL https://github.com/fengwenxuan/forged/releases/latest/download/install.sh | sudo bash'

export default function Landing() {
  const t = useT()
  const [lang, setLang] = useLang()
  const { theme, toggle } = useTheme()
  const [copied, setCopied] = useState(false)

  async function copyInstall() {
    try {
      await navigator.clipboard.writeText(installCommand)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1800)
    } catch {}
  }

  const features: { title: string; body: string; icon: IconName; label: string; tags: string[] }[] = [
    { title: t('landing.f1.title'), body: t('landing.f1.body'), icon: 'branch', label: 'SOURCE', tags: ['Git HTTP + SSH', 'LFS', 'CODEOWNERS'] },
    { title: t('landing.f2.title'), body: t('landing.f2.body'), icon: 'pipeline', label: 'DELIVERY', tags: ['Actions YAML', 'Matrix', 'Runner'] },
    { title: t('landing.f3.title'), body: t('landing.f3.body'), icon: 'packages', label: 'ARTIFACTS', tags: ['OCI', 'npm', 'Maven', 'PyPI'] },
    { title: t('landing.f4.title'), body: t('landing.f4.body'), icon: 'admin', label: 'IDENTITY', tags: ['OIDC / SAML', 'LDAP', '2FA'] },
    { title: t('landing.f5.title'), body: t('landing.f5.body'), icon: 'lock', label: 'RESILIENCE', tags: ['AES-GCM', 'SHA-256', 'S3'] },
    { title: t('landing.f6.title'), body: t('landing.f6.body'), icon: 'insights', label: 'OPERATIONS', tags: ['Prometheus', 'OpenTelemetry', 'CLI'] },
  ]

  return (
    <div className={styles.page}>
      <div className={styles.pageGrid} aria-hidden="true" />
      <header className={styles.header}>
        <div className={styles.headerInner}>
          <Link to="/" className={styles.brand}><ForgeMark size={34} /><span>forged<i>.</i></span></Link>
          <nav className={styles.nav} aria-label="Main navigation">
            <a href="#workflow">{t('landing.nav.workflow')}</a>
            <a href="#capabilities">{t('landing.nav.capabilities')}</a>
            <a href="#specs">{t('landing.nav.specs')}</a>
          </nav>
          <div className={styles.headerActions}>
            <button type="button" className={styles.textButton} onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}>{t('lang.toggle')}</button>
            <button type="button" className={styles.iconButton} onClick={toggle} title={theme === 'dark' ? t('theme.light') : t('theme.dark')} aria-label={theme === 'dark' ? t('theme.light') : t('theme.dark')}><Icon name={theme === 'dark' ? 'sun' : 'moon'} size={16} /></button>
            <Link to="/login" className={styles.signin}>{t('landing.signin')}</Link>
            <Link to="/register" className={styles.register}>{t('landing.register')}<Icon name="arrow" size={14} /></Link>
          </div>
        </div>
      </header>

      <main>
        <section className={styles.hero}>
          <div className={styles.heroGlow} aria-hidden="true" />
          <div className={styles.heroCopy}>
            <div className={styles.eyebrow}><span><i /> OPEN SOURCE</span><b>/</b><span>SELF-HOSTED</span></div>
            <h1 className={styles.heading}>
              <span>{t('landing.h1.line1')}</span>
              <em>{t('landing.h1.line2')}</em>
            </h1>
            <p className={styles.subtitle}>{t('landing.subtitle')}</p>
            <div className={styles.ctaRow}>
              <Link to="/register" className={styles.primaryCta}>{t('landing.cta.try')}<span><Icon name="arrow" size={18} /></span></Link>
              <Link to="/discover" className={styles.secondaryCta}>{t('landing.cta.explore')}<Icon name="chevron" size={15} /></Link>
            </div>
            <div className={styles.proof}>
              <div><strong>01</strong><span>{t('landing.proof.binary')}</span></div>
              <div><strong>04</strong><span>{t('landing.proof.registries')}</span></div>
              <div><strong>∞</strong><span>{t('landing.proof.control')}</span></div>
            </div>
          </div>
          <div className={styles.heroScene}><ForgeScene /></div>
          <div className={styles.heroFoot}>
            <span>RUST CORE · REACT INTERFACE · SQLITE / POSTGRESQL</span>
            <a href="#workflow">{t('landing.scroll')}<i /></a>
          </div>
        </section>

        <section className={styles.workflow} id="workflow">
          <div className={styles.sectionHeading}>
            <div><span className={styles.kicker}>01 / {t('landing.nav.workflow')}</span><h2>{t('landing.workflow.title')}</h2></div>
            <p>{t('landing.workflow.body')}</p>
          </div>
          <div className={styles.workflowTrack}>
            {[
              { n: '01', icon: 'code' as IconName, name: 'Commit', text: t('landing.workflow.commit') },
              { n: '02', icon: 'pr' as IconName, name: 'Review', text: t('landing.workflow.review') },
              { n: '03', icon: 'pipeline' as IconName, name: 'Verify', text: t('landing.workflow.verify') },
              { n: '04', icon: 'deploy' as IconName, name: 'Release', text: t('landing.workflow.release') },
            ].map((step, index) => (
              <article className={styles.step} key={step.n}>
                <div className={styles.stepTop}><span>{step.n}</span><Icon name={step.icon} size={23} /></div>
                <h3>{step.name}</h3><p>{step.text}</p>
                {index < 3 && <div className={styles.stepConnector} aria-hidden="true"><i /><Icon name="arrow" size={14} /></div>}
              </article>
            ))}
          </div>
        </section>

        <section className={styles.capabilities} id="capabilities">
          <div className={styles.sectionHeading}>
            <div><span className={styles.kicker}>02 / {t('landing.nav.capabilities')}</span><h2>{t('landing.capabilities.title')}</h2></div>
            <p>{t('landing.capabilities.body')}</p>
          </div>
          <div className={styles.featureGrid}>
            {features.map((feature, index) => (
              <article
                className={`${styles.feature} ${index === 0 || index === 5 ? styles.featureWide : ''}`}
                key={feature.label}
                onPointerMove={(e) => {
                  const rect = e.currentTarget.getBoundingClientRect()
                  e.currentTarget.style.setProperty('--feature-x', `${e.clientX - rect.left}px`)
                  e.currentTarget.style.setProperty('--feature-y', `${e.clientY - rect.top}px`)
                }}
              >
                <div className={styles.featureGlow} aria-hidden="true" />
                <div className={styles.featureTop}><span>{feature.label}</span><Icon name={feature.icon} size={23} /></div>
                <h3>{feature.title}</h3>
                <p>{feature.body}</p>
                <div className={styles.tags}>{feature.tags.map((tag) => <span key={tag}>{tag}</span>)}</div>
                <span className={styles.featureNumber}>0{index + 1}</span>
              </article>
            ))}
          </div>
        </section>

        <section className={styles.specs} id="specs">
          <div className={styles.specIntro}>
            <span className={styles.kicker}>03 / {t('landing.nav.specs')}</span>
            <h2>{t('landing.specs.headline')}</h2>
            <p>{t('landing.specs.body')}</p>
            <div className={styles.terminal}>
              <div className={styles.terminalTop}><span><i /><i /><i /></span><code>INSTALL.SH</code><button type="button" onClick={copyInstall} aria-label={t('common.copy')}><Icon name={copied ? 'check' : 'copy'} size={15} />{copied ? t('common.copied') : t('common.copy')}</button></div>
              <div className={styles.command}><span>$</span><code>{installCommand}</code></div>
            </div>
          </div>
          <div className={styles.specGrid}>
            <Spec label={t('landing.specs.binary')} value="16" unit="MB" detail="SINGLE EXECUTABLE" />
            <Spec label={t('landing.specs.memory')} value="20" unit="MB" detail="IDLE FOOTPRINT" />
            <Spec label={t('landing.specs.deps')} value="Git" unit="CLI" detail="NO STACK TO MANAGE" />
            <Spec label={t('landing.specs.platforms')} value="2" unit="ARCH" detail="AMD64 + ARM64" />
          </div>
        </section>

        <section className={styles.finalCta}>
          <div className={styles.finalOrb} aria-hidden="true" />
          <span className={styles.kicker}>YOUR CODE. YOUR INFRASTRUCTURE.</span>
          <h2>{t('landing.final.title')}</h2>
          <p>{t('landing.final.body')}</p>
          <Link to="/register" className={styles.primaryCta}>{t('landing.cta.try')}<span><Icon name="arrow" size={18} /></span></Link>
        </section>
      </main>

      <footer className={styles.footer}>
        <Link to="/" className={styles.brand}><ForgeMark size={27} /><span>forged<i>.</i></span></Link>
        <span>{t('landing.footerTagline')}</span>
        <div><a href="/api/docs">API</a><a href="https://github.com/fengwenxuan/forged" target="_blank" rel="noopener">GITHUB ↗</a><span>© FORGED</span></div>
      </footer>
    </div>
  )
}

function Spec({ label, value, unit, detail }: { label: string; value: string; unit: string; detail: string }) {
  return (
    <article className={styles.spec}>
      <span>{label}</span>
      <div><strong>{value}</strong><em>{unit}</em></div>
      <small>{detail}</small>
    </article>
  )
}
