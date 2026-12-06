package sastreport

import (
	"strings"
	"testing"
)

func TestParseSemgrep(t *testing.T) {
	raw := `{"version":"1.187.0","paths":{"scanned":["src/main.go","./src/main.go","https://example.test/a","../outside","/tmp/secret"]},"errors":[],"results":[
		{"check_id":"fixture.rule","path":"src/main.go","start":{"line":12},"extra":{"severity":"WARNING","message":"private output"}},
		{"check_id":"fixture.rule","path":"src/main.go","start":{"line":12},"extra":{"severity":"WARNING"}},
		{"check_id":"fixture.other","path":"/tmp/secret","start":{"line":3},"extra":{"severity":"ERROR"}}
	]}`
	report, err := Parse([]byte(raw))
	if err != nil || !report.Complete || report.Scanner != "Semgrep" || report.ScannedFiles != 1 || report.FindingCount != 2 {
		t.Fatalf("Parse = %+v, %v", report, err)
	}
	if report.Findings[0].Path != "" || report.Findings[0].Line != 0 || report.Findings[1].Path != "src/main.go" ||
		report.Findings[1].Line != 12 || report.Findings[1].Severity != "warning" {
		t.Fatalf("normalized findings = %+v", report.Findings)
	}
	for _, tc := range []string{
		strings.Replace(raw, `"errors":[]`, `"errors":[{"message":"private output"}]`, 1),
		strings.Replace(raw, `"src/main.go","./src/main.go",`, "", 1),
	} {
		report, err := Parse([]byte(tc))
		if err != nil || report.Complete {
			t.Fatalf("incomplete Semgrep scan = %+v, %v", report, err)
		}
	}
}

func TestParseSARIF(t *testing.T) {
	raw := `{"version":"2.1.0","runs":[{
	  "tool":{"driver":{"name":"Fixture","rules":[{"id":"fixture/check"}]}},
	  "invocations":[{"executionSuccessful":true}],
	  "artifacts":[{"location":{"uri":"src/main%20file.go"},"roles":["analysisTarget"]}],
	  "results":[
	    {"ruleIndex":0,"level":"error","suppressions":[{"kind":"inSource"}],"locations":[{"physicalLocation":{"artifactLocation":{"index":0},"region":{"startLine":7}}}]},
	    {"ruleId":"fixture/skip","kind":"pass"},
	    {"ruleId":"fixture/info","kind":"informational"},
	    {"ruleId":"fixture/old","baselineState":"absent"}
	  ]
	}]}`
	report, err := Parse([]byte(raw))
	if err != nil || !report.Complete || report.Scanner != "Fixture" || report.ScannedFiles != 1 || report.FindingCount != 1 {
		t.Fatalf("Parse = %+v, %v", report, err)
	}
	if got := report.Findings[0]; got.Rule != "fixture/check" || got.Path != "src/main file.go" || got.Line != 7 || got.Severity != "error" {
		t.Fatalf("normalized finding = %+v", got)
	}
	for _, tc := range []string{
		strings.Replace(raw, `"executionSuccessful":true`, `"executionSuccessful":false`, 1),
		strings.Replace(raw, `"executionSuccessful":true`, `"executionSuccessful":true,"toolExecutionNotifications":[{"level":"error"}]`, 1),
		strings.Replace(raw, `"invocations":[{"executionSuccessful":true}],`, "", 1),
		strings.Replace(raw, `"roles":["analysisTarget"]`, `"roles":["resultFile"]`, 1),
		strings.Replace(raw, `src/main%20file.go`, `%2E%2E/secret.go`, 1),
		strings.Replace(raw, `"invocations":`, `"externalPropertyFileReferences":{"results":[{"location":{"uri":"https://example.test/results"}}]},"invocations":`, 1),
		`{"version":"2.1.0","runs":[]}`,
	} {
		report, err := Parse([]byte(tc))
		if err != nil || report.Complete {
			t.Fatalf("incomplete SARIF scan = %+v, %v", report, err)
		}
	}
}

func TestParseRejectsMissingReportFields(t *testing.T) {
	for _, raw := range []string{
		`{"results":[]}`,
		`{"version":"1.187.0","paths":{"scanned":["app.go"]},"results":[]}`,
		`{"version":"1.187.0","paths":{"scanned":null},"results":[],"errors":[]}`,
		`{"version":"2.1.0","runs":null}`,
		`{"version":"2.1.0","runs":[{"results":[]}]}`,
		`{"version":"1.187.0","paths":{"scanned":["app.go"]},"results":[{}],"errors":[]}`,
	} {
		if _, err := Parse([]byte(raw)); err == nil {
			t.Errorf("accepted malformed report %s", raw)
		}
	}
}
