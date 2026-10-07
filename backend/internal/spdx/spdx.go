// Package spdx is a tiny best-effort SPDX license identifier detector.
//
// We don't ship the full SPDX corpus (~500 licenses, ~6 MiB of templates).
// Instead we look for a handful of distinctive phrases that uniquely identify
// the most common open-source licenses. False positives are unlikely because
// the phrases are pulled directly from the canonical license text.
//
// If you want stricter matching, install go-license-detector and replace
// Detect() with a call into it. Most repos only need ~15 license types.
package spdx

import (
	"regexp"
	"strings"
)

// Detect returns the SPDX id (e.g. "MIT") or "" if no match.
func Detect(content []byte) string {
	if len(content) == 0 {
		return ""
	}
	body := strings.ToLower(string(content))
	body = whitespace.ReplaceAllString(body, " ")

	for _, l := range licenses {
		// All required phrases must be present.
		ok := true
		for _, phrase := range l.Match {
			if !strings.Contains(body, phrase) {
				ok = false
				break
			}
		}
		if ok {
			return l.ID
		}
	}
	return ""
}

var whitespace = regexp.MustCompile(`\s+`)

type licenseRule struct {
	ID    string
	Match []string // all must appear (lowercased) in the body
}

// Order matters: longer / more-specific rules first so e.g. AGPL doesn't get
// matched as GPL. Phrases are lowercased; whitespace is collapsed before match.
var licenses = []licenseRule{
	// Apache-2.0 — uniquely identifiable by the appendix preface.
	{ID: "Apache-2.0", Match: []string{
		"apache license", "version 2.0", "licensed under the apache license",
	}},
	// MIT — the "permission is hereby granted, free of charge" phrase is iconic.
	{ID: "MIT", Match: []string{
		"permission is hereby granted, free of charge", "without restriction",
		"merchantability, fitness for a particular purpose",
	}},
	// BSD-3-Clause — the "neither the name of" clause + 3 conditions.
	{ID: "BSD-3-Clause", Match: []string{
		"redistribution and use in source and binary forms",
		"neither the name of",
		"contributors may be used to endorse",
	}},
	// BSD-2-Clause — has the first two conditions but NOT the third.
	{ID: "BSD-2-Clause", Match: []string{
		"redistribution and use in source and binary forms",
		"redistributions in binary form must reproduce",
	}},
	// AGPL-3.0 — distinctive "remote network interaction" clause.
	{ID: "AGPL-3.0", Match: []string{
		"gnu affero general public license", "version 3",
	}},
	// GPL-3.0
	{ID: "GPL-3.0", Match: []string{
		"gnu general public license", "version 3",
	}},
	// GPL-2.0
	{ID: "GPL-2.0", Match: []string{
		"gnu general public license", "version 2",
	}},
	// LGPL-3.0
	{ID: "LGPL-3.0", Match: []string{
		"gnu lesser general public license", "version 3",
	}},
	// LGPL-2.1
	{ID: "LGPL-2.1", Match: []string{
		"gnu lesser general public license", "version 2.1",
	}},
	// MPL-2.0
	{ID: "MPL-2.0", Match: []string{
		"mozilla public license", "version 2.0",
	}},
	// ISC
	{ID: "ISC", Match: []string{
		"permission to use, copy, modify, and/or distribute this software",
	}},
	// Unlicense
	{ID: "Unlicense", Match: []string{
		"this is free and unencumbered software released into the public domain",
	}},
	// CC0-1.0
	{ID: "CC0-1.0", Match: []string{
		"creative commons cc0", "no rights reserved",
	}},
	// CC-BY-4.0 (often used for docs/data, not code, but worth detecting)
	{ID: "CC-BY-4.0", Match: []string{
		"attribution 4.0 international",
	}},
	// EPL-2.0
	{ID: "EPL-2.0", Match: []string{
		"eclipse public license", "version 2.0",
	}},
}
