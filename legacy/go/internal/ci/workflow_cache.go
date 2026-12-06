package ci

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"time"
)

const workflowCacheEndpoint = "/api/ci/workflow-cache"

var (
	cacheHashExpr       = regexp.MustCompile(`\$\{\{\s*hashFiles\(([^{}]*)\)\s*\}\}`)
	cacheRunnerExpr     = regexp.MustCompile(`\$\{\{\s*runner\.(os|arch)\s*\}\}`)
	cacheOutputExpr     = regexp.MustCompile(`\$\{\{\s*(steps\.[\w-]+\.outputs\.cache-hit)\s*\}\}`)
	workflowCacheClient = &http.Client{
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}
)

type WorkflowCache struct {
	workspace string
	home      string
	baseURL   string
	token     string
	platform  string
	image     string
	enabled   bool
	outputs   map[string]string
	pending   []workflowCacheRequest
}

type workflowCacheRequest struct {
	Key         string   `json:"key"`
	Version     string   `json:"version"`
	RestoreKeys []string `json:"restore_keys,omitempty"`
	paths       []cachePath
}

type workflowCacheHit struct {
	Hit        bool   `json:"hit"`
	RestoreHit bool   `json:"restore_hit"`
	ID         int64  `json:"id"`
	Size       int64  `json:"size"`
	SHA256     string `json:"sha256"`
}

func IsWorkflowCache(uses string) bool {
	return strings.HasPrefix(uses, "actions/cache@") && usesRefRe.MatchString(uses)
}

func WorkflowCacheRef(trigger, ref string) string {
	switch trigger {
	case "schedule":
		if ref != "" {
			return "refs/heads/" + ref
		}
	case "push", "manual", "workflow_dispatch":
		branch := strings.TrimPrefix(ref, "refs/heads/")
		if branch != "" && (branch != ref || !strings.HasPrefix(ref, "refs/")) {
			return "refs/heads/" + branch
		}
	}
	return ""
}

type WorkflowCacheOptions struct {
	Workspace string
	BaseURL   string
	Token     string
	Platform  string
	Image     string
	Trigger   string
	Ref       string
}

// NewWorkflowCache allocates a job home only for workflows that use caching.
// Docker and shell jobs both keep it for the lifetime of their workspace.
func NewWorkflowCache(steps []Step, options WorkflowCacheOptions) (*WorkflowCache, error) {
	for _, step := range steps {
		if IsWorkflowCache(step.Uses) {
			home, err := os.MkdirTemp(options.Workspace, ".forge-cache-home-")
			if err != nil {
				return nil, err
			}
			return &WorkflowCache{
				workspace: options.Workspace, home: home, baseURL: strings.TrimRight(options.BaseURL, "/"),
				token: options.Token, platform: options.Platform, image: options.Image,
				enabled: WorkflowCacheRef(options.Trigger, options.Ref) != "", outputs: make(map[string]string),
			}, nil
		}
	}
	return nil, nil
}

func (c *WorkflowCache) Home(container bool) string {
	if c == nil {
		return ""
	}
	if container {
		return "/workspace/" + filepath.Base(c.home)
	}
	return c.home
}

func (c *WorkflowCache) ResolveOutput(text string) string {
	if c == nil {
		return text
	}
	return cacheOutputExpr.ReplaceAllStringFunc(text, func(expr string) string {
		return c.outputs[cacheOutputExpr.FindStringSubmatch(expr)[1]]
	})
}

func (c *WorkflowCache) EvalIf(expression string, ghc GithubContext, env map[string]string, lastFailed bool) (bool, error) {
	if c != nil {
		ghc.StepOutputs = c.outputs
	}
	return EvalIf(expression, ghc, env, lastFailed)
}

// Restore runs at the cache step. Missing caches and storage failures leave
// the job running normally. Only exact, successfully extracted hits skip save.
func (c *WorkflowCache) Restore(ctx context.Context, step Step, resolve func(string) string, log func(string)) {
	if c == nil {
		return
	}
	ctx, cancel := context.WithTimeout(ctx, 2*time.Minute)
	defer cancel()
	output := "steps." + step.ID + ".outputs.cache-hit"
	c.outputs[output] = "false"
	if !c.enabled {
		log("Workflow cache is disabled for this trigger")
		return
	}
	input, err := c.cacheRequest(ctx, step, resolve)
	if err != nil {
		log("Cache skipped: " + err.Error())
		return
	}
	hit, err := c.lookup(ctx, input)
	if err == nil && hit.Hit {
		err = c.downloadAndRestore(ctx, input.paths, hit)
		if err == nil && !hit.RestoreHit {
			c.outputs[output] = "true"
			log("Cache restored with the primary key")
			return
		}
		if err == nil {
			log("Cache restored with a fallback key")
		}
	} else if err == nil {
		log("No matching cache")
	}
	if err != nil {
		log("Cache restore skipped: " + err.Error())
	}
	c.pending = append(c.pending, input)
}

func (c *WorkflowCache) Save(ctx context.Context, log func(string)) {
	if c == nil {
		return
	}
	for _, input := range c.pending {
		if ctx.Err() != nil {
			return
		}
		_, err := c.save(ctx, input)
		if err != nil {
			log("Cache save skipped: " + err.Error())
		}
	}
}

func (c *WorkflowCache) cacheRequest(ctx context.Context, step Step, resolve func(string) string) (workflowCacheRequest, error) {
	var req workflowCacheRequest
	var err error
	if req.paths, err = parseCachePaths(resolve(step.With["path"])); err != nil {
		return req, err
	}
	resolveKey := func(text string) (string, error) {
		key, err := resolveCacheHashes(ctx, c.workspace, strings.TrimSpace(c.resolveRunner(resolve(text))))
		if err != nil {
			return "", err
		}
		if key == "" || len(key) > 512 || strings.Contains(key, "${{") || strings.ContainsAny(key, "\x00\r\n") {
			return "", errors.New("cache key is empty, too long, or uses an unsupported expression")
		}
		return key, nil
	}
	if req.Key, err = resolveKey(step.With["key"]); err != nil {
		return req, err
	}
	for raw := range strings.SplitSeq(resolve(step.With["restore-keys"]), "\n") {
		if strings.TrimSpace(raw) != "" {
			key, err := resolveKey(raw)
			if err != nil {
				return req, err
			}
			req.RestoreKeys = append(req.RestoreKeys, key)
		}
	}
	if len(req.RestoreKeys) > 20 {
		return req, errors.New("at most 20 restore keys are supported")
	}
	h := sha256.New()
	fmt.Fprintln(h, c.platform, c.image)
	for _, target := range req.paths {
		fmt.Fprintln(h, target.archiveName())
	}
	req.Version = hex.EncodeToString(h.Sum(nil))
	return req, nil
}

func (c *WorkflowCache) resolveRunner(value string) string {
	osName, arch, _ := strings.Cut(c.platform, "/")
	switch osName {
	case "darwin":
		osName = "macOS"
	case "linux":
		osName = "Linux"
	case "windows":
		osName = "Windows"
	}
	switch arch {
	case "amd64":
		arch = "X64"
	case "386":
		arch = "X86"
	default:
		arch = strings.ToUpper(arch)
	}
	return cacheRunnerExpr.ReplaceAllStringFunc(value, func(expr string) string {
		if cacheRunnerExpr.FindStringSubmatch(expr)[1] == "os" {
			return osName
		}
		return arch
	})
}

func (c *WorkflowCache) lookup(ctx context.Context, input workflowCacheRequest) (workflowCacheHit, error) {
	body, err := json.Marshal(input)
	if err != nil {
		return workflowCacheHit{}, err
	}
	response, err := c.request(ctx, http.MethodPost, "/lookup", bytes.NewReader(body), int64(len(body)), "application/json")
	if err != nil {
		return workflowCacheHit{}, err
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return workflowCacheHit{}, fmt.Errorf("lookup returned HTTP %d", response.StatusCode)
	}
	var hit workflowCacheHit
	err = json.NewDecoder(io.LimitReader(response.Body, 4096)).Decode(&hit)
	return hit, err
}

func (c *WorkflowCache) downloadAndRestore(ctx context.Context, paths []cachePath, hit workflowCacheHit) error {
	if hit.ID <= 0 || hit.Size <= 0 || hit.Size > MaxWorkflowCacheBytes || len(hit.SHA256) != 64 {
		return errors.New("invalid cache metadata")
	}
	response, err := c.request(ctx, http.MethodGet, "/"+strconv.FormatInt(hit.ID, 10), nil, 0, "")
	if err != nil {
		return err
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return fmt.Errorf("download returned HTTP %d", response.StatusCode)
	}
	temp, err := os.CreateTemp("", "forged-workflow-cache-")
	if err != nil {
		return err
	}
	defer os.Remove(temp.Name())
	defer temp.Close()
	hash := sha256.New()
	count, err := io.Copy(io.MultiWriter(temp, hash), io.LimitReader(response.Body, hit.Size+1))
	if err != nil || count != hit.Size || hex.EncodeToString(hash.Sum(nil)) != hit.SHA256 {
		return errors.New("cache data failed size or checksum validation")
	}
	if _, err := temp.Seek(0, io.SeekStart); err != nil {
		return err
	}
	return unpackCache(ctx, temp, c.workspace, c.home, paths)
}

func (c *WorkflowCache) save(ctx context.Context, input workflowCacheRequest) (bool, error) {
	ctx, cancel := context.WithTimeout(ctx, 2*time.Minute)
	defer cancel()
	temp, err := os.CreateTemp("", "forged-workflow-cache-")
	if err != nil {
		return false, err
	}
	defer os.Remove(temp.Name())
	defer temp.Close()
	saved, err := packCache(ctx, temp, c.workspace, c.home, input.paths)
	if err != nil || !saved {
		return false, err
	}
	length, err := temp.Seek(0, io.SeekCurrent)
	if err != nil {
		return false, err
	}
	if _, err := temp.Seek(0, io.SeekStart); err != nil {
		return false, err
	}
	query := url.Values{"key": {input.Key}, "version": {input.Version}}
	response, err := c.request(ctx, http.MethodPut, "?"+query.Encode(), temp, length, "application/gzip")
	if err != nil {
		return false, err
	}
	defer response.Body.Close()
	switch response.StatusCode {
	case http.StatusCreated:
		return true, nil
	case http.StatusForbidden, http.StatusConflict:
		return false, nil
	default:
		return false, fmt.Errorf("save returned HTTP %d", response.StatusCode)
	}
}

func (c *WorkflowCache) request(ctx context.Context, method, suffix string, body io.Reader, size int64, contentType string) (*http.Response, error) {
	request, err := http.NewRequestWithContext(ctx, method, c.baseURL+workflowCacheEndpoint+suffix, body)
	if err != nil {
		return nil, err
	}
	request.Header.Set("Authorization", "Bearer "+c.token)
	if contentType != "" {
		request.Header.Set("Content-Type", contentType)
		request.ContentLength = size
	}
	return workflowCacheClient.Do(request)
}

func resolveCacheHashes(ctx context.Context, workspace, expression string) (string, error) {
	var hashErr error
	replaced := cacheHashExpr.ReplaceAllStringFunc(expression, func(expr string) string {
		if hashErr != nil {
			return ""
		}
		patterns, err := parseCacheHashPatterns(cacheHashExpr.FindStringSubmatch(expr)[1])
		if err != nil {
			hashErr = err
			return ""
		}
		var hash string
		hash, hashErr = hashCacheFiles(ctx, workspace, patterns)
		return hash
	})
	return replaced, hashErr
}

func parseCacheHashPatterns(text string) ([]string, error) {
	var patterns []string
	for text = strings.TrimSpace(text); text != ""; text = strings.TrimSpace(text) {
		if len(patterns) >= 20 || (text[0] != '\'' && text[0] != '"') {
			return nil, errors.New("hashFiles expects up to 20 quoted file patterns")
		}
		pattern, rest, ok := strings.Cut(text[1:], text[:1])
		if !ok {
			return nil, errors.New("hashFiles pattern is missing its closing quote")
		}
		pattern, negate := strings.CutPrefix(pattern, "!")
		pattern = strings.TrimPrefix(pattern, "./")
		if !validCachePath(pattern) || !validWorkflowGlob(pattern) {
			return nil, errors.New("invalid cache hashFiles pattern")
		}
		if negate {
			pattern = "!" + pattern
		}
		patterns = append(patterns, pattern)
		text = strings.TrimSpace(rest)
		if text != "" {
			if !strings.HasPrefix(text, ",") || strings.TrimSpace(text[1:]) == "" {
				return nil, errors.New("hashFiles patterns must be separated by commas")
			}
			text = text[1:]
		}
	}
	if len(patterns) == 0 {
		return nil, errors.New("hashFiles requires a file pattern")
	}
	return patterns, nil
}

func hashCacheFiles(ctx context.Context, workspace string, patterns []string) (string, error) {
	root, err := os.OpenRoot(workspace)
	if err != nil {
		return "", err
	}
	defer root.Close()
	hash, files, visited := sha256.New(), 0, 0
	remaining := int64(64 << 20)
	err = fs.WalkDir(root.FS(), ".", func(name string, entry fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if err := ctx.Err(); err != nil {
			return err
		}
		visited++
		if visited > maxCacheEntries {
			return errors.New("cache hashFiles visited too many entries")
		}
		if name != "." && !validCachePath(name) {
			if entry.IsDir() {
				return fs.SkipDir
			}
			return nil
		}
		if !entry.Type().IsRegular() || !matchesWorkflowPatterns(name, patterns) {
			return nil
		}
		file, err := root.Open(name)
		if err != nil {
			return err
		}
		defer file.Close()
		fileHash := sha256.New()
		n, err := io.Copy(fileHash, io.LimitReader(cacheContextReader{ctx, file}, remaining+1))
		if err != nil || n > remaining {
			return errors.New("cache hashFiles reached its read limit")
		}
		remaining -= n
		files++
		_, _ = hash.Write(fileHash.Sum(nil))
		return nil
	})
	if err != nil || files == 0 {
		return "", err
	}
	return hex.EncodeToString(hash.Sum(nil)), nil
}
