package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// httpClient is a tiny REST wrapper around the user's resolved host + cred.
// Every CLI subcommand goes through this so we have ONE place to inject auth,
// set timeouts, and surface errors uniformly.
type httpClient struct {
	host string
	cred HostCredential
	http *http.Client
}

func newHTTPClient(host string, cred HostCredential) *httpClient {
	return &httpClient{
		host: host,
		cred: cred,
		http: &http.Client{Timeout: 60 * time.Second},
	}
}

func (c *httpClient) get(path string, out any) error {
	return c.do(http.MethodGet, path, nil, out)
}

func (c *httpClient) post(path string, in, out any) error {
	return c.do(http.MethodPost, path, in, out)
}

// do issues a request, decodes JSON into out if non-nil, returns an error
// with the server's message body when the response isn't 2xx.
func (c *httpClient) do(method, path string, in, out any) error {
	var body io.Reader
	if in != nil {
		buf, err := json.Marshal(in)
		if err != nil {
			return fmt.Errorf("marshal: %w", err)
		}
		body = bytes.NewReader(buf)
	}
	req, err := http.NewRequest(method, c.host+path, body)
	if err != nil {
		return err
	}
	if c.cred.Token != "" {
		// PAT tokens get Bearer auth — forged's csrf middleware exempts
		// Bearer requests, which is exactly what we want for non-browser
		// clients. Other token shapes (legacy passwords) fall back to
		// Basic, which still works for read-only endpoints.
		if strings.HasPrefix(c.cred.Token, "forged_pat_") {
			req.Header.Set("Authorization", "Bearer "+c.cred.Token)
		} else if c.cred.User != "" {
			req.SetBasicAuth(c.cred.User, c.cred.Token)
		}
	}
	if in != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return fmt.Errorf("%s %s: %w", method, path, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 300 {
		raw, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		// Try to extract {"error": "..."} if it's JSON.
		var e struct{ Error string }
		if json.Unmarshal(raw, &e) == nil && e.Error != "" {
			return fmt.Errorf("%s %s: %d: %s", method, path, resp.StatusCode, e.Error)
		}
		return fmt.Errorf("%s %s: %d: %s", method, path, resp.StatusCode, string(raw))
	}
	if out == nil {
		return nil
	}
	return json.NewDecoder(resp.Body).Decode(out)
}

// gitCloneURL is the HTTPS clone URL with credentials embedded, suitable for
// `git clone $URL` — the URL never appears in logs (we shell-exec git which
// scrubs auth from its own output by default).
func (c *httpClient) gitCloneURL(slug string) string {
	u, _ := url.Parse(c.host)
	if c.cred.User != "" && c.cred.Token != "" {
		u.User = url.UserPassword(c.cred.User, c.cred.Token)
	}
	u.Path = "/" + slug + ".git"
	return u.String()
}
