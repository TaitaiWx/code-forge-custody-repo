package depreport

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"time"
)

const (
	osvBatchSize        = 100
	osvMaxPageRounds    = 32
	osvMaxResponseBytes = 2 << 20
)

var errOSVUnavailable = errors.New("OSV query service did not return a usable response")
var errOSVInventory = errors.New("invalid OSV dependency inventory")

type OSVClient struct {
	endpoint string
	source   string
	http     *http.Client
}

func NewOSVClient(endpoint string) (*OSVClient, error) {
	u, err := url.Parse(endpoint)
	if err != nil || u.Hostname() == "" || u.User != nil || u.RawQuery != "" || u.ForceQuery || u.Fragment != "" {
		return nil, errors.New("OSV rescan URL must be an HTTPS endpoint without query parameters or credentials")
	}
	host := u.Hostname()
	loopback := strings.EqualFold(host, "localhost") || net.ParseIP(host).IsLoopback()
	if u.Scheme != "https" && !(u.Scheme == "http" && loopback) {
		return nil, errors.New("OSV rescan URL must use HTTPS outside loopback")
	}
	sum := sha256.Sum256([]byte(u.String()))
	return &OSVClient{
		endpoint: u.String(),
		source:   hex.EncodeToString(sum[:]),
		http: &http.Client{
			Timeout: 20 * time.Second,
			CheckRedirect: func(_ *http.Request, _ []*http.Request) error {
				return http.ErrUseLastResponse
			},
		},
	}, nil
}

// Source identifies a configured mirror without storing or returning its URL.
func (c *OSVClient) Source() string { return c.source }

type RecheckResult struct {
	FindingCount int
	Findings     []Finding
}

type osvQuery struct {
	Package *osvCoordinate `json:"package,omitempty"`
	Version string         `json:"version,omitempty"`
	Commit  string         `json:"commit,omitempty"`
	Page    string         `json:"page_token,omitempty"`
}

type osvCoordinate struct {
	Name      string `json:"name"`
	Ecosystem string `json:"ecosystem"`
}

type osvPage struct {
	Vulnerabilities []struct {
		ID       string `json:"id"`
		Modified string `json:"modified"`
	} `json:"vulns"`
	NextPage string `json:"next_page_token"`
}

// Recheck queries package identifiers only. The report source paths and any
// previous advisory text are never sent to the mirror.
func (c *OSVClient) Recheck(ctx context.Context, inventory []Package) (RecheckResult, error) {
	if len(inventory) == 0 {
		return RecheckResult{}, errOSVInventory
	}
	result := RecheckResult{Findings: []Finding{}}
	for batch := range slices.Chunk(inventory, osvBatchSize) {
		matches, err := c.queryPackages(ctx, batch)
		if err != nil {
			return RecheckResult{}, err
		}
		for i, ids := range matches {
			result.FindingCount += len(ids)
			if len(result.Findings) >= MaxFindings {
				continue
			}
			keys := make([]string, 0, len(ids))
			for id := range ids {
				keys = append(keys, id)
			}
			slices.Sort(keys)
			pkg := batch[i]
			for _, id := range keys[:min(len(keys), MaxFindings-len(result.Findings))] {
				result.Findings = append(result.Findings, Finding{
					ID: id, Ecosystem: pkg.Ecosystem, Package: pkg.Name, Version: pkg.Version, Source: pkg.Source,
				})
			}
		}
	}
	return result, nil
}

func (c *OSVClient) queryPackages(ctx context.Context, batch []Package) ([]map[string]struct{}, error) {
	queries := make([]osvQuery, len(batch))
	pending := make([]int, len(batch))
	matches := make([]map[string]struct{}, len(batch))
	for i, pkg := range batch {
		if !validText(pkg.Name, 512) || !validText(pkg.Version, 240) || !validText(pkg.Ecosystem, 64) {
			return nil, errOSVInventory
		}
		query := osvQuery{Package: &osvCoordinate{Name: pkg.Name, Ecosystem: pkg.Ecosystem}, Version: pkg.Version}
		if pkg.Commit != "" {
			raw, err := hex.DecodeString(pkg.Commit)
			if err != nil || (len(raw) != 20 && len(raw) != 32) {
				return nil, errOSVInventory
			}
			query = osvQuery{Commit: strings.ToLower(pkg.Commit)}
		}
		queries[i], pending[i] = query, i
	}
	for round := 0; len(pending) > 0; round++ {
		if round >= osvMaxPageRounds {
			return nil, errOSVUnavailable
		}
		request := make([]osvQuery, len(pending))
		for i, pos := range pending {
			request[i] = queries[pos]
		}
		pages, err := c.queryBatch(ctx, request)
		if err != nil {
			return nil, err
		}
		next := pending[:0]
		for i, page := range pages {
			pos := pending[i]
			if len(page.Vulnerabilities) > 0 && matches[pos] == nil {
				matches[pos] = map[string]struct{}{}
			}
			for _, advisory := range page.Vulnerabilities {
				if !validID(advisory.ID) {
					return nil, errOSVUnavailable
				}
				matches[pos][advisory.ID] = struct{}{}
			}
			if page.NextPage != "" {
				if page.NextPage == queries[pos].Page || !validText(page.NextPage, 4096) {
					return nil, errOSVUnavailable
				}
				queries[pos].Page = page.NextPage
				next = append(next, pos)
			}
		}
		pending = next
	}
	return matches, nil
}

func (c *OSVClient) queryBatch(ctx context.Context, queries []osvQuery) ([]*osvPage, error) {
	data, err := json.Marshal(struct {
		Queries []osvQuery `json:"queries"`
	}{queries})
	if err != nil {
		return nil, errOSVInventory
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, c.endpoint, bytes.NewReader(data))
	if err != nil {
		return nil, errOSVUnavailable
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json")
	response, err := c.http.Do(req)
	if err != nil {
		return nil, errOSVUnavailable
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return nil, errOSVUnavailable
	}
	body, err := io.ReadAll(io.LimitReader(response.Body, osvMaxResponseBytes+1))
	var output struct {
		Results []*osvPage `json:"results"`
	}
	if err != nil || len(body) > osvMaxResponseBytes {
		return nil, errOSVUnavailable
	}
	decoder := json.NewDecoder(bytes.NewReader(body))
	decoder.DisallowUnknownFields()
	if decoder.Decode(&output) != nil || len(output.Results) != len(queries) || decoder.Decode(new(any)) != io.EOF {
		return nil, errOSVUnavailable
	}
	for _, result := range output.Results {
		if result == nil {
			return nil, errOSVUnavailable
		}
	}
	return output.Results, nil
}
