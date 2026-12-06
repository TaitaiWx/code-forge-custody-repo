import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Search, SiteSearch, type EntityHit, type SearchHit } from '../api'
import { repositoryFilePage } from '../repoPaths'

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
    <div className="space-y-5">
      <header className="flex flex-wrap items-end gap-3">
        <div className="flex-1">
          <h1 className="text-lg font-semibold">Search</h1>
          <p className="text-sm text-fg-muted mt-1">
            Results for <code className="font-mono bg-bg-hover px-1.5 py-0.5 rounded text-fg">{q}</code>
            {repoParam && <> in <Link to={`/${repoParam}`} className="text-accent">{repoParam}</Link></>}
            {mode === 'keyword' && results && <> — {results.length} hit{results.length === 1 ? '' : 's'}</>}
            {mode === 'semantic' && semanticHits && <> — {semanticHits.length} hit{semanticHits.length === 1 ? '' : 's'}</>}
          </p>
        </div>
        {repoParam && (
          <div className="flex items-center gap-2">
            <button
              onClick={toggleMode}
              className={'text-xs ' + (mode === 'semantic' ? 'btn-primary' : 'btn-secondary')}
              title="Semantic search uses embeddings: finds files by meaning, not just keyword match"
            >
              {mode === 'semantic' ? '✨ Semantic' : 'Switch to Semantic'}
            </button>
            {mode === 'semantic' && (
              <button
                onClick={reindex}
                disabled={reindexing}
                className="btn-ghost text-xs"
                title="Re-embed files in this repo (background job)"
              >
                {reindexing ? 'Indexing…' : 'Reindex'}
              </button>
            )}
          </div>
        )}
      </header>
      {error && <div className="text-sm text-red-400">{error}</div>}

      {mode === 'semantic' && (
        <section className="space-y-3">
          {semanticInfo && (
            <div className="text-xs text-fg-subtle">
              {semanticInfo.indexed_count > 0
                ? <>Indexed: {semanticInfo.indexed_count} files{semanticInfo.model && <> · model: <span className="font-mono">{semanticInfo.model}</span></>}</>
                : <>{semanticInfo.hint || 'No files indexed yet. Click Reindex to build the embedding index.'}</>}
            </div>
          )}
          {semanticHits === null ? (
            <div className="text-sm text-fg-subtle">Embedding query…</div>
          ) : semanticHits.length === 0 ? (
            <div className="text-sm text-fg-muted">No semantically similar files found.</div>
          ) : (
            <div className="space-y-3">
              {semanticHits.map((h, i) => (
                <Link
                  key={i}
                  to={`/${repoParam}/blob/HEAD/${h.file}`}
                  className="block panel p-4 row-hover"
                >
                  <div className="flex items-center justify-between">
                    <span className="font-mono text-sm text-accent truncate">{h.file}</span>
                    <span className="text-[10px] text-fg-subtle uppercase tracking-wider">
                      score: {h.score.toFixed(3)}
                    </span>
                  </div>
                  <pre className="mt-2 text-xs text-fg-muted whitespace-pre-wrap font-mono line-clamp-6">
                    {h.snippet}
                  </pre>
                </Link>
              ))}
            </div>
          )}
        </section>
      )}

      {mode === 'keyword' && entities.length > 0 && (
        <section className="space-y-2">
          <h2 className="text-sm font-medium text-fg-muted uppercase tracking-wider">Repositories & users</h2>
          <div className="panel rows">
            {entities.map((h) => (
              <Link
                key={`${h.kind}-${h.id}`}
                to={h.kind === 'user' ? `/users/${h.name}` : `/${h.name}`}
                className="block p-3 row-hover"
              >
                <div className="flex items-baseline gap-2">
                  <span className="text-[10px] uppercase tracking-wider text-fg-subtle border border-line rounded px-1.5 py-0.5">{h.kind}</span>
                  <span className="font-medium text-fg">{h.name}</span>
                </div>
                {h.description && <div className="text-xs text-fg-muted mt-1">{h.description}</div>}
              </Link>
            ))}
          </div>
        </section>
      )}

      {mode === 'keyword' && (
        <>
        <h2 className="text-sm font-medium text-fg-muted uppercase tracking-wider">Code</h2>
        {results === null ? (
        <div className="text-sm text-fg-subtle">Searching…</div>
      ) : results.length === 0 ? (
        <div className="text-sm text-fg-muted">No matches.</div>
      ) : (
        <div className="space-y-3">
          {results.map((h, i) => (
            <Link
              key={i}
              to={repositoryFilePage(h.owner, h.repo, 'blob', h.ref, h.path)}
              className="block panel p-4 row-hover"
            >
              <div className="flex items-center gap-2">
                <span className="text-fg font-medium">{h.owner}/{h.repo}</span>
                <span className="text-fg-subtle">·</span>
                <span className="font-mono text-sm text-accent truncate">{h.path}</span>
              </div>
              <pre
                className="mt-2 text-xs text-fg-muted whitespace-pre-wrap font-mono"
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
