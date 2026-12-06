package store

import (
	"context"
	"testing"
)

// Embeddings are byte-stable across encode/decode: store as little-endian
// float32 blob; SearchSimilar reads it back and computes cosine similarity.
// These tests verify the round-trip plus the ranking semantics.

func TestEmbeddings_RoundTripAndSearch(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	// Three "files" with synthetic 4-dim vectors in distinct directions.
	for path, vec := range map[string][]float32{
		"a.go": {1, 0, 0, 0},
		"b.go": {0, 1, 0, 0},
		"c.go": {0.7, 0.7, 0, 0}, // roughly between a and b
	} {
		if err := st.UpsertEmbedding(ctx, CodeEmbedding{
			RepoID: repoID, FilePath: path, SHA256: "sha-" + path,
			Dim: len(vec), Vector: vec, Snippet: "// " + path,
		}); err != nil {
			t.Fatalf("UpsertEmbedding(%s): %v", path, err)
		}
	}

	// Query along axis a.go → ranking should be a > c > b.
	hits, err := st.SearchSimilar(ctx, repoID, []float32{1, 0, 0, 0}, 3)
	if err != nil {
		t.Fatalf("SearchSimilar: %v", err)
	}
	if len(hits) != 3 {
		t.Fatalf("expected 3 hits, got %d", len(hits))
	}
	if hits[0].FilePath != "a.go" {
		t.Errorf("top hit = %q, want a.go", hits[0].FilePath)
	}
	if hits[1].FilePath != "c.go" {
		t.Errorf("second hit = %q, want c.go (the diagonal)", hits[1].FilePath)
	}
	if hits[2].FilePath != "b.go" {
		t.Errorf("third hit = %q, want b.go", hits[2].FilePath)
	}
	if hits[0].Score < hits[1].Score {
		t.Errorf("scores not monotone: %v %v", hits[0].Score, hits[1].Score)
	}
}

func TestEmbeddings_UpsertReplacesExisting(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	v1 := []float32{1, 0, 0, 0}
	v2 := []float32{0, 1, 0, 0}
	for _, v := range [][]float32{v1, v2} {
		if err := st.UpsertEmbedding(ctx, CodeEmbedding{
			RepoID: repoID, FilePath: "x.go", SHA256: "s1",
			Dim: len(v), Vector: v,
		}); err != nil {
			t.Fatalf("upsert: %v", err)
		}
	}
	n, _ := st.CountEmbeddings(ctx, repoID)
	if n != 1 {
		t.Errorf("count after two upserts of same path = %d, want 1 (replaced, not duplicated)", n)
	}
	// Search direction "v2" should match (because the second upsert won).
	hits, _ := st.SearchSimilar(ctx, repoID, v2, 1)
	if len(hits) != 1 || hits[0].Score < 0.99 {
		t.Errorf("upsert did not replace vector: %+v", hits)
	}
}

func TestEmbeddings_SkipsDifferentDim(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	_ = st.UpsertEmbedding(ctx, CodeEmbedding{
		RepoID: repoID, FilePath: "old.go", SHA256: "s", Dim: 3, Vector: []float32{1, 2, 3},
	})
	_ = st.UpsertEmbedding(ctx, CodeEmbedding{
		RepoID: repoID, FilePath: "new.go", SHA256: "s", Dim: 4, Vector: []float32{1, 2, 3, 4},
	})
	// Query is dim=4; the dim=3 row must be skipped silently — different
	// embedding model, can't be compared.
	hits, _ := st.SearchSimilar(ctx, repoID, []float32{1, 2, 3, 4}, 10)
	if len(hits) != 1 || hits[0].FilePath != "new.go" {
		t.Errorf("dim mismatch should be skipped, got %+v", hits)
	}
}

func TestPipelineDiagnoses_AddAndList(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	// pipelines / jobs schema requires a parent pipeline row; insert by hand
	// because the public helper requires more context than this test needs.
	pid, err := insertID(ctx, st.DB(),
		`INSERT INTO pipelines (repo_id, ref, commit_sha, status, trigger, created_at)
		 VALUES (?, 'refs/heads/main', 'abc123', 'failure', 'push', ?)`,
		repoID, nowUTC())
	if err != nil {
		t.Fatalf("seed pipeline: %v", err)
	}

	d, err := st.AddPipelineDiagnosis(ctx, pid, nil, "Looks like the docker image was missing.", "deepseek-chat")
	if err != nil {
		t.Fatalf("AddPipelineDiagnosis: %v", err)
	}
	if d.ID == 0 {
		t.Error("expected non-zero id")
	}

	list, _ := st.ListPipelineDiagnoses(ctx, pid)
	if len(list) != 1 || list[0].Body != "Looks like the docker image was missing." {
		t.Errorf("ListPipelineDiagnoses = %+v", list)
	}

	// A second diagnosis lands as the newest (sort: created_at DESC). The
	// store writes RFC3339Nano so distinct calls have distinct timestamps,
	// and the secondary sort by id breaks any rare same-nanosecond ties.
	_, _ = st.AddPipelineDiagnosis(ctx, pid, nil, "second pass", "deepseek-chat")
	list, _ = st.ListPipelineDiagnoses(ctx, pid)
	if len(list) != 2 {
		t.Fatalf("expected 2 diagnoses, got %d", len(list))
	}
	if list[0].Body != "second pass" {
		t.Errorf("newest should be \"second pass\", got %q", list[0].Body)
	}
}
