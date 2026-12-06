-- Migration 0022: AI-native enhancements.
--
-- Two new tables — both keyed by repo so the AI surface scales with repos,
-- not with users.
--
-- ## pipeline_diagnoses
--
-- When a CI job fails and FORGED_AI_AUTO_DIAGNOSE_FAILURES is set, the engine
-- runs the diagnosis model against the log tail and persists the result here.
-- The PR / pipeline UI can then surface the diagnosis as a sticky banner
-- without re-running the model on every page load.
--
-- ## code_embeddings
--
-- Semantic search needs vector representations of each indexed file. Each row
-- stores one file's embedding as a binary blob (float32 little-endian, dim
-- columns wide). This is the simplest sufficient design — no vector index, no
-- extension, just a cosine similarity scan in Go. Fine up to ~100k rows; past
-- that, the project will need a proper vector backend (pgvector / sqlite-vec /
-- a sidecar).

CREATE TABLE IF NOT EXISTS pipeline_diagnoses (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    pipeline_id  INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    -- Nullable because future diagnoses may run against the whole pipeline,
    -- not a single failing job (e.g. when 3 jobs failed together).
    job_id       INTEGER REFERENCES jobs(id) ON DELETE CASCADE,
    body         TEXT    NOT NULL,
    model        TEXT    NOT NULL DEFAULT '',
    created_at   TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pipeline_diagnoses_pipeline ON pipeline_diagnoses(pipeline_id, created_at);

CREATE TABLE IF NOT EXISTS code_embeddings (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- File path within the repo, relative to repo root.
    file_path   TEXT    NOT NULL,
    -- Commit SHA the embedding was computed against. Lets the indexer skip
    -- re-embedding files that haven't changed.
    sha256      TEXT    NOT NULL,
    -- Vector dimensionality (e.g. 1536 for OpenAI text-embedding-3-small).
    -- Stored per-row so we can mix models or upgrade without a migration.
    dim         INTEGER NOT NULL,
    -- Raw little-endian float32 bytes, length = dim * 4.
    vector      BLOB    NOT NULL,
    -- Snippet of file content used to compute the embedding. Capped at a
    -- few KB so the row is small. Returned with search results so the UI
    -- has a preview without a second roundtrip.
    snippet     TEXT    NOT NULL DEFAULT '',
    updated_at  TEXT    NOT NULL,
    UNIQUE (repo_id, file_path)
);
CREATE INDEX IF NOT EXISTS idx_code_embeddings_repo ON code_embeddings(repo_id);
