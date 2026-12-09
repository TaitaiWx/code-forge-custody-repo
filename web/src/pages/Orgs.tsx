import { Alert, Avatar, Button, Card, Empty, Input, Select, SelectItem } from 'minerva-design'
import { FormEvent, useEffect, useMemo, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import {
  ApiError, Orgs, secretProtectionModes,
  type GroupMergeApprovals, type Org, type OrgCICapacity, type OrgMember, type Repo,
  type SecretProtectionMode, type SecretProtectionPolicy, type User,
} from '../api'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import RepoCard from '../components/RepoCard'
import { toast } from '../components/Toast'
import UserPicker from '../components/UserPicker'
import { confirm } from '../components/Confirm'
import { SecretProtectionStatus } from '../components/SecretProtectionSettings'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import { OrgStoragePanel } from './OrgStorage'
import styles from './Orgs.module.css'

export function OrgsListPage() {
  const t = useT()
  const navigate = useNavigate()
  useDocumentTitle(t('orgs.title'))
  const [orgs, setOrgs] = useState<Org[] | null>(null)
  const [query, setQuery] = useState('')
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let active = true
    Orgs.mine()
      .then((list) => { if (active) { setOrgs(list ?? []); setError(null) } })
      .catch((e) => { if (active) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { active = false }
  }, [t])

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    return (orgs ?? []).filter((o) => !q || `${o.name} ${o.description}`.toLowerCase().includes(q))
  }, [orgs, query])

  return (
    <div className={styles.page}>
      <header className={styles.pageHeader}>
        <div className={styles.titleBlock}>
          <div className={styles.titleRow}>
            <h1>{t('orgs.title')}</h1>
            <span className={styles.count}>{orgs?.length ?? 0}</span>
          </div>
          <p className={styles.subtitle}>{t('orgs.subtitle')}</p>
        </div>
        <Button variant="solid" size="small" onClick={() => navigate('/orgs/new')} startIcon={<Icon name="plus" size={14} />}>
          {t('orgs.new')}
        </Button>
      </header>

      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

      {(orgs?.length ?? 0) > 0 && (
        <div className={styles.toolbar}>
          <Input
            size="small"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={t('orgs.search')}
            prefix={<Icon name="search" size={14} />}
            className={styles.searchInput}
          />
        </div>
      )}

      {orgs === null ? (
        <div className="quiet-copy">{t('common.loading')}</div>
      ) : orgs.length === 0 ? (
        <Card padding="none" className={styles.emptyCard}>
          <Empty
            size="small"
            icon={<Icon name="orgs" size={26} />}
            title={t('orgs.empty.title')}
            description={t('orgs.empty.desc')}
            action={
              <Button variant="solid" size="small" onClick={() => navigate('/orgs/new')} startIcon={<Icon name="plus" size={14} />}>
                {t('orgs.new')}
              </Button>
            }
          />
        </Card>
      ) : filtered.length === 0 ? (
        <Card padding="none" className={styles.emptyCard}>
          <Empty
            size="small"
            icon={<Icon name="search" size={24} />}
            description={t('dashboard.noResults')}
            action={
              <Button variant="link" color="primary" size="small" onClick={() => setQuery('')}>
                {t('dashboard.reset')}
              </Button>
            }
          />
        </Card>
      ) : (
        <div className={styles.orgGrid}>
          {filtered.map((org) => (
            <Link key={org.id} to={`/orgs/${encodeURIComponent(org.name)}`} className={styles.orgCard}>
              <div className={styles.orgCardTop}>
                <Avatar name={org.name} size="medium" shape="rounded" />
                <div className={styles.orgCardInfo}>
                  <div className={styles.orgCardName}>{org.name}</div>
                  <div className={styles.orgCardMeta}>
                    <span>{t('orgs.badge.org')}</span>
                    <span>·</span>
                    <RelativeTime date={org.created_at} />
                  </div>
                </div>
                <Icon name="arrow" size={15} className={styles.orgCardArrow} />
              </div>
              {org.description && <p className={styles.orgCardDesc}>{org.description}</p>}
            </Link>
          ))}
        </div>
      )}
    </div>
  )
}

export function NewOrgPage() {
  const t = useT()
  const navigate = useNavigate()
  useDocumentTitle(t('orgs.new.title'))
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  async function submit(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const o = await Orgs.create(name.trim(), description.trim())
      navigate(`/orgs/${encodeURIComponent(o.name)}`)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
      setSubmitting(false)
    }
  }

  const host = typeof window !== 'undefined' ? window.location.host : 'forged'
  const slug = name.trim() || 'acme'

  return (
    <div className={styles.formPage}>
      <header className={styles.titleBlock}>
        <h1>{t('orgs.new.title')}</h1>
        <p className={styles.subtitle}>{t('orgs.new.subtitle')}</p>
      </header>

      <Card padding="none" className={styles.formCard}>
        <form onSubmit={submit} className={styles.form} autoComplete="off">
          <div className={styles.field}>
            <label className="label">{t('orgs.new.name')}</label>
            <Input
              size="small"
              name="org-slug"
              autoComplete="off"
              value={name}
              onChange={(e) => setName(e.target.value)}
              className={styles.mono}
              placeholder="acme"
              required
              pattern="[A-Za-z][\w-]*"
              autoFocus
            />
            <div className={styles.hint}>{t('orgs.new.nameHint')}</div>
          </div>

          <div className={styles.previewBox}>
            <span className={styles.previewLabel}>{t('orgs.new.preview')}</span>
            <code className={styles.previewUrl}>{host}/{slug}</code>
          </div>

          <div className={styles.field}>
            <label className="label">{t('orgs.new.desc')}</label>
            <Input
              size="small"
              name="org-description"
              autoComplete="off"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder={t('orgs.new.descPlaceholder')}
            />
          </div>

          {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

          <div className={styles.formActions}>
            <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => navigate('/orgs')}>
              {t('common.cancel')}
            </Button>
            <Button variant="solid" size="small" type="submit" disabled={submitting || !name.trim()}>
              {submitting ? t('orgs.new.creating') : t('orgs.new.submit')}
            </Button>
          </div>
        </form>
      </Card>
    </div>
  )
}

export function OrgPage({ user }: { user: User }) {
  const t = useT()
  const navigate = useNavigate()
  const { name = '' } = useParams<{ name: string }>()
  useDocumentTitle(name || t('orgs.title'))

  const [data, setData] = useState<{ org: Org; members: OrgMember[]; repos: Repo[] } | null>(null)
  const [subgroups, setSubgroups] = useState<Org[]>([])
  const [error, setError] = useState<string | null>(null)
  const [showInvite, setShowInvite] = useState(false)
  const [inviteUsername, setInviteUsername] = useState('')
  const [inviteRole, setInviteRole] = useState<'owner' | 'admin' | 'member'>('member')
  const [showNewSubgroup, setShowNewSubgroup] = useState(false)
  const [subgroupName, setSubgroupName] = useState('')
  const [subgroupDesc, setSubgroupDesc] = useState('')
  const [creatingSubgroup, setCreatingSubgroup] = useState(false)
  const [repoQuery, setRepoQuery] = useState('')

  async function refresh() {
    setError(null)
    try {
      const [detail, groups] = await Promise.all([
        Orgs.get(name),
        Orgs.subgroups(name).catch(() => [] as Org[]),
      ])
      setData(detail)
      setSubgroups(groups ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  useEffect(() => {
    setData(null)
    setSubgroups([])
    setShowNewSubgroup(false)
    setShowInvite(false)
    void refresh()
  }, [name])

  async function invite(e: FormEvent) {
    e.preventDefault()
    try {
      await Orgs.addMember(name, inviteUsername.trim(), inviteRole)
      setInviteUsername('')
      setShowInvite(false)
      await refresh()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    }
  }

  async function createSubgroup(e: FormEvent) {
    e.preventDefault()
    if (!subgroupName.trim()) return
    setCreatingSubgroup(true)
    try {
      const created = await Orgs.createSubgroup(name, subgroupName.trim(), subgroupDesc.trim())
      setSubgroupName('')
      setSubgroupDesc('')
      setShowNewSubgroup(false)
      toast.success(created.name)
      await refresh()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setCreatingSubgroup(false)
    }
  }

  if (error) return <Alert color="danger" variant="subtle" size="small">{error}</Alert>
  if (!data) return <div className="quiet-copy">{t('common.loading')}</div>

  const role = data.members.find((m) => m.username === user.username)?.role
  const canManage = user.is_admin || role === 'owner' || role === 'admin'
  const showCapacity = !data.org.parent_id && canManage
  const segments = data.org.name.split('/').filter(Boolean)
  const filteredRepos = data.repos.filter((r) => {
    const q = repoQuery.trim().toLowerCase()
    return !q || `${r.owner}/${r.name} ${r.description}`.toLowerCase().includes(q)
  })

  return (
    <div className={styles.page}>
      <header className={styles.orgHeaderCard}>
        <div className={styles.orgHeaderLeft}>
          <Avatar name={data.org.name} size="large" shape="rounded" />
          <div className={styles.orgHeaderMeta}>
            {segments.length > 1 && (
              <nav className={styles.groupBreadcrumbs} aria-label="Group hierarchy">
                <Link to="/orgs" className={styles.crumbLink}>{t('nav.orgs')}</Link>
                {segments.slice(0, -1).map((seg, idx) => {
                  const full = segments.slice(0, idx + 1).join('/')
                  return (
                    <span key={full} className={styles.crumbGroup}>
                      <span className={styles.crumbSep}>/</span>
                      <Link to={`/orgs/${encodeURIComponent(full)}`} className={styles.crumbLink}>{seg}</Link>
                    </span>
                  )
                })}
              </nav>
            )}
            <div className={styles.titleRow}>
              <h1>{segments[segments.length - 1] ?? data.org.name}</h1>
              <span className={styles.orgTypeBadge}>
                {data.org.parent_id ? t('orgs.badge.subgroup') : t('orgs.badge.org')}
              </span>
            </div>
            {data.org.description && <p className={styles.subtitle}>{data.org.description}</p>}
            <div className={styles.orgMetaLine}>
              <span className={styles.mono}>{data.org.name}</span>
              <span>·</span>
              <RelativeTime date={data.org.created_at} />
            </div>
          </div>
        </div>

        <div className={styles.orgHeaderActions}>
          <Link className={styles.pkgLink} to={`/packages?owner=${encodeURIComponent(data.org.name)}`}>
            <Icon name="packages" size={14} />
            <span>{t('packages.title')}</span>
          </Link>
          {canManage && (
            <Button variant="outline" color="neutral" size="small" onClick={() => setShowNewSubgroup((v) => !v)} startIcon={<Icon name="folder" size={14} />}>
              {t('orgs.subgroups.new')}
            </Button>
          )}
          <Button
            variant="solid"
            size="small"
            onClick={() => navigate(`/repos/new?owner=${encodeURIComponent(data.org.name)}`)}
            startIcon={<Icon name="plus" size={14} />}
          >
            {t('repos.new')}
          </Button>
        </div>
      </header>

      {showNewSubgroup && canManage && (
        <Card padding="none" className={styles.inlineCard}>
          <form onSubmit={createSubgroup} className={styles.subgroupForm} autoComplete="off">
            <div className={styles.subgroupFormRow}>
              <div className={styles.field}>
                <label className="label">{t('orgs.subgroups.name')}</label>
                <Input
                  size="small"
                  value={subgroupName}
                  onChange={(e) => setSubgroupName(e.target.value)}
                  className={styles.mono}
                  placeholder="platform"
                  pattern="[A-Za-z][\w-]*"
                  required
                  autoFocus
                />
              </div>
              <div className={styles.field}>
                <label className="label">{t('orgs.subgroups.desc')}</label>
                <Input
                  size="small"
                  value={subgroupDesc}
                  onChange={(e) => setSubgroupDesc(e.target.value)}
                  placeholder={t('orgs.new.descPlaceholder')}
                />
              </div>
            </div>
            <div className={styles.formActions}>
              <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => setShowNewSubgroup(false)}>
                {t('common.cancel')}
              </Button>
              <Button variant="solid" size="small" type="submit" disabled={creatingSubgroup || !subgroupName.trim()}>
                {creatingSubgroup ? t('orgs.new.creating') : t('common.create')}
              </Button>
            </div>
          </form>
        </Card>
      )}

      <div className={styles.workspaceGrid}>
        <div className={styles.mainCol}>
          <section className={styles.sectionBlock}>
            <div className={styles.sectionHead}>
              <div className={styles.titleRow}>
                <h2>{t('orgs.subgroups')}</h2>
                <span className={styles.count}>{subgroups.length}</span>
              </div>
              {canManage && (
                <Button variant="ghost" color="neutral" size="small" onClick={() => setShowNewSubgroup((v) => !v)} startIcon={<Icon name="plus" size={13} />}>
                  {t('orgs.subgroups.new')}
                </Button>
              )}
            </div>
            <Card padding="none" className={styles.listCard}>
              {subgroups.length === 0 ? (
                <div className={styles.mutedRow}>{t('orgs.subgroups.empty')}</div>
              ) : (
                subgroups.map((group) => (
                  <Link key={group.id} to={`/orgs/${encodeURIComponent(group.name)}`} className={styles.subgroupRow}>
                    <div className={styles.subgroupRowLeft}>
                      <span className={styles.folderIcon}><Icon name="folder" size={15} /></span>
                      <div>
                        <div className={styles.subgroupRowName}>{group.name}</div>
                        {group.description && <div className={styles.subgroupRowDesc}>{group.description}</div>}
                      </div>
                    </div>
                    <Icon name="arrow" size={14} className={styles.orgCardArrow} />
                  </Link>
                ))
              )}
            </Card>
          </section>

          <section className={styles.sectionBlock}>
            <div className={styles.sectionHead}>
              <div className={styles.titleRow}>
                <h2>{t('orgs.repos')}</h2>
                <span className={styles.count}>{data.repos.length}</span>
              </div>
              {data.repos.length > 0 && (
                <Input
                  size="small"
                  value={repoQuery}
                  onChange={(e) => setRepoQuery(e.target.value)}
                  placeholder={t('dashboard.filter')}
                  prefix={<Icon name="search" size={14} />}
                  className={styles.inlineSearch}
                />
              )}
            </div>
            <Card padding="none" className={styles.listCard}>
              {data.repos.length === 0 ? (
                <Empty
                  size="small"
                  icon={<Icon name="repos" size={22} />}
                  description={t('orgs.repos.empty')}
                  action={
                    <Button
                      variant="solid"
                      size="small"
                      onClick={() => navigate(`/repos/new?owner=${encodeURIComponent(data.org.name)}`)}
                      startIcon={<Icon name="plus" size={14} />}
                    >
                      {t('repos.new')}
                    </Button>
                  }
                />
              ) : filteredRepos.length === 0 ? (
                <div className={styles.mutedRow}>{t('dashboard.noResults')}</div>
              ) : (
                filteredRepos.map((repo, idx) => <RepoCard key={repo.id} repo={repo} index={idx} />)
              )}
            </Card>
          </section>
        </div>

        <aside className={styles.sideCol}>
          <section className={styles.sectionBlock}>
            <div className={styles.sectionHead}>
              <div className={styles.titleRow}>
                <h2>{t('orgs.members')}</h2>
                <span className={styles.count}>{data.members.length}</span>
              </div>
              {canManage && (
                <Button variant="ghost" color="neutral" size="small" onClick={() => setShowInvite((v) => !v)}>
                  {showInvite ? t('common.cancel') : `+ ${t('orgs.members.add')}`}
                </Button>
              )}
            </div>

            {showInvite && canManage && (
              <Card padding="none" className={styles.inlineCard}>
                <form onSubmit={invite} className={styles.inviteForm}>
                  <div className={styles.field}>
                    <label className="label">{t('orgs.members.username')}</label>
                    <UserPicker value={inviteUsername} onChange={setInviteUsername} />
                  </div>
                  <div className={styles.inviteRow}>
                    <div className={styles.field}>
                      <label className="label">{t('orgs.members.role')}</label>
                      <Select size="small" value={inviteRole} onChange={(value) => setInviteRole(value as 'owner' | 'admin' | 'member')}>
                        <SelectItem value="member">{t('orgs.members.role.member')}</SelectItem>
                        <SelectItem value="admin">{t('orgs.members.role.admin')}</SelectItem>
                        <SelectItem value="owner">{t('orgs.members.role.owner')}</SelectItem>
                      </Select>
                    </div>
                    <Button variant="solid" size="small" type="submit" disabled={!inviteUsername.trim()}>
                      {t('orgs.members.add')}
                    </Button>
                  </div>
                </form>
              </Card>
            )}

            <Card padding="none" className={styles.listCard}>
              {data.members.map((m) => (
                <div key={m.username} className={styles.memberRow}>
                  <Link to={`/users/${m.username}`} className={styles.memberLink}>
                    <Avatar name={m.username} size="small" shape="rounded" />
                    <div className={styles.memberMeta}>
                      <span className={styles.memberName}>{m.username}</span>
                      <span className={styles.rolePill}>{t(`orgs.members.role.${m.role}`)}</span>
                    </div>
                  </Link>
                  {canManage && (
                    <Button
                      variant="ghost"
                      color="neutral"
                      size="small"
                      className="validation-caption"
                      onClick={async () => {
                        if (await confirm(`${t('orgs.members.remove')} ${m.username}?`)) {
                          try { await Orgs.removeMember(name, m.username); await refresh() }
                          catch (err) { toast.error(err instanceof Error ? err.message : String(err)) }
                        }
                      }}
                    >
                      {t('orgs.members.remove')}
                    </Button>
                  )}
                </div>
              ))}
            </Card>
          </section>
        </aside>
      </div>

      <section className={styles.governanceSection}>
        <h2 className={styles.governanceHeading}>{t('orgs.governance')}</h2>
        <div className={styles.governanceStack}>
          {showCapacity && <CICapacityPanel key={data.org.id} name={data.org.name} editable={user.is_admin} />}
          {showCapacity && <OrgStoragePanel key={data.org.name} name={data.org.name} editable={user.is_admin} />}
          <GroupSecretProtectionPanel key={data.org.id} name={data.org.name} />
          <GroupMergeApprovalPanel key={`approvals-${data.org.id}`} name={data.org.name} />
        </div>
      </section>
    </div>
  )
}

function GroupMergeApprovalPanel({ name }: { name: string }) {
  const t = useT()
  const [policy, setPolicy] = useState<GroupMergeApprovals | null>(null)
  const [branch, setBranch] = useState('')
  const [minimum, setMinimum] = useState('1')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    let active = true
    Orgs.mergeApprovals(name).then((result) => {
      if (active) setPolicy(result)
    }).catch((err: unknown) => {
      if (active && !(err instanceof ApiError && err.status === 403)) {
        setError(err instanceof ApiError ? err.message : t('common.failed'))
      }
    })
    return () => { active = false }
  }, [name, t])

  async function update(target: string, count: number) {
    setError('')
    setBusy(true)
    try {
      setPolicy(await Orgs.setMergeApproval(name, target, count))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  if (!policy && !error) return null
  return (
    <Card as="section" padding="none" className={styles.policyCard} aria-label={t('group_approvals.title')}>
      <h2 className={styles.policyHeading}>{t('group_approvals.title')}</h2>
      <p className="supporting-copy">{t('group_approvals.description')}</p>
      {error && <p className="validation-message" role="alert">{error}</p>}
      {policy?.editable && (
        <form
          className={styles.policyForm}
          onSubmit={(e) => {
            e.preventDefault()
            void update(branch.trim(), Number(minimum))
          }}
        >
          <label className={styles.policyLabel}>
            <span className="label">{t('group_approvals.branch')}</span>
            <Input
              size="small"
              className={styles.mono}
              value={branch}
              onChange={(e) => setBranch(e.target.value)}
              placeholder={t('group_approvals.default_branch')}
              disabled={busy}
            />
          </label>
          <label className={styles.policyLabelCompact}>
            <span className="label">{t('group_approvals.minimum')}</span>
            <Input
              size="small"
              type="number"
              min={1}
              max={100}
              required
              value={minimum}
              onChange={(e) => setMinimum(e.target.value)}
              disabled={busy}
            />
          </label>
          <Button variant="solid" size="small" type="submit" disabled={busy}>{t('common.save')}</Button>
        </form>
      )}
      {policy && (policy.rules.length ? (
        <ul className={`rows ${styles.policyList}`}>
          {policy.rules.map((rule) => (
            <li key={`${rule.group_id}/${rule.branch}`} className={styles.policyRuleRow}>
              <span>
                <strong className={rule.branch ? styles.mono : ''}>{rule.branch || t('group_approvals.default_branch')}</strong>
                <span className={styles.ruleCaption}>{t('group_approvals.floor', { count: rule.required_approvals })}</span>
              </span>
              {rule.group_id !== policy.group_id ? (
                <Link className="link" to={`/orgs/${encodeURIComponent(rule.group)}`}>
                  {t('group_approvals.inherited', { group: rule.group })}
                </Link>
              ) : policy.editable && (
                <Button variant="ghost" color="neutral" size="small" type="button" disabled={busy} onClick={() => update(rule.branch, 0)}>
                  {t('group_approvals.remove')}
                </Button>
              )}
            </li>
          ))}
        </ul>
      ) : <p className="supporting-copy">{t('group_approvals.empty')}</p>)}
    </Card>
  )
}

function GroupSecretProtectionPanel({ name }: { name: string }) {
  const t = useT()
  const [policy, setPolicy] = useState<(SecretProtectionPolicy & { editable: boolean }) | null>(null)
  const [mode, setMode] = useState<SecretProtectionMode>('disabled')
  const [subgroups, setSubgroups] = useState<Org[]>([])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    let active = true
    Orgs.secretProtection(name).then((next) => {
      if (!active) return
      setPolicy(next)
      setMode(next.mode)
      return Orgs.subgroups(name).then((groups) => {
        if (active) setSubgroups(groups)
      })
    }).catch((err: unknown) => {
      if (active && !(err instanceof ApiError && err.status === 403)) {
        setError(err instanceof ApiError ? err.message : t('common.failed'))
      }
    })
    return () => { active = false }
  }, [name, t])

  async function save(event: FormEvent) {
    event.preventDefault()
    setBusy(true)
    setError('')
    try {
      const next = await Orgs.setSecretProtection(name, mode)
      setPolicy(next)
      setMode(next.mode)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  if (!policy && !error) return null
  return (
    <Card as="section" padding="none" className={styles.policyCard} aria-label={t('secret_protection.group_title')}>
      <h2 className={styles.policyHeading}>{t('secret_protection.group_title')}</h2>
      {error && <p className="validation-message" role="alert">{error}</p>}
      {policy && (
        <>
          <p className="supporting-copy">{t('secret_protection.group_description')}</p>
          <SecretProtectionStatus policy={policy} />
          {policy.editable && (
            <form onSubmit={save} className={styles.policyForm}>
              <label className={styles.policyLabel}>
                <span className="label">{t('secret_protection.group_mode')}</span>
                <Select size="small" value={mode} disabled={busy} onChange={(value) => setMode(value as SecretProtectionMode)}>
                  {secretProtectionModes.map((value) => (
                    <SelectItem key={value} value={value}>{t(`secret_protection.mode.${value}`)}</SelectItem>
                  ))}
                </Select>
              </label>
              <Button variant="solid" size="small" type="submit" disabled={busy || policy.mode === mode}>{t('common.save')}</Button>
            </form>
          )}
          {subgroups.length > 0 && (
            <div className={styles.subgroupLinks}>
              <h3 className={styles.subgroupLinksTitle}>{t('secret_protection.subgroups')}</h3>
              <ul className={styles.subgroupLinksList}>
                {subgroups.map((group) => (
                  <li key={group.id}>
                    <Link className="accent-link" to={`/orgs/${encodeURIComponent(group.name)}`}>{group.name}</Link>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </>
      )}
    </Card>
  )
}

function CICapacityPanel({ name, editable }: { name: string; editable: boolean }) {
  const t = useT()
  const [capacity, setCapacity] = useState<OrgCICapacity | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(true)
  const [reload, setReload] = useState(0)

  useEffect(() => {
    let active = true
    setBusy(true)
    setError('')
    Orgs.ciCapacity(name).then((next) => {
      if (active) setCapacity(next)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : String(err))
    }).finally(() => {
      if (active) setBusy(false)
    })
    return () => { active = false }
  }, [name, reload])

  async function saveLimits(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    const form = new FormData(e.currentTarget)
    setBusy(true)
    setError('')
    try {
      await Orgs.setCILimits(name, {
        pipeline_limit: Number(form.get('pipeline_limit')),
        runner_job_limit: Number(form.get('runner_job_limit')),
      })
      setReload((value) => value + 1)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      setBusy(false)
    }
  }

  return (
    <Card as="section" padding="none" aria-label={t('org.ci_capacity')} className={styles.policyCard}>
      <div className={styles.policyHeader}>
        <h2 className={styles.policyHeading}>{t('org.ci_capacity')}</h2>
        <Button variant="ghost" color="neutral" size="small" type="button" disabled={busy} onClick={() => setReload((value) => value + 1)}>
          {t('common.refresh')}
        </Button>
      </div>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {!capacity && busy && <p role="status" className="quiet-copy">{t('common.loading')}</p>}
      {capacity && (
        <>
          <dl className={styles.capacityGrid}>
            <div><dt className="muted-copy">{t('org.ci_reserved')}</dt><dd>{capacity.reserved_pipelines} / {capacity.pipeline_limit}</dd></div>
            <div><dt className="muted-copy">{t('org.ci_queued')}</dt><dd>{capacity.queued_pipelines}</dd></div>
            <div><dt className="muted-copy">{t('org.ci_runner_running')}</dt><dd>{capacity.running_runner_jobs} / {capacity.runner_job_limit}</dd></div>
            <div><dt className="muted-copy">{t('org.ci_runner_queued')}</dt><dd>{capacity.queued_runner_jobs}</dd></div>
          </dl>
          {editable && (
            <form key={`${capacity.pipeline_limit}:${capacity.runner_job_limit}`} onSubmit={saveLimits} className={styles.policyForm}>
              <label className={styles.policyLabel}>
                <span className="label">{t('org.ci_pipeline_limit')}</span>
                <Input size="small" type="number" min={1} max={1024} name="pipeline_limit" defaultValue={capacity.pipeline_limit} required disabled={busy} />
              </label>
              <label className={styles.policyLabel}>
                <span className="label">{t('org.ci_runner_limit')}</span>
                <Input size="small" type="number" min={1} max={4096} name="runner_job_limit" defaultValue={capacity.runner_job_limit} required disabled={busy} />
              </label>
              <Button variant="solid" size="small" type="submit" disabled={busy}>{t('common.save')}</Button>
            </form>
          )}
        </>
      )}
    </Card>
  )
}
