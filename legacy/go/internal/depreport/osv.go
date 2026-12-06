// Package depreport normalizes OSV-Scanner output for dependency checks.
package depreport

import (
	"cmp"
	"encoding/json"
	"errors"
	"io/fs"
	"slices"
	"strings"
	"unicode"
)

const (
	MaxJSONBytes = 8 << 20
	MaxFindings  = 500
)

var ErrInvalidOSVReport = errors.New("expected an OSV-Scanner JSON report with a nonempty package inventory")

type Report struct {
	PackageCount int       `json:"package_count"`
	FindingCount int       `json:"finding_count"`
	Findings     []Finding `json:"findings"`
	Inventory    []Package `json:"-"`
}

type Package struct {
	Name      string `json:"name"`
	Version   string `json:"version"`
	Ecosystem string `json:"ecosystem"`
	Commit    string `json:"commit,omitempty"`
	Source    string `json:"source,omitempty"`
}

type Finding struct {
	ID        string `json:"id"`
	Ecosystem string `json:"ecosystem"`
	Package   string `json:"package"`
	Version   string `json:"version"`
	Source    string `json:"source,omitempty"`
}

type identity struct {
	Name      string `json:"name"`
	Version   string `json:"version"`
	Ecosystem string `json:"ecosystem"`
	Commit    string `json:"commit"`
}

type scannerOutput struct {
	Results []struct {
		Source struct {
			Path string `json:"path"`
		} `json:"source"`
		Packages []struct {
			Package         identity `json:"package"`
			Vulnerabilities []struct {
				ID string `json:"id"`
			} `json:"vulnerabilities"`
		} `json:"packages"`
	} `json:"results"`
}

// ParseOSV needs the full package inventory, even for a clean report. OSV
// Scanner's --all-packages option includes packages with no advisory matches.
// The original report, absolute paths, and advisory descriptions are discarded.
func ParseOSV(data []byte) (Report, error) {
	var input scannerOutput
	if err := json.Unmarshal(data, &input); err != nil {
		return Report{}, ErrInvalidOSVReport
	}
	packages := map[identity]string{}
	type advisoryKey struct {
		Pkg identity
		ID  string
	}
	advisories := map[advisoryKey]string{}
	for _, scanned := range input.Results {
		source := reportSource(scanned.Source.Path)
		for _, row := range scanned.Packages {
			pkg := row.Package
			hasVersion := pkg.Version != ""
			if pkg.Version == "" {
				pkg.Version = pkg.Commit
			}
			if strings.EqualFold(pkg.Ecosystem, "git") || (pkg.Ecosystem == "" && pkg.Commit != "") {
				pkg.Ecosystem = "Git"
				if pkg.Commit == "" {
					pkg.Commit = pkg.Version
				}
			} else if hasVersion {
				pkg.Commit = ""
			}
			if !validText(pkg.Name, 512) || !validText(pkg.Version, 240) || !validText(pkg.Ecosystem, 64) {
				return Report{}, ErrInvalidOSVReport
			}
			if old, found := packages[pkg]; !found || old == "" || (source != "" && source < old) {
				packages[pkg] = source
			}
			for _, advisory := range row.Vulnerabilities {
				if !validID(advisory.ID) {
					return Report{}, ErrInvalidOSVReport
				}
				key := advisoryKey{Pkg: pkg, ID: advisory.ID}
				old, found := advisories[key]
				if !found || old == "" || (source != "" && source < old) {
					advisories[key] = source
				}
			}
		}
	}
	if len(packages) == 0 {
		return Report{}, ErrInvalidOSVReport
	}
	findings := make([]Finding, 0, len(advisories))
	for k, source := range advisories {
		findings = append(findings, Finding{
			ID: k.ID, Ecosystem: k.Pkg.Ecosystem, Package: k.Pkg.Name, Version: k.Pkg.Version, Source: source,
		})
	}
	slices.SortFunc(findings, func(a, b Finding) int {
		return cmp.Or(strings.Compare(a.Ecosystem, b.Ecosystem), strings.Compare(a.Package, b.Package),
			strings.Compare(a.Version, b.Version), strings.Compare(a.ID, b.ID))
	})
	inventory := make([]Package, 0, len(packages))
	for pkg, source := range packages {
		inventory = append(inventory, Package{
			Name: pkg.Name, Ecosystem: pkg.Ecosystem, Version: pkg.Version, Commit: pkg.Commit, Source: source,
		})
	}
	slices.SortFunc(inventory, func(a, b Package) int {
		return cmp.Or(strings.Compare(a.Ecosystem, b.Ecosystem), strings.Compare(a.Name, b.Name),
			strings.Compare(a.Version, b.Version), strings.Compare(a.Commit, b.Commit))
	})
	return Report{
		PackageCount: len(inventory), FindingCount: len(findings),
		Findings: findings[:min(len(findings), MaxFindings)], Inventory: inventory,
	}, nil
}

func validText(s string, maxBytes int) bool {
	return s != "" && len(s) <= maxBytes && strings.TrimSpace(s) == s &&
		strings.IndexFunc(s, unicode.IsControl) == -1
}

func validID(s string) bool {
	if s == "" || len(s) > 128 {
		return false
	}
	for i, ch := range s {
		if ch >= 'A' && ch <= 'Z' || ch >= 'a' && ch <= 'z' || ch >= '0' && ch <= '9' {
			continue
		}
		if i == 0 || (ch != '-' && ch != '_' && ch != '.') {
			return false
		}
	}
	return true
}

func reportSource(p string) string {
	p = strings.TrimPrefix(p, "./")
	if p != "." && fs.ValidPath(p) && !strings.ContainsAny(p, "\\:") && validText(p, 320) {
		return p
	}
	return ""
}
