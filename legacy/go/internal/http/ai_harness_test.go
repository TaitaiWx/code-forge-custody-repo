package http

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/events"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// mockOpenAIServer is a httptest.Server that pretends to be an
// OpenAI-compatible chat/completions endpoint. It returns a fixed
// response so AI handler tests can drive the full code path through
// the real `ai.Provider` HTTP client.
type mockOpenAIServer struct {
	srv      *httptest.Server
	response string
}

func newMockOpenAIServer(response string) *mockOpenAIServer {
	m := &mockOpenAIServer{response: response}
	mux := http.NewServeMux()
	mux.HandleFunc("/chat/completions", m.handleChat)
	mux.HandleFunc("/embeddings", m.handleEmbed)
	m.srv = httptest.NewServer(mux)
	return m
}

func (m *mockOpenAIServer) URL() string { return m.srv.URL }
func (m *mockOpenAIServer) Close()      { m.srv.Close() }

// handleChat returns either a JSON completion or a fake SSE stream
// depending on `stream` field in the request.
func (m *mockOpenAIServer) handleChat(w http.ResponseWriter, r *http.Request) {
	var body struct {
		Stream bool `json:"stream"`
	}
	_ = json.NewDecoder(r.Body).Decode(&body)
	if body.Stream {
		// Send a tiny SSE stream that yields one chunk + done.
		w.Header().Set("Content-Type", "text/event-stream")
		w.WriteHeader(200)
		flush := func() {
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
		}
		chunk := map[string]any{
			"choices": []any{
				map[string]any{
					"delta": map[string]any{"content": m.response},
				},
			},
		}
		raw, _ := json.Marshal(chunk)
		w.Write([]byte("data: " + string(raw) + "\n\n"))
		flush()
		w.Write([]byte("data: [DONE]\n\n"))
		flush()
		return
	}
	// Non-stream JSON.
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(map[string]any{
		"choices": []any{
			map[string]any{
				"message": map[string]any{
					"role":    "assistant",
					"content": m.response,
				},
			},
		},
	})
}

func (m *mockOpenAIServer) handleEmbed(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(map[string]any{
		"data": []any{
			map[string]any{"embedding": []float32{0.1, 0.2, 0.3}},
		},
	})
}

// newTestHarnessWithAI: harness + a mockOpenAIServer + a configured
// `ai.Provider` pointing at the mock. The mock returns the supplied
// `mockResponse` for all chat completions.
type aiHarness struct {
	*testHarness
	aiMock *mockOpenAIServer
}

func newTestHarnessWithAI(t *testing.T, mockResponse string) *aiHarness {
	t.Helper()
	mock := newMockOpenAIServer(mockResponse)
	t.Cleanup(mock.Close)

	dir := t.TempDir()
	dbPath := filepath.Join(dir, "test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("store: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}

	authSvc := auth.New(st)
	em := events.New(st)
	fg := newHarnessFakeGit()
	ciEngine := ci.New(ci.Deps{
		Store: st, Git: fg, WorkDir: filepath.Join(dir, "ci-work"), Workers: 1,
	})

	// Real ai.Provider pointing at the mock. APIKey is set so
	// `Enabled()` returns true; the BaseURL is the mock server.
	aiProv := ai.New(ai.Config{
		BaseURL: mock.URL(),
		APIKey:  "mock-key-for-tests",
		Model:   "mock-model",
	})

	h := NewHandler(Deps{
		Store:          st,
		Auth:           authSvc,
		ReposDir:       filepath.Join(dir, "repos"),
		Events:         em,
		CI:             ciEngine,
		AI:             aiProv,
		ArtifactsDir:   filepath.Join(dir, "artifacts"),
		AssetsDir:      filepath.Join(dir, "assets"),
		SecretKey:      []byte("test-secret-key-32-bytes-padding!"),
		RateLimitRPS:   1000,
		RateLimitBurst: 10000,
		DataDir:        dir,
		DBPath:         filepath.Join(dir, "test.db"),
		BackupsDir:     filepath.Join(dir, "backups"),
		HTTPAddr:       "127.0.0.1:0",
	})
	srv := httptest.NewServer(h)

	th := &testHarness{
		t:       t,
		h:       h,
		srv:     srv,
		store:   st,
		auth:    authSvc,
		ci:      ciEngine,
		fakeGit: fg,
	}
	t.Cleanup(func() {
		srv.Close()
		st.Close()
	})
	return &aiHarness{testHarness: th, aiMock: mock}
}
