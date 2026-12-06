// Package argocd reads deployment state from an operator-configured Argo CD
// server and submits approved, revision-pinned syncs for mapped applications.
package argocd

import (
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"slices"
	"strings"
	"time"
)

type Binding struct {
	RepositoryID int64  `json:"repository_id"`
	Repository   string `json:"repository"`
	Environment  string `json:"environment"`
	Project      string `json:"project"`
	Namespace    string `json:"namespace"`
	Application  string `json:"application"`
	AllowSync    bool   `json:"allow_sync"`
}

type bindingKey struct {
	repositoryID            int64
	repository, environment string
}

type Provider struct {
	base     *url.URL
	token    string
	client   *http.Client
	bindings map[bindingKey]Binding
}

func NewFromEnv() (*Provider, error) {
	endpoint := strings.TrimSpace(os.Getenv("FORGED_ARGOCD_URL"))
	token := strings.TrimSpace(os.Getenv("FORGED_ARGOCD_TOKEN"))
	file := strings.TrimSpace(os.Getenv("FORGED_ARGOCD_BINDINGS"))
	if endpoint == "" && token == "" && file == "" {
		return nil, nil
	}
	if endpoint == "" || token == "" || file == "" {
		return nil, errors.New("FORGED_ARGOCD_URL, FORGED_ARGOCD_TOKEN, and FORGED_ARGOCD_BINDINGS must be configured together")
	}
	f, err := os.Open(file)
	if err != nil {
		return nil, fmt.Errorf("open Argo CD bindings: %w", err)
	}
	defer f.Close()
	decoder := json.NewDecoder(io.LimitReader(f, 1<<20))
	decoder.DisallowUnknownFields()
	var bindings []Binding
	if err := decoder.Decode(&bindings); err != nil {
		return nil, fmt.Errorf("decode Argo CD bindings: %w", err)
	}
	if err := decoder.Decode(new(json.RawMessage)); err != io.EOF {
		return nil, errors.New("Argo CD bindings must contain a single JSON array")
	}
	return New(endpoint, token, bindings)
}

var k8sName = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$`)

func New(endpoint, token string, bindings []Binding) (*Provider, error) {
	u, err := url.Parse(endpoint)
	if err != nil || u.Hostname() == "" || u.User != nil || u.RawQuery != "" || u.Fragment != "" {
		return nil, errors.New("invalid Argo CD server URL")
	}
	ip := net.ParseIP(u.Hostname())
	loopback := u.Hostname() == "localhost" || ip != nil && ip.IsLoopback()
	if u.Scheme != "https" && !(u.Scheme == "http" && loopback) {
		return nil, errors.New("Argo CD server must use HTTPS")
	}
	if token == "" || strings.ContainsAny(token, "\r\n") || len(bindings) == 0 {
		return nil, errors.New("Argo CD needs a token and at least one binding")
	}
	p := &Provider{
		base:  u,
		token: token,
		client: &http.Client{
			Timeout: 8 * time.Second,
			CheckRedirect: func(*http.Request, []*http.Request) error {
				return http.ErrUseLastResponse
			},
		},
		bindings: make(map[bindingKey]Binding, len(bindings)),
	}
	for i, binding := range bindings {
		parts := strings.Split(binding.Repository, "/")
		if binding.RepositoryID <= 0 || len(parts) < 2 || slices.Contains(parts, "") ||
			binding.Environment == "" || binding.Environment != strings.TrimSpace(binding.Environment) {
			return nil, fmt.Errorf("Argo CD binding %d needs a repository and environment", i+1)
		}
		for _, slug := range []string{binding.Project, binding.Namespace, binding.Application} {
			if len(slug) > 253 || !k8sName.MatchString(slug) {
				return nil, fmt.Errorf("Argo CD binding %d needs a valid project, namespace, and application", i+1)
			}
		}
		binding.Repository = strings.ToLower(binding.Repository)
		key := bindingKey{binding.RepositoryID, binding.Repository, binding.Environment}
		if _, exists := p.bindings[key]; exists {
			return nil, fmt.Errorf("duplicate Argo CD binding for %s and environment %q", binding.Repository, binding.Environment)
		}
		p.bindings[key] = binding
	}
	return p, nil
}

func (p *Provider) Binding(repoID int64, owner, name, environment string) (Binding, bool) {
	if p == nil {
		return Binding{}, false
	}
	binding, ok := p.bindings[bindingKey{repoID, strings.ToLower(owner + "/" + name), environment}]
	return binding, ok
}

func IsRevision(revision string) bool {
	if len(revision) != 40 {
		return false
	}
	_, err := hex.DecodeString(revision)
	return err == nil
}

type Observation struct {
	Sync                string
	Health              string
	Revision            string
	OperationPhase      string
	OperationInProgress bool
	SupportsPinning     bool
}

type applicationSource struct {
	RepoURL string `json:"repoURL"`
	Path    string `json:"path"`
	Chart   string `json:"chart"`
}

func (s *applicationSource) isGit() bool {
	return s != nil && s.RepoURL != "" && s.Chart == "" &&
		!strings.HasPrefix(strings.ToLower(s.RepoURL), "oci://")
}

type applicationRevision struct {
	ID         int64              `json:"id"`
	Revision   string             `json:"revision"`
	DeployedAt time.Time          `json:"deployedAt"`
	Source     *applicationSource `json:"source"`
	Sources    []json.RawMessage  `json:"sources"`
}

type upstreamApplication struct {
	Operation *json.RawMessage `json:"operation"`
	Metadata  struct {
		Name      string `json:"name"`
		Namespace string `json:"namespace"`
	} `json:"metadata"`
	Spec struct {
		Project    string             `json:"project"`
		Source     *applicationSource `json:"source"`
		Sources    []json.RawMessage  `json:"sources"`
		SyncPolicy struct {
			Automated *struct {
				Enabled *bool `json:"enabled"`
			} `json:"automated"`
		} `json:"syncPolicy"`
	} `json:"spec"`
	Status struct {
		Sync struct {
			Status string `json:"status"`
		} `json:"sync"`
		Health struct {
			Status string `json:"status"`
		} `json:"health"`
		OperationState struct {
			Phase string `json:"phase"`
		} `json:"operationState"`
		History []applicationRevision `json:"history"`
	} `json:"status"`
}

func lastAppliedRevision(source *applicationSource, history []applicationRevision) string {
	if len(history) == 0 {
		return ""
	}
	latest := history[0]
	for _, entry := range history[1:] {
		if entry.ID > latest.ID {
			latest = entry
		}
	}
	// Argo CD records full successful syncs in history. The comparison
	// revision can advance even when the live manifests never changed.
	if len(latest.Sources) != 0 || latest.Source == nil || *latest.Source != *source ||
		latest.DeployedAt.IsZero() || !IsRevision(latest.Revision) {
		return ""
	}
	return latest.Revision
}

func (p *Provider) Observe(ctx context.Context, binding Binding) (Observation, error) {
	resp, err := p.request(ctx, binding, http.MethodGet, nil)
	if err != nil {
		return Observation{}, err
	}
	defer resp.Body.Close()
	var app upstreamApplication
	if err := json.NewDecoder(io.LimitReader(resp.Body, 4<<20)).Decode(&app); err != nil {
		return Observation{}, fmt.Errorf("decode Argo CD application: %w", err)
	}
	if app.Metadata.Name != binding.Application || app.Metadata.Namespace != binding.Namespace || app.Spec.Project != binding.Project {
		return Observation{}, errors.New("Argo CD returned an application outside the configured target")
	}
	automated := app.Spec.SyncPolicy.Automated
	autoSync := automated != nil && (automated.Enabled == nil || *automated.Enabled)
	singleGitSource := app.Spec.Source.isGit() && len(app.Spec.Sources) == 0
	revision := ""
	if singleGitSource {
		revision = lastAppliedRevision(app.Spec.Source, app.Status.History)
	}
	phase := app.Status.OperationState.Phase
	return Observation{
		Sync: app.Status.Sync.Status, Health: app.Status.Health.Status, Revision: revision,
		OperationPhase:      phase,
		OperationInProgress: app.Operation != nil || phase == "Running" || phase == "Terminating",
		SupportsPinning:     singleGitSource && !autoSync,
	}, nil
}

func (p *Provider) Sync(ctx context.Context, binding Binding, revision string) error {
	if !binding.AllowSync || !IsRevision(revision) {
		return errors.New("Argo CD sync requires an allowed binding and a pinned Git revision")
	}
	body, err := json.Marshal(struct {
		Project   string `json:"project"`
		Namespace string `json:"appNamespace"`
		Revision  string `json:"revision"`
		Prune     bool   `json:"prune"`
	}{binding.Project, binding.Namespace, revision, false})
	if err != nil {
		return err
	}
	resp, err := p.request(ctx, binding, http.MethodPost, bytes.NewReader(body))
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4<<20))
	return nil
}

func (p *Provider) request(ctx context.Context, binding Binding, method string, body io.Reader) (*http.Response, error) {
	configured, found := p.bindings[bindingKey{binding.RepositoryID, binding.Repository, binding.Environment}]
	if !found || configured != binding {
		return nil, errors.New("Argo CD application is not configured")
	}
	endpoint := p.base.JoinPath("api", "v1", "applications", binding.Application)
	if method == http.MethodPost {
		endpoint = endpoint.JoinPath("sync")
	}
	endpoint.RawQuery = url.Values{"project": {binding.Project}, "appNamespace": {binding.Namespace}}.Encode()
	req, err := http.NewRequestWithContext(ctx, method, endpoint.String(), body)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+p.token)
	req.Header.Set("Accept", "application/json")
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := p.client.Do(req)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode < http.StatusOK || resp.StatusCode >= http.StatusMultipleChoices {
		defer resp.Body.Close()
		return nil, fmt.Errorf("Argo CD responded with HTTP %d", resp.StatusCode)
	}
	return resp, nil
}
