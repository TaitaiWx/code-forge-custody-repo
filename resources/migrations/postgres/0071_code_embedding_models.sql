ALTER TABLE code_embeddings ADD COLUMN model TEXT NOT NULL DEFAULT '';
CREATE INDEX idx_code_embeddings_model ON code_embeddings (repo_id, model, dim);
