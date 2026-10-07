package ai

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
)

// Direct UT for `ai.Provider`. We mock the OpenAI-compatible upstream
// with a httptest.Server so the real HTTP client path runs.

// mockOpenAI is a minimal httptest server. responses[path] is sent
// back as the body; status codes default to 200.
type mockOpenAI struct {
	srv         *httptest.Server
	chatBody    string // JSON to return for /chat/completions (non-stream)
	chatStream  []string
	embedVector []float32
	authHeader  string // captured from last request
	mu          sync.Mutex
}

func newMockOpenAI() *mockOpenAI {
	m := &mockOpenAI{}
	mux := http.NewServeMux()
	mux.HandleFunc("/chat/completions", m.chat)
	mux.HandleFunc("/embeddings", m.embed)
	m.srv = httptest.NewServer(mux)
	return m
}

func (m *mockOpenAI) URL() string { return m.srv.URL }
func (m *mockOpenAI) Close()      { m.srv.Close() }
func (m *mockOpenAI) AuthHeader() string {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.authHeader
}

func (m *mockOpenAI) chat(w http.ResponseWriter, r *http.Request) {
	m.mu.Lock()
	m.authHeader = r.Header.Get("Authorization")
	m.mu.Unlock()
	var req struct {
		Stream bool `json:"stream"`
	}
	body, _ := readBody(r)
	json.Unmarshal(body, &req)

	if req.Stream {
		w.Header().Set("Content-Type", "text/event-stream")
		w.WriteHeader(200)
		flush := func() {
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
		}
		chunks := m.chatStream
		if len(chunks) == 0 {
			chunks = []string{"hello", " ", "world"}
		}
		for _, c := range chunks {
			data := map[string]any{
				"choices": []any{
					map[string]any{"delta": map[string]any{"content": c}},
				},
			}
			raw, _ := json.Marshal(data)
			w.Write([]byte("data: " + string(raw) + "\n\n"))
			flush()
		}
		w.Write([]byte("data: [DONE]\n\n"))
		flush()
		return
	}

	// Non-stream JSON.
	w.Header().Set("Content-Type", "application/json")
	body2 := m.chatBody
	if body2 == "" {
		body2 = `{"choices":[{"message":{"role":"assistant","content":"hello world"}}]}`
	}
	w.Write([]byte(body2))
}

func (m *mockOpenAI) embed(w http.ResponseWriter, r *http.Request) {
	m.mu.Lock()
	m.authHeader = r.Header.Get("Authorization")
	m.mu.Unlock()
	var req embedRequest
	body, _ := readBody(r)
	json.Unmarshal(body, &req)
	v := m.embedVector
	if v == nil {
		v = []float32{0.1, 0.2, 0.3}
	}
	data := []map[string]any{}
	for i := range req.Input {
		data = append(data, map[string]any{"index": i, "embedding": v})
	}
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(map[string]any{"data": data})
}

func readBody(r *http.Request) ([]byte, error) {
	buf := make([]byte, 0, 1024)
	chunk := make([]byte, 256)
	for {
		n, err := r.Body.Read(chunk)
		if n > 0 {
			buf = append(buf, chunk[:n]...)
		}
		if err != nil {
			return buf, nil
		}
	}
}

// ---------------- Enabled / Model / EmbeddingModel ----------------

func TestEnabled_NilReceiver(t *testing.T) {
	var p *Provider
	if p.Enabled() {
		t.Error("nil Provider reported as Enabled")
	}
}

func TestEnabled_NoAPIKey(t *testing.T) {
	p := New(Config{})
	if p.Enabled() {
		t.Error("empty APIKey: Enabled true")
	}
}

func TestEnabled_WithAPIKey(t *testing.T) {
	p := New(Config{APIKey: "k"})
	if !p.Enabled() {
		t.Error("with APIKey: Enabled false")
	}
}

func TestModel_DefaultsToDeepseek(t *testing.T) {
	p := New(Config{APIKey: "k"})
	if p.Model() != "deepseek-chat" {
		t.Errorf("default model: got %q", p.Model())
	}
}

func TestModel_RespectsCustom(t *testing.T) {
	p := New(Config{APIKey: "k", Model: "gpt-4o"})
	if p.Model() != "gpt-4o" {
		t.Errorf("custom model: got %q", p.Model())
	}
}

func TestModel_NilReceiver(t *testing.T) {
	var p *Provider
	if m := p.Model(); m != "" {
		t.Errorf("nil model: got %q", m)
	}
}

func TestEmbeddingModel_DefaultsToOpenAISmall(t *testing.T) {
	p := New(Config{APIKey: "k"})
	if got := p.EmbeddingModel(); got != "text-embedding-3-small" {
		t.Errorf("default embedding: %q", got)
	}
}

func TestEmbeddingModel_RespectsCustom(t *testing.T) {
	p := New(Config{APIKey: "k", EmbeddingModel: "nomic-embed-text"})
	if got := p.EmbeddingModel(); got != "nomic-embed-text" {
		t.Errorf("custom embedding: %q", got)
	}
}

// ---------------- Chat ----------------

func TestChat_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	defer m.Close()
	p := New(Config{APIKey: "test-key", BaseURL: m.URL(), Model: "test-model"})
	got, err := p.Chat(context.Background(), []Message{{Role: "user", Content: "hi"}})
	if err != nil {
		t.Fatalf("Chat: %v", err)
	}
	if got != "hello world" {
		t.Errorf("response: %q", got)
	}
	// Auth header was sent.
	if m.AuthHeader() != "Bearer test-key" {
		t.Errorf("auth header: %q", m.AuthHeader())
	}
}

func TestChat_DisabledReturnsError(t *testing.T) {
	p := New(Config{}) // no API key
	_, err := p.Chat(context.Background(), []Message{{Role: "user", Content: "x"}})
	if err == nil {
		t.Error("Chat on disabled: no error")
	}
}

func TestChat_UpstreamErrorSurfaced(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(429)
		w.Write([]byte(`{"error":{"message":"rate limited","type":"rate_limit"}}`))
	}))
	defer srv.Close()
	p := New(Config{APIKey: "k", BaseURL: srv.URL})
	_, err := p.Chat(context.Background(), []Message{{Role: "user", Content: "x"}})
	if err == nil {
		t.Error("upstream 429: no error")
	}
}

func TestChat_NetworkErrorSurfaced(t *testing.T) {
	// Server URL that doesn't accept connections.
	p := New(Config{APIKey: "k", BaseURL: "http://127.0.0.1:1"})
	_, err := p.Chat(context.Background(), []Message{{Role: "user", Content: "x"}})
	if err == nil {
		t.Error("unreachable upstream: no error")
	}
}

// ---------------- ChatStream ----------------

func TestChatStream_DeliversChunks(t *testing.T) {
	m := newMockOpenAI()
	m.chatStream = []string{"foo", "bar", "baz"}
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})

	var got []string
	err := p.ChatStream(context.Background(), []Message{{Role: "user", Content: "x"}},
		func(chunk string) { got = append(got, chunk) })
	if err != nil {
		t.Fatalf("ChatStream: %v", err)
	}
	// Reassembled stream should equal the concatenation.
	if strings.Join(got, "") != "foobarbaz" {
		t.Errorf("stream content: %v", got)
	}
}

func TestChatStream_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	err := p.ChatStream(context.Background(), nil, func(string) {})
	if err == nil {
		t.Error("stream on disabled: no error")
	}
}

// ---------------- Embed ----------------

func TestEmbed_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})

	vecs, err := p.Embed(context.Background(), []string{"foo", "bar"})
	if err != nil {
		t.Fatalf("Embed: %v", err)
	}
	if len(vecs) != 2 {
		t.Errorf("returned %d vectors", len(vecs))
	}
	if len(vecs[0]) != 3 {
		t.Errorf("vector dim: %d", len(vecs[0]))
	}
}

func TestEmbed_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	_, err := p.Embed(context.Background(), []string{"x"})
	if err == nil {
		t.Error("Embed on disabled: no error")
	}
}

func TestEmbed_EmptyInputReturnsNil(t *testing.T) {
	p := New(Config{APIKey: "k"})
	v, err := p.Embed(context.Background(), nil)
	if err != nil {
		t.Errorf("empty input: %v", err)
	}
	if v != nil {
		t.Errorf("expected nil, got %v", v)
	}
}

func TestEmbed_UpstreamErrorSurfaced(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(500)
		w.Write([]byte("internal error"))
	}))
	defer srv.Close()
	p := New(Config{APIKey: "k", BaseURL: srv.URL})
	_, err := p.Embed(context.Background(), []string{"x"})
	if err == nil {
		t.Error("upstream 500: no error")
	}
}
