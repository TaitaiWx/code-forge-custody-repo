import { Button, Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Search, SiteSearch, type EntityHit, type SearchHit } from '../api'
import { repositoryFilePage } from '../repoPaths'
import viewStyles from './SearchResults.module.css'

// Semantic search hits (migration 0022). Shape kept inline because the only
// consumer is this page.
type SemanticHit = { file: string; score: number; sha256: string; snippet: string }

export default function SearchResults() {
  const [params, setParams] = useSearchParams()
  const q = params.get('q') || ''
  // `repo` query param scopes the search to one repo and unlocks semantic mode.
  // Format: "owner/name" so a single param carries both. Empty = global keyword search.
  const repoParam = params.get('repo') || ''
  const mode = params.get('mode') === 'semantic' && repoParam ? 'semantic' : 'keyword'

  const [results, setResults] = useState<SearchHit[] | null>(null)
  const [entities, setEntities] = useState<EntityHit[]>([])
  const [semanticHits, setSemanticHits] = useState<SemanticHit[] | null>(null)
  const [semanticInfo, setSemanticInfo] = useState<{ indexed_count: number; model?: string; hint?: string } | null>(null)
  const [reindexing, setReindexing] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!q) {
      setResults([])
      setEntities([])
      setSemanticHits([])
      return
    }
    setError(null)
    if (mode === 'semantic') {
      // Per-repo semantic search. Keyword + entity searches are skipped — the
      // user already chose semantic mode explicitly via the toggle.
      setResults([])
      setEntities([])
      setSemanticHits(null)
      const [owner, name] = repoParam.split('/', 2)
      Search.semantic(owner, name, q, 20)
        .then((res) => {
          setSemanticHits(res.hits ?? [])
          setSemanticInfo({ indexed_count: res.indexed_count, model: res.model, hint: res.hint })
        })
        .catch((e) => setError(String(e)))
      return
    }
    setResults(null)
    setSemanticHits([])
    setSemanticInfo(null)
    Promise.all([Search.query(q), SiteSearch.entities(q).catch(() => [] as EntityHit[])])
      .then(([code, ent]) => { setResults(code ?? []); setEntities(ent ?? []) })
      .catch((e) => setError(String(e)))
  }, [q, mode, repoParam])

  async function reindex() {
    if (!repoParam || reindexing) return
    const [owner, name] = repoParam.split('/', 2)
    setReindexing(true)
    try {
      const r = await Search.reindex(owner, name)
      setSemanticInfo((prev) => prev ? { ...prev, hint: `Reindex queued — currently ${r.current_indexed} files indexed` } : null)
    } catch (e) {
      setError(String(e))
    } finally {
      setReindexing(false)
    }
  }

  function toggleMode() {
    const next = new URLSearchParams(params)
    if (mode === 'semantic') {
      next.delete('mode')
    } else if (repoParam) {
      next.set('mode', 'semantic')
    }
    setParams(next)
  }

  return (
    <div className={viewStyles['section']}>
      <header className={viewStyles['header']}>
        <div className={viewStyles['content']}>
          <h1 className={viewStyles['heading']}>Search</h1>
          <p className={viewStyles['description']}>
            Results for <code className={viewStyles['code']}>{q}</code>
            {repoParam && <> in <Link to={`/${repoParam}`} className={viewStyles['link']}>{repoParam}</Link></>}
            {mode === 'keyword' && results && <> — {results.length} hit{results.length === 1 ? '' : 's'}</>}
            {mode === 'semantic' && semanticHits && <> — {semanticHits.length} hit{semanticHits.length === 1 ? '' : 's'}</>}
          </p>
        </div>
        {repoParam && (
          <div className="inline-controls">
            <Button variant="solid" size="small"
              onClick={toggleMode}
              className={`${viewStyles['action']} ` + (mode === 'semantic' ? 'btn-primary' : 'btn-secondary')}
              title="Semantic search uses embeddings: finds files by meaning, not just keyword match"
            >
              {mode === 'semantic' ? '✨ Semantic' : 'Switch to Semantic'}
            </Button>
            {mode === 'semantic' && (
              <Button variant="ghost" color="neutral" size="small"
                onClick={reindex}
                disabled={reindexing}
                className={viewStyles['action']}
                title="Re-embed files in this repo (background job)"
              >
                {reindexing ? 'Indexing…' : 'Reindex'}
              </Button>
            )}
          </div>
        )}
      </header>
      {error && <div className="validation-message">{error}</div>}

      {mode === 'semantic' && (
        <section className={viewStyles['section-2']}>
          {semanticInfo && (
            <div className="quiet-caption">
              {semanticInfo.indexed_count > 0
                ? <>Indexed: {semanticInfo.indexed_count} files{semanticInfo.model && <> · model: <span className={viewStyles['identifier']}>{semanticInfo.model}</span></>}</>
                : <>{semanticInfo.hint || 'No files indexed yet. Click Reindex to build the embedding index.'}</>}
            </div>
          )}
          {semanticHits === null ? (
            <div className="quiet-copy">Embedding query…</div>
          ) : semanticHits.length === 0 ? (
            <div className="supporting-copy">No semantically similar files found.</div>
          ) : (
            <div className={viewStyles['section-2']}>
              {semanticHits.map((h, i) => (
                <Link
                  key={i}
                  to={`/${repoParam}/blob/HEAD/${h.file}`}
                  className={`panel row-hover ${viewStyles['link-2']}`}
                >
                  <div className="split-header">
                    <span className={viewStyles['title']}>{h.file}</span>
                    <span className={viewStyles['caption']}>
                      score: {h.score.toFixed(3)}
                    </span>
                  </div>
                  <pre className={viewStyles['code-flow']}>
                    {h.snippet}
                  </pre>
                </Link>
              ))}
            </div>
          )}
        </section>
      )}

      {mode === 'keyword' && entities.length > 0 && (
        <section className={viewStyles['section-3']}>
          <h2 className={viewStyles['subheading']}>Repositories & users</h2>
          <Card padding="none" className="rows">
            {entities.map((h) => (
              <Link
                key={`${h.kind}-${h.id}`}
                to={h.kind === 'user' ? `/users/${h.name}` : `/${h.name}`}
                className={`row-hover ${viewStyles['link-3']}`}
              >
                <div className={viewStyles['row']}>
                  <span className={viewStyles['caption-muted']}>{h.kind}</span>
                  <span className={viewStyles['detail']}>{h.name}</span>
                </div>
                {h.description && <div className={viewStyles['detail-compact']}>{h.description}</div>}
              </Link>
            ))}
          </Card>
        </section>
      )}

      {mode === 'keyword' && (
        <>
        <h2 className={viewStyles['subheading']}>Code</h2>
        {results === null ? (
        <div className="quiet-copy">Searching…</div>
      ) : results.length === 0 ? (
        <div className="supporting-copy">No matches.</div>
      ) : (
        <div className={viewStyles['section-2']}>
          {results.map((h, i) => (
            <Link
              key={i}
              to={repositoryFilePage(h.owner, h.repo, 'blob', h.ref, h.path)}
              className={`panel row-hover ${viewStyles['link-2']}`}
            >
              <div className="inline-controls">
                <span className={viewStyles['detail']}>{h.owner}/{h.repo}</span>
                <span className="secondary-copy">·</span>
                <span className={viewStyles['title']}>{h.path}</span>
              </div>
              <pre
                className={viewStyles['code-compact']}
                dangerouslySetInnerHTML={{ __html: highlightSnippet(h.snippet) }}
              />
            </Link>
          ))}
        </div>
      )}
        </>
      )}
    </div>
  )
}

function highlightSnippet(s: string): string {
  // FTS5 snippet uses <<...>> for highlights; turn into <mark>.
  return escapeHTML(s)
    .replaceAll('&lt;&lt;', '<mark class="bg-amber-700/40 text-amber-200 rounded px-0.5">')
    .replaceAll('&gt;&gt;', '</mark>')
}

function escapeHTML(s: string): string {
  return s
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
}
