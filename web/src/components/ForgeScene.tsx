import { Badge, Button, Card, Tab, TabList, TabPanel, Tabs } from 'minerva-design'
import { useState } from 'react'
import { Icon, type IconName } from './Icon'
import { useT } from '../i18n'
import styles from './ForgeScene.module.css'

type Stage = {
  value: string
  label: string
  icon: IconName
  title: string
  body: string
  meta: string
  checks: string[]
}

export default function ForgeScene() {
  const t = useT()
  const [active, setActive] = useState('review')
  const stages: Stage[] = [
    {
      value: 'code', label: t('scene.tab.code'), icon: 'code',
      title: t('scene.code.title'), body: t('scene.code.body'), meta: 'main · 8f3c2a1',
      checks: ['Git HTTP / SSH', 'Signed commits', 'Branch protection'],
    },
    {
      value: 'review', label: t('scene.tab.review'), icon: 'pr',
      title: t('scene.review.title'), body: t('scene.review.body'), meta: '2 approvals · 0 unresolved',
      checks: ['CODEOWNERS', 'Line comments', 'Merge queue'],
    },
    {
      value: 'verify', label: t('scene.tab.verify'), icon: 'pipeline',
      title: t('scene.verify.title'), body: t('scene.verify.body'), meta: '12 checks · 1m 42s',
      checks: ['Build & test', 'Security scan', 'Artifacts'],
    },
    {
      value: 'ship', label: t('scene.tab.ship'), icon: 'deploy',
      title: t('scene.ship.title'), body: t('scene.ship.body'), meta: 'production · healthy',
      checks: ['Release', 'Registry', 'Deployment'],
    },
  ]

  return (
    <div className={styles.wrapper}>
      <Card
        padding="none"
        className={styles.card}
        onPointerMove={(e) => {
          const rect = e.currentTarget.getBoundingClientRect()
          e.currentTarget.style.setProperty('--flow-x', `${e.clientX - rect.left}px`)
          e.currentTarget.style.setProperty('--flow-y', `${e.clientY - rect.top}px`)
        }}
      >
        <div className={styles.glow} aria-hidden="true" />
        <div className={styles.repository}>
          <span className={styles.repoIcon}><Icon name="repos" size={20} /></span>
          <div><strong>acme / forge-web</strong><span>feature/one-page</span></div>
          <Badge variant="outline" color="neutral" size="small" content="PR #128" />
        </div>

        <Tabs value={active} onChange={setActive} variant="soft" color="primary" className={styles.tabs}>
          <TabList>
            {stages.map((stage) => (
              <Tab key={stage.value} value={stage.value}>
                <span className={styles.tabLabel}><Icon name={stage.icon} size={15} />{stage.label}</span>
              </Tab>
            ))}
          </TabList>
          {stages.map((stage) => (
            <TabPanel key={stage.value} value={stage.value} className={styles.panel}>
              <div className={styles.stage}>
                <span className={styles.stageIcon}><Icon name={stage.icon} size={21} /></span>
                <div><h2>{stage.title}</h2><p>{stage.body}</p></div>
              </div>
              <div className={styles.checks}>
                {stage.checks.map((check) => <span key={check}><Icon name="check" size={13} />{check}</span>)}
              </div>
              <code className={styles.meta}>{stage.meta}</code>
            </TabPanel>
          ))}
        </Tabs>

        <div className={styles.commit}>
          <span className={styles.avatar}>F</span>
          <div><strong>Refine delivery workflow</strong><span>8f3c2a1 · {t('scene.commit.status')}</span></div>
          <Button
            variant="ghost"
            color="neutral"
            size="small"
            onClick={() => setActive(stages[(stages.findIndex((stage) => stage.value === active) + 1) % stages.length].value)}
            endIcon={<Icon name="arrow" size={14} />}
          >
            {t('scene.next')}
          </Button>
        </div>
      </Card>
      <p className={styles.hint}>{t('scene.hint')}</p>
    </div>
  )
}
