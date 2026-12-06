// Package sastreport normalizes CI scanner reports for storage and merge gates.
package sastreport

import (
	"cmp"
	"encoding/json"
	"errors"
	"io/fs"
	"net/url"
	"slices"
	"strings"
	"unicode"
)

const MaxJSONBytes = 8 << 20
const maxStoredFindings = 500

var ErrInvalidReport = errors.New("expected a Semgrep JSON or SARIF 2.1.0 report")

type Finding struct {
	Tool     string `json:"tool"`
	Rule     string `json:"rule"`
	Severity string `json:"severity"`
	Path     string `json:"path,omitempty"`
	Line     int    `json:"line,omitempty"`
}

type Report struct {
	Scanner      string
	ScannedFiles int
	Complete     bool
	FindingCount int
	Findings     []Finding
}

type semgrepResult struct {
	Rule  string `json:"check_id"`
	Path  string `json:"path"`
	Start struct {
		Line int `json:"line"`
	} `json:"start"`
	Extra struct {
		Severity string `json:"severity"`
	} `json:"extra"`
}

func Parse(data []byte) (Report, error) {
	var input struct {
		Version string            `json:"version"`
		Runs    []sarifRun        `json:"runs"`
		Results []semgrepResult   `json:"results"`
		Errors  []json.RawMessage `json:"errors"`
		Paths   *struct {
			Scanned []string `json:"scanned"`
		} `json:"paths"`
	}
	if len(data) > MaxJSONBytes || json.Unmarshal(data, &input) != nil || input.Version == "" {
		return Report{}, ErrInvalidReport
	}
	if input.Runs != nil && input.Version == "2.1.0" && input.Paths == nil {
		return parseSARIF(input.Runs)
	}
	if input.Paths == nil || input.Paths.Scanned == nil || input.Results == nil || input.Errors == nil || input.Runs != nil {
		return Report{}, ErrInvalidReport
	}
	files := map[string]struct{}{}
	for _, path := range input.Paths.Scanned {
		if path = repoPath(path); path != "" {
			files[path] = struct{}{}
		}
	}
	findings := map[Finding]struct{}{}
	for _, result := range input.Results {
		if !safeLabel(result.Rule, 256) {
			return Report{}, ErrInvalidReport
		}
		findings[makeFinding("Semgrep", result.Rule, result.Extra.Severity, repoPath(result.Path), result.Start.Line)] = struct{}{}
	}
	return reportFor("Semgrep", files, len(input.Errors) == 0, findings), nil
}

type sarifRun struct {
	Tool struct {
		Driver struct {
			Name  string `json:"name"`
			Rules []struct {
				ID string `json:"id"`
			} `json:"rules"`
		} `json:"driver"`
	} `json:"tool"`
	ExternalFiles json.RawMessage `json:"externalPropertyFileReferences"`
	Invocations   []struct {
		Successful                 bool                `json:"executionSuccessful"`
		ExecutionNotifications     []sarifNotification `json:"toolExecutionNotifications"`
		ConfigurationNotifications []sarifNotification `json:"toolConfigurationNotifications"`
	} `json:"invocations"`
	Artifacts []struct {
		Location sarifLocation `json:"location"`
		Roles    []string      `json:"roles"`
	} `json:"artifacts"`
	Results []struct {
		RuleID    string `json:"ruleId"`
		RuleIndex *int   `json:"ruleIndex"`
		Rule      struct {
			ID        string          `json:"id"`
			Index     *int            `json:"index"`
			Component json.RawMessage `json:"toolComponent"`
		} `json:"rule"`
		Kind          string `json:"kind"`
		Level         string `json:"level"`
		BaselineState string `json:"baselineState"`
		Locations     []struct {
			Physical struct {
				Artifact sarifLocation `json:"artifactLocation"`
				Region   struct {
					Line int `json:"startLine"`
				} `json:"region"`
			} `json:"physicalLocation"`
		} `json:"locations"`
	} `json:"results"`
}

type sarifNotification struct {
	Level string `json:"level"`
}

type sarifLocation struct {
	URI   string `json:"uri"`
	Index *int   `json:"index"`
}

func parseSARIF(runs []sarifRun) (Report, error) {
	complete := len(runs) != 0
	scanner := "SARIF"
	files := map[string]struct{}{}
	findings := map[Finding]struct{}{}
	for i, run := range runs {
		tool := run.Tool.Driver.Name
		if !safeLabel(tool, 128) {
			return Report{}, ErrInvalidReport
		}
		if i == 0 {
			scanner = tool
		} else if scanner != tool {
			scanner = "SARIF"
		}
		hasTargets := false
		for _, artifact := range run.Artifacts {
			if path := relativeURI(artifact.Location.URI); path != "" && slices.Contains(artifact.Roles, "analysisTarget") {
				files[path] = struct{}{}
				hasTargets = true
			}
		}
		complete = complete && hasTargets && run.Results != nil && len(run.ExternalFiles) == 0 && len(run.Invocations) > 0
		for _, invocation := range run.Invocations {
			complete = complete && invocation.Successful &&
				!slices.Contains(invocation.ExecutionNotifications, sarifNotification{Level: "error"}) &&
				!slices.Contains(invocation.ConfigurationNotifications, sarifNotification{Level: "error"})
		}
		for _, result := range run.Results {
			if result.Kind == "pass" || result.Kind == "notApplicable" || result.Kind == "informational" ||
				result.BaselineState == "absent" {
				continue
			}
			rule := result.RuleID
			if rule == "" {
				rule = result.Rule.ID
			}
			index := result.RuleIndex
			if index == nil && len(result.Rule.Component) == 0 {
				index = result.Rule.Index
			}
			if rule == "" && index != nil && *index >= 0 && *index < len(run.Tool.Driver.Rules) {
				rule = run.Tool.Driver.Rules[*index].ID
			}
			if !safeLabel(rule, 256) {
				return Report{}, ErrInvalidReport
			}
			if len(result.Locations) == 0 {
				findings[makeFinding(tool, rule, result.Level, "", 0)] = struct{}{}
			}
			for _, location := range result.Locations {
				artifact := location.Physical.Artifact
				if artifact.URI == "" && artifact.Index != nil && *artifact.Index >= 0 && *artifact.Index < len(run.Artifacts) {
					artifact = run.Artifacts[*artifact.Index].Location
				}
				findings[makeFinding(tool, rule, result.Level, relativeURI(artifact.URI), location.Physical.Region.Line)] = struct{}{}
			}
		}
	}
	return reportFor(scanner, files, complete, findings), nil
}

func reportFor(scanner string, files map[string]struct{}, complete bool, findings map[Finding]struct{}) Report {
	list := make([]Finding, 0, len(findings))
	for finding := range findings {
		list = append(list, finding)
	}
	slices.SortFunc(list, func(a, b Finding) int {
		return cmp.Or(cmp.Compare(a.Path, b.Path), cmp.Compare(a.Line, b.Line), cmp.Compare(a.Tool, b.Tool),
			cmp.Compare(a.Rule, b.Rule), cmp.Compare(a.Severity, b.Severity))
	})
	return Report{
		Scanner: scanner, ScannedFiles: len(files), Complete: complete && len(files) > 0,
		FindingCount: len(list), Findings: list[:min(len(list), maxStoredFindings)],
	}
}

func makeFinding(tool, rule, severity, path string, line int) Finding {
	switch strings.ToLower(severity) {
	case "error", "critical", "high":
		severity = "error"
	case "warning", "medium":
		severity = "warning"
	case "note", "info", "low":
		severity = "note"
	default:
		severity = "unknown"
	}
	if path == "" || line < 0 || line > 1_000_000_000 {
		line = 0
	}
	return Finding{Tool: tool, Rule: rule, Severity: severity, Path: path, Line: line}
}

func safeLabel(value string, maxBytes int) bool {
	return strings.TrimSpace(value) != "" && len(value) <= maxBytes &&
		strings.IndexFunc(value, func(r rune) bool { return !unicode.IsPrint(r) }) == -1
}

func relativeURI(raw string) string {
	u, err := url.Parse(raw)
	if err != nil || u.IsAbs() || u.Host != "" || strings.HasPrefix(raw, "//") || u.ForceQuery ||
		u.RawQuery != "" || strings.Contains(raw, "#") {
		return ""
	}
	return repoPath(u.Path)
}

func repoPath(path string) string {
	path = strings.TrimPrefix(path, "./")
	if len(path) > 4096 || path == "." || !fs.ValidPath(path) || strings.ContainsAny(path, ":\\") ||
		strings.IndexFunc(path, func(r rune) bool { return !unicode.IsPrint(r) }) >= 0 {
		return ""
	}
	return path
}
