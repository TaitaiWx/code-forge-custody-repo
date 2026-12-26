import { TextLink } from 'minerva-design'
import { Link, useParams, useSearchParams } from 'react-router-dom'
import { Catalog } from '../components/ArtifactCatalog'
import { useRepositoryAccess } from '../repoAccess'
import { repositoryPage } from '../repoPaths'
import { useLang, useT } from '../i18n'
import styles from '../components/ArtifactCatalog.module.css'

export default function ArtifactsPage() {
  const [params] = useSearchParams()
  const t = useT()
  const { owner = '', name = '' } = useParams()
  const commit = params.get('commit') ?? ''
  const [lang] = useLang()
  const base = repositoryPage(owner, name)
  const { canWrite, canManageEnvironment } = useRepositoryAccess()
  return <div className={styles.page}>
    <header className={styles.row}>
      <h2>{t('work.artifacts')}</h2>
      <div className={styles.line}>
        <TextLink asChild><Link to={`/packages?${new URLSearchParams({owner,image:name})}`}>{t('packages.images')}</Link></TextLink>
        {canWrite && <TextLink asChild><Link to={base + '/releases'}>{t('releases.title')}</Link></TextLink>}
        {canManageEnvironment && <TextLink asChild><Link to={base + '/deployments'}>{t('deploy.title')}</Link></TextLink>}
      </div>
    </header>
    <p className={styles.muted}>{lang === 'zh' ? '点击名称下载原始产物。签名文件用于核验包内的 SHA256SUMS，发布或部署前会重新验签。' : 'Download artifacts by name. Detached signatures cover SHA256SUMS and are checked again before release or deployment.'}</p>
    <Catalog key={base + ':' + commit} commit={commit} />
  </div>
}
