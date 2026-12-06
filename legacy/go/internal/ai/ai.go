// Package ai is the LLM-powered helper service. CLAUDE.md §6.2 and §6.3:
// runs in its own logical boundary (this package only depends on stdlib +
// internal/git for diff text; no other forged internals), speaks OpenAI-compat
// chat completions, and is disabled by default — set FORGED_AI_API_KEY to enable.
//
// Default provider is DeepSeek (https://api.deepseek.com/v1, openai-compat).
// FORGED_AI_BASE_URL overrides; FORGED_AI_MODEL picks the model. The same
// process binary speaks the API; later it can be split out.
package ai

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
)

type Config struct {
	BaseURL string // e.g. https://api.deepseek.com/v1
	APIKey  string
	Model   string // e.g. deepseek-chat (chat completions)
	// Optional embedding model. Defaults to text-embedding-3-small when empty.
	// Most OpenAI-compatible providers also expose /embeddings with this model
	// name; for providers that don't (some self-hosted llama.cpp setups),
	// override this from main.go via FORGED_AI_EMBEDDING_MODEL.
	EmbeddingModel string
	Timeout        time.Duration
}

type Provider struct {
	cfg  Config
	http *http.Client
}

// New returns a Provider, or nil if no API key is configured (callers should
// check Provider.Enabled() and gracefully degrade).
func New(cfg Config) *Provider {
	if cfg.BaseURL == "" {
		cfg.BaseURL = "https://api.deepseek.com/v1"
	}
	if cfg.Model == "" {
		cfg.Model = "deepseek-chat"
	}
	if cfg.Timeout == 0 {
		cfg.Timeout = 60 * time.Second
	}
	return &Provider{cfg: cfg, http: &http.Client{Timeout: cfg.Timeout}}
}

func (p *Provider) Enabled() bool { return p != nil && p.cfg.APIKey != "" }

func (p *Provider) Model() string {
	if p == nil {
		return ""
	}
	return p.cfg.Model
}

// EmbeddingModel is the model name passed to /embeddings. Defaults to a
// well-known OpenAI-compatible model name; can be overridden via the
// FORGED_AI_EMBEDDING_MODEL env var (read in main.go and applied here).
func (p *Provider) EmbeddingModel() string {
	if p == nil {
		return ""
	}
	if p.cfg.EmbeddingModel != "" {
		return p.cfg.EmbeddingModel
	}
	return "text-embedding-3-small"
}

type embedRequest struct {
	Model string   `json:"model"`
	Input []string `json:"input"`
}

type embedResponse struct {
	Data []struct {
		Embedding []float32 `json:"embedding"`
		Index     int       `json:"index"`
	} `json:"data"`
	Model string `json:"model"`
	Usage struct {
		PromptTokens int `json:"prompt_tokens"`
		TotalTokens  int `json:"total_tokens"`
	} `json:"usage"`
}

// Embed asks the provider for vector embeddings of each input string. The
// response slice is parallel to inputs (i-th result is for inputs[i]); the
// caller can assume that ordering even though the upstream API technically
// returns an Index field, because we sort by Index here.
//
// Returns (nil, error) when the provider isn't enabled — callers should
// check Enabled() first to avoid burning a roundtrip on the "no key" path.
func (p *Provider) Embed(ctx context.Context, inputs []string) ([][]float32, error) {
	if !p.Enabled() {
		return nil, errors.New("ai disabled (no API key configured)")
	}
	if len(inputs) == 0 {
		return nil, nil
	}
	body, err := json.Marshal(embedRequest{Model: p.EmbeddingModel(), Input: inputs})
	if err != nil {
		return nil, fmt.Errorf("marshal: %w", err)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, p.cfg.BaseURL+"/embeddings", bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+p.cfg.APIKey)
	req.Header.Set("Content-Type", "application/json")

	resp, err := p.http.Do(req)
	if err != nil {
		return nil, fmt.Errorf("post: %w", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 300 {
		b, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		return nil, fmt.Errorf("embed http %d: %s", resp.StatusCode, strings.TrimSpace(string(b)))
	}
	var out embedResponse
	if err := json.NewDecoder(resp.Body).Decode(&out); err != nil {
		return nil, fmt.Errorf("decode: %w", err)
	}
	// Re-order by Index — the API guarantees one row per input but does not
	// guarantee order. (DeepSeek + OpenAI both DO return in order today, but
	// being defensive is cheap.)
	result := make([][]float32, len(inputs))
	for _, d := range out.Data {
		if d.Index < 0 || d.Index >= len(result) {
			continue
		}
		result[d.Index] = d.Embedding
	}
	for i, v := range result {
		if v == nil {
			return nil, fmt.Errorf("embed response missing index %d", i)
		}
	}
	return result, nil
}

// Message is one chat turn.
type Message struct {
	Role    string `json:"role"` // "system" | "user" | "assistant"
	Content string `json:"content"`
}

type chatRequest struct {
	Model       string    `json:"model"`
	Messages    []Message `json:"messages"`
	Temperature float64   `json:"temperature,omitempty"`
	MaxTokens   int       `json:"max_tokens,omitempty"`
	Stream      bool      `json:"stream,omitempty"`
}

type chatResponse struct {
	Choices []struct {
		Message Message `json:"message"`
	} `json:"choices"`
	Usage struct {
		PromptTokens     int `json:"prompt_tokens"`
		CompletionTokens int `json:"completion_tokens"`
	} `json:"usage"`
	Error *struct {
		Message string `json:"message"`
		Type    string `json:"type"`
	} `json:"error,omitempty"`
}

// Chat sends messages and returns the assistant's reply text.
func (p *Provider) Chat(ctx context.Context, msgs []Message, opts ...func(*chatRequest)) (string, error) {
	if !p.Enabled() {
		return "", ErrDisabled
	}
	req := chatRequest{Model: p.cfg.Model, Messages: msgs, Temperature: 0.2, MaxTokens: 2048}
	for _, opt := range opts {
		opt(&req)
	}
	body, err := json.Marshal(req)
	if err != nil {
		return "", err
	}
	httpReq, err := http.NewRequestWithContext(ctx, "POST",
		strings.TrimRight(p.cfg.BaseURL, "/")+"/chat/completions", bytes.NewReader(body))
	if err != nil {
		return "", err
	}
	httpReq.Header.Set("Content-Type", "application/json")
	httpReq.Header.Set("Authorization", "Bearer "+p.cfg.APIKey)

	resp, err := p.http.Do(httpReq)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	respBody, _ := io.ReadAll(resp.Body)
	var cr chatResponse
	if err := json.Unmarshal(respBody, &cr); err != nil {
		return "", fmt.Errorf("decode (%d): %w body=%s", resp.StatusCode, err, truncate(string(respBody), 200))
	}
	if cr.Error != nil {
		return "", fmt.Errorf("ai: %s", cr.Error.Message)
	}
	if resp.StatusCode >= 400 {
		return "", fmt.Errorf("ai: HTTP %d body=%s", resp.StatusCode, truncate(string(respBody), 200))
	}
	if len(cr.Choices) == 0 {
		return "", fmt.Errorf("ai: no choices in response")
	}
	return cr.Choices[0].Message.Content, nil
}

var ErrDisabled = errors.New("ai: not configured (set FORGED_AI_API_KEY)")

// ChatStream sends `msgs` and invokes onChunk(delta) for every text delta the
// upstream returns. Returns when the stream ends or the context is canceled.
// Errors from the upstream are returned; partial results before the error are
// still passed to onChunk so the UI can show what arrived.
func (p *Provider) ChatStream(ctx context.Context, msgs []Message, onChunk func(string)) error {
	if !p.Enabled() {
		return ErrDisabled
	}
	req := chatRequest{Model: p.cfg.Model, Messages: msgs, Temperature: 0.2, MaxTokens: 2048, Stream: true}
	body, err := json.Marshal(req)
	if err != nil {
		return err
	}
	httpReq, err := http.NewRequestWithContext(ctx, "POST",
		strings.TrimRight(p.cfg.BaseURL, "/")+"/chat/completions", bytes.NewReader(body))
	if err != nil {
		return err
	}
	httpReq.Header.Set("Content-Type", "application/json")
	httpReq.Header.Set("Authorization", "Bearer "+p.cfg.APIKey)
	httpReq.Header.Set("Accept", "text/event-stream")

	// Override the client timeout for streaming — we want to allow long
	// responses. Use a per-request client with no timeout; ctx still bounds it.
	streamClient := &http.Client{}
	resp, err := streamClient.Do(httpReq)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		raw, _ := io.ReadAll(resp.Body)
		return fmt.Errorf("ai: HTTP %d body=%s", resp.StatusCode, truncate(string(raw), 200))
	}

	type sseDelta struct {
		Choices []struct {
			Delta struct {
				Content string `json:"content"`
			} `json:"delta"`
			FinishReason *string `json:"finish_reason"`
		} `json:"choices"`
	}

	scanner := bufio.NewScanner(resp.Body)
	scanner.Buffer(make([]byte, 0, 64*1024), 1<<20)
	for scanner.Scan() {
		line := scanner.Text()
		if !strings.HasPrefix(line, "data:") {
			continue
		}
		payload := strings.TrimSpace(strings.TrimPrefix(line, "data:"))
		if payload == "" || payload == "[DONE]" {
			if payload == "[DONE]" {
				return nil
			}
			continue
		}
		var d sseDelta
		if err := json.Unmarshal([]byte(payload), &d); err != nil {
			continue // tolerate partial frames
		}
		for _, ch := range d.Choices {
			if ch.Delta.Content != "" {
				onChunk(ch.Delta.Content)
			}
		}
	}
	return scanner.Err()
}

func truncate(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}
