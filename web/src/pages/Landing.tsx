import { Badge, Button, Divider, IconButton, SegmentedControl, Tab, TabList, TabPanel, Tabs, Tag } from 'minerva-design'
import { useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import ForgeScene from '../components/ForgeScene'
import { ForgeMark, Icon, type IconName } from '../components/Icon'
import { useToast } from '../components/Toast'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import styles from './Landing.module.css'

type InstallMode = 'docker' | 'source'

type WorkflowStep = {
  id: string
  index: string
  icon: IconName
  label: string
  body: string
  snippet: string
  tags: string[]
}

type Pillar = {
  icon: IconName
  title: string
  body: string
  protocol: string
}

const INSTALL_COMMANDS: Record<InstallMode, { title: string; command: string; hint: string }> = {
  docker: {
    title: 'Docker Compose',
    command: 'docker compose up -d --build --wait',
    hint: 'http://127.0.0.1:8080 · SSH :2222',
  },
  source: {
    title: 'Single Binary',
    command: 'make build && ./forged serve --data-dir=_data --migrate',
    hint: 'Rust + embedded React UI · SQLite default',
  },
}

export default function Landing() {
  const t = useT()
  const navigate = useNavigate()
  const toast = useToast()
  const [lang, setLang] = useLang()
  const { theme, toggle } = useTheme()
  const [workflowTab, setWorkflowTab] = useState('commit')
  const [installMode, setInstallMode] = useState<InstallMode>('docker')

  const workflowSteps: WorkflowStep[] = [
    {
      id: 'commit',
      index: '01',
      icon: 'code',
      label: t('scene.tab.code'),
      body: t('landing.workflow.commit'),
      snippet: 'git push origin feature/payment-guard --signed\n# verified GPG · secret push scan clean · 0 findings',
      tags: ['Git HTTP / SSH', 'Git LFS', 'GPG Signatures'],
    },
    {
      id: 'review',
      index: '02',
      icon: 'pr',
      label: t('scene.tab.review'),
      body: t('landing.workflow.review'),
      snippet: 'forge pr create --base main --reviewer @platform\n# CODEOWNERS matched · 2 approvals · queued for merge',
      tags: ['Line Review', 'CODEOWNERS', 'Merge Queue'],
    },
    {
      id: 'verify',
      index: '03',
      icon: 'pipeline',
      label: t('scene.tab.verify'),
      body: t('landing.workflow.verify'),
      snippet: 'forged-runner exec .github/workflows/ci.yml\n# matrix [sqlite, postgres] · OSV + SAST gate passed',
      tags: ['Actions YAML', 'Docker Runner', 'OSV & SAST'],
    },
    {
      id: 'release',
      index: '04',
      icon: 'deploy',
      label: t('scene.tab.ship'),
      body: t('landing.workflow.release'),
      snippet: 'docker push forge.internal/core/api:v1.0.0\n# OCI digest signed · Argo CD revision synced',
      tags: ['OCI / npm / Maven / PyPI', 'Service Catalog', 'Deploy Approvals'],
    },
  ]

  const pillars: Pillar[] = [
    { icon: 'branch', title: t('landing.f1.title'), body: t('landing.f1.body'), protocol: 'GIT · LFS' },
    { icon: 'pipeline', title: t('landing.f2.title'), body: t('landing.f2.body'), protocol: 'CI · RUNNER' },
    { icon: 'packages', title: t('landing.f3.title'), body: t('landing.f3.body'), protocol: 'OCI · NPM · PYPI' },
    { icon: 'admin', title: t('landing.f4.title'), body: t('landing.f4.body'), protocol: 'OIDC · SAML · 2FA' },
    { icon: 'lock', title: t('landing.f5.title'), body: t('landing.f5.body'), protocol: 'AES-GCM · S3' },
    { icon: 'sparkles', title: t('landing.f6.title'), body: t('landing.f6.body'), protocol: 'PROMETHEUS · MCP' },
  ]

  const activeInstall = INSTALL_COMMANDS[installMode]

  function handleCopyCommand() {
    navigator.clipboard.writeText(activeInstall.command)
      .then(() => toast.success(t('common.copied')))
      .catch(() => {})
  }

  return (
    <div
      className={styles.page}
      onPointerMove={(e) => {
        e.currentTarget.style.setProperty('--mx', `${e.clientX}px`)
        e.currentTarget.style.setProperty('--my', `${e.clientY}px`)
      }}
    >
      <div className={styles.atmosphere} aria-hidden="true" />
      <div className={styles.gridLines} aria-hidden="true" />

      <header className={styles.headerWrap}>
        <div className={styles.header}>
          <Link to="/" className={styles.brand} aria-label="forged home">
            <ForgeMark size={30} />
            <span>forged<i>.</i></span>
          </Link>
          <nav className={styles.nav} aria-label="Main navigation">
            <a href="#workflow">{t('landing.nav.workflow')}</a>
            <a href="#capabilities">{t('landing.nav.capabilities')}</a>
            <a href="#specs">{t('landing.nav.specs')}</a>
            <Link to="/discover">{t('landing.cta.explore')}</Link>
            <a href="/api/docs" target="_blank" rel="noopener">API</a>
          </nav>
          <div className={styles.headerActions}>
            <Button
              variant="ghost"
              color="neutral"
              size="small"
              onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}
            >
              {t('lang.toggle')}
            </Button>
            <IconButton
              icon={<Icon name={theme === 'dark' ? 'sun' : 'moon'} size={17} />}
              label={theme === 'dark' ? t('theme.light') : t('theme.dark')}
              showTooltip={false}
              variant="ghost"
              color="neutral"
              size="small"
              onClick={toggle}
            />
            <Button variant="ghost" color="neutral" size="small" onClick={() => navigate('/login')}>
              {t('landing.signin')}
            </Button>
            <Button variant="solid" color="primary" size="small" onClick={() => navigate('/register')}>
              {t('landing.register')}
            </Button>
          </div>
        </div>
      </header>

      <main className={styles.main}>
        <section className={styles.hero}>
          <div className={styles.intro}>
            <Badge variant="subtle" color="primary" size="medium" content={t('landing.onepage.eyebrow')} />
            <h1 className={styles.headline}>
              {t('landing.onepage.title1')}
              <span>{t('landing.onepage.title2')}</span>
            </h1>
            <p className={styles.subtitle}>{t('landing.onepage.subtitle')}</p>

            <div className={styles.actions}>
              <Button
                variant="solid"
                color="primary"
                size="large"
                onClick={() => navigate('/register')}
                endIcon={<Icon name="arrow" size={17} />}
              >
                {t('landing.cta.try')}
              </Button>
              <Button
                variant="outline"
                color="neutral"
                size="large"
                onClick={() => navigate('/discover')}
              >
                {t('landing.cta.explore')}
              </Button>
            </div>

            <div className={styles.proofStrip}>
              <div className={styles.proofItem}>
                <strong>1</strong>
                <span>{t('landing.proof.binary')}</span>
              </div>
              <Divider orientation="vertical" flexItem spacing={0} />
              <div className={styles.proofItem}>
                <strong>4</strong>
                <span>{t('landing.proof.registries')}</span>
              </div>
              <Divider orientation="vertical" flexItem spacing={0} />
              <div className={styles.proofItem}>
                <strong>100%</strong>
                <span>{t('landing.proof.control')}</span>
              </div>
            </div>
          </div>

          <ForgeScene />
        </section>

        <section id="workflow" className={styles.section}>
          <div className={styles.sectionHead}>
            <span className={styles.kicker}>01 / {t('landing.nav.workflow').toUpperCase()}</span>
            <h2>{t('landing.workflow.title')}</h2>
            <p>{t('landing.workflow.body')}</p>
          </div>

          <Tabs
            value={workflowTab}
            onChange={setWorkflowTab}
            variant="soft"
            color="primary"
            className={styles.workflowTabs}
          >
            <TabList>
              {workflowSteps.map((step) => (
                <Tab key={step.id} value={step.id}>
                  <span className={styles.workflowTabInner}>
                    <span className={styles.stepNum}>{step.index}</span>
                    <Icon name={step.icon} size={15} />
                    <span>{step.label}</span>
                  </span>
                </Tab>
              ))}
            </TabList>
            {workflowSteps.map((step) => (
              <TabPanel key={step.id} value={step.id} className={styles.workflowPanel}>
                <div className={styles.workflowText}>
                  <div className={styles.workflowTitleRow}>
                    <span className={styles.stepBadge}>{step.index}</span>
                    <h3>{step.label}</h3>
                  </div>
                  <p>{step.body}</p>
                  <div className={styles.workflowTags}>
                    {step.tags.map((tag) => (
                      <Tag key={tag} variant="outline" color="neutral" size="small">{tag}</Tag>
                    ))}
                  </div>
                </div>
                <pre className={styles.terminal}>
                  <code>{step.snippet}</code>
                </pre>
              </TabPanel>
            ))}
          </Tabs>
        </section>

        <section id="capabilities" className={styles.section}>
          <div className={styles.sectionHead}>
            <span className={styles.kicker}>02 / {t('landing.nav.capabilities').toUpperCase()}</span>
            <h2>{t('landing.capabilities.title')}</h2>
            <p>{t('landing.capabilities.body')}</p>
          </div>

          <div className={styles.pillarGrid}>
            {pillars.map((item) => (
              <article key={item.title} className={styles.pillar}>
                <div className={styles.pillarTop}>
                  <Icon name={item.icon} size={20} className={styles.pillarIcon} />
                  <Tag variant="subtle" color="neutral" size="small">{item.protocol}</Tag>
                </div>
                <h3>{item.title}</h3>
                <p>{item.body}</p>
              </article>
            ))}
          </div>
        </section>

        <section id="specs" className={styles.specsSection}>
          <div className={styles.specsLeft}>
            <span className={styles.kicker}>03 / {t('landing.nav.specs').toUpperCase()}</span>
            <h2 className={styles.specsTitle}>{t('landing.specs.headline')}</h2>
            <p className={styles.specsBody}>{t('landing.specs.body')}</p>
            <div className={styles.metrics}>
              <div>
                <strong>1</strong>
                <span>{t('landing.specs.binary')}</span>
              </div>
              <div>
                <strong>SQLite / PG</strong>
                <span>Database</span>
              </div>
              <div>
                <strong>0</strong>
                <span>{t('landing.specs.deps')}</span>
              </div>
              <div>
                <strong>Linux / macOS</strong>
                <span>{t('landing.specs.platforms')}</span>
              </div>
            </div>
          </div>

          <div className={styles.launchBox}>
            <div className={styles.launchHead}>
              <span className={styles.launchTitle}>
                <Icon name="terminal" size={16} />
                {activeInstall.title}
              </span>
              <SegmentedControl
                size="small"
                value={installMode}
                onChange={(v) => setInstallMode(v as InstallMode)}
                options={[
                  { value: 'docker', label: 'Docker' },
                  { value: 'source', label: 'Binary' },
                ]}
              />
            </div>
            <div className={styles.launchCommand}>
              <code><span>$</span> {activeInstall.command}</code>
              <IconButton
                icon={<Icon name="copy" size={15} />}
                label={t('common.copy')}
                showTooltip={false}
                variant="ghost"
                color="neutral"
                size="small"
                onClick={handleCopyCommand}
              />
            </div>
            <p className={styles.launchHint}>{activeInstall.hint}</p>
          </div>
        </section>

        <section className={styles.closing}>
          <h2>{t('landing.final.title')}</h2>
          <p>{t('landing.final.body')}</p>
          <div className={styles.closingActions}>
            <Button
              variant="solid"
              color="primary"
              size="large"
              onClick={() => navigate('/register')}
              endIcon={<Icon name="arrow" size={17} />}
            >
              {t('landing.cta.try')}
            </Button>
            <Button
              variant="outline"
              color="neutral"
              size="large"
              onClick={() => navigate('/login')}
            >
              {t('landing.signin')}
            </Button>
          </div>
        </section>
      </main>

      <footer className={styles.footer}>
        <span>Rust · SQLite / PostgreSQL · Linux / macOS</span>
        <span><i />{t('landing.onepage.footer')}</span>
      </footer>
    </div>
  )
}
