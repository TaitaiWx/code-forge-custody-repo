package store

import (
	"context"
	"encoding/binary"
	"fmt"
	"math"
	"sort"
	"time"
)

// CodeEmbedding is one indexed file's vector.
type CodeEmbedding struct {
	ID        int64
	RepoID    int64
	FilePath  string
	SHA256    string
	Dim       int
	Vector    []float32 // decoded from the BLOB
	Snippet   string
	UpdatedAt time.Time
}

// UpsertEmbedding writes or replaces the embedding row for (repo_id, file_path).
// The vector is serialized as little-endian float32 — same format every
// embedding client emits and what a follow-up vector backend (pgvector,
// sqlite-vec) would natively read.
func (s *Store) UpsertEmbedding(ctx context.Context, e CodeEmbedding) error {
	if e.RepoID == 0 || e.FilePath == "" {
		return fmt.Errorf("repo_id and file_path required")
	}
	if len(e.Vector) == 0 {
		return fmt.Errorf("vector empty")
	}
	if e.Dim == 0 {
		e.Dim = len(e.Vector)
	}
	if e.Dim != len(e.Vector) {
		return fmt.Errorf("dim=%d but len(vector)=%d", e.Dim, len(e.Vector))
	}

	blob := encodeFloat32(e.Vector)
	now := nowUTC()
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO code_embeddings (repo_id, file_path, sha256, dim, vector, snippet, updated_at)
		 VALUES (?, ?, ?, ?, ?, ?, ?)
		 ON CONFLICT (repo_id, file_path) DO UPDATE SET
		   sha256     = excluded.sha256,
		   dim        = excluded.dim,
		   vector     = excluded.vector,
		   model      = '',
		   snippet    = excluded.snippet,
		   updated_at = excluded.updated_at`,
		e.RepoID, e.FilePath, e.SHA256, e.Dim, blob, e.Snippet, now)
	return err
}

// SearchSimilar scans every row for the repo and returns the top-K rows by
// cosine similarity to query. K is capped at 100 to keep response sizes sane.
//
// This is a brute-force scan: O(N rows * dim) per query. Fine for up to ~50k
// files; past that, swap to a vector-aware backend. Documented in
// migrations/0022_ai_native.sql.
func (s *Store) SearchSimilar(ctx context.Context, repoID int64, query []float32, k int) ([]EmbeddingHit, error) {
	if k <= 0 {
		k = 10
	}
	if k > 100 {
		k = 100
	}
	queryNorm := l2norm(query)
	if queryNorm == 0 {
		return nil, fmt.Errorf("query vector is zero")
	}

	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, file_path, sha256, dim, vector, snippet FROM code_embeddings WHERE repo_id = ?`,
		repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var hits []EmbeddingHit
	for rows.Next() {
		var (
			id      int64
			path    string
			sha     string
			dim     int
			blob    []byte
			snippet string
		)
		if err := rows.Scan(&id, &path, &sha, &dim, &blob, &snippet); err != nil {
			return nil, err
		}
		if dim != len(query) {
			// Skip rows from a different model — they aren't comparable.
			// Background re-indexing should reconcile dims over time.
			continue
		}
		vec, err := decodeFloat32(blob, dim)
		if err != nil {
			continue
		}
		score := cosine(query, vec, queryNorm, l2norm(vec))
		hits = append(hits, EmbeddingHit{
			ID: id, FilePath: path, SHA256: sha, Score: score, Snippet: snippet,
		})
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	sort.Slice(hits, func(i, j int) bool { return hits[i].Score > hits[j].Score })
	if len(hits) > k {
		hits = hits[:k]
	}
	return hits, nil
}

// CountEmbeddings returns how many file rows the repo has indexed. Useful for
// admin UI ("X files indexed out of Y total").
func (s *Store) CountEmbeddings(ctx context.Context, repoID int64) (int, error) {
	var n int
	err := s.readDB().QueryRowContext(ctx,
		`SELECT COUNT(*) FROM code_embeddings WHERE repo_id = ?`, repoID).Scan(&n)
	return n, err
}

// EmbeddingHit is one search result.
type EmbeddingHit struct {
	ID       int64
	FilePath string
	SHA256   string
	Score    float64
	Snippet  string
}

// --- helpers ----------------------------------------------------------------

func encodeFloat32(v []float32) []byte {
	out := make([]byte, len(v)*4)
	for i, f := range v {
		binary.LittleEndian.PutUint32(out[i*4:], math.Float32bits(f))
	}
	return out
}

func decodeFloat32(b []byte, dim int) ([]float32, error) {
	if len(b) != dim*4 {
		return nil, fmt.Errorf("blob has %d bytes, expected %d", len(b), dim*4)
	}
	out := make([]float32, dim)
	for i := 0; i < dim; i++ {
		out[i] = math.Float32frombits(binary.LittleEndian.Uint32(b[i*4:]))
	}
	return out, nil
}

func l2norm(v []float32) float64 {
	var s float64
	for _, f := range v {
		s += float64(f) * float64(f)
	}
	return math.Sqrt(s)
}

func cosine(a, b []float32, na, nb float64) float64 {
	if na == 0 || nb == 0 {
		return 0
	}
	var dot float64
	for i := range a {
		dot += float64(a[i]) * float64(b[i])
	}
	return dot / (na * nb)
}
