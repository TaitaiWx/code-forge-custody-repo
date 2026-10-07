package git

import (
	"path"
	"strings"
)

// CodeownersRule maps a file glob to a list of usernames.
type CodeownersRule struct {
	Pattern string
	Owners  []string // usernames (without "@")
}

// ParseCodeowners reads a CODEOWNERS file body. Lines beginning with `#` and blank
// lines are ignored. Each non-comment line: `<glob> @user1 @user2`.
func ParseCodeowners(body string) []CodeownersRule {
	var rules []CodeownersRule
	for _, raw := range strings.Split(body, "\n") {
		line := strings.TrimSpace(raw)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		fields := strings.Fields(line)
		if len(fields) < 2 {
			continue
		}
		r := CodeownersRule{Pattern: fields[0]}
		for _, f := range fields[1:] {
			r.Owners = append(r.Owners, strings.TrimPrefix(f, "@"))
		}
		rules = append(rules, r)
	}
	return rules
}

// MatchOwners returns the deduped union of owners assigned to any of the changed
// file paths via CODEOWNERS rules. Last-matching-rule-wins per the standard.
func MatchOwners(rules []CodeownersRule, changedPaths []string) []string {
	seen := map[string]bool{}
	out := []string{}
	for _, p := range changedPaths {
		var matched []string
		for _, r := range rules {
			if globMatch(r.Pattern, p) {
				matched = r.Owners // last wins
			}
		}
		for _, o := range matched {
			if !seen[o] {
				seen[o] = true
				out = append(out, o)
			}
		}
	}
	return out
}

// globMatch implements a simplified CODEOWNERS pattern matcher:
//   - `*` matches any sequence within a single path component (uses path.Match)
//   - `**` matches any number of components (transformed to a regex-like check)
//   - leading `/` anchors to root; otherwise matches anywhere
//   - trailing `/` matches a directory (anything beneath)
func globMatch(pattern, file string) bool {
	if strings.HasSuffix(pattern, "/") {
		// Directory rule: match any file beneath.
		dir := strings.TrimPrefix(strings.TrimSuffix(pattern, "/"), "/")
		return strings.HasPrefix(file, dir+"/") || file == dir
	}
	if strings.Contains(pattern, "**") {
		// Replace ** with a wildcard via simple split.
		parts := strings.Split(pattern, "**")
		idx := 0
		for i, part := range parts {
			part = strings.Trim(part, "/")
			if part == "" {
				continue
			}
			next := strings.Index(file[idx:], part)
			if next < 0 {
				return false
			}
			if i == 0 && strings.HasPrefix(pattern, "/") && next != 0 {
				return false
			}
			idx += next + len(part)
		}
		return true
	}
	if strings.HasPrefix(pattern, "/") {
		ok, _ := path.Match(strings.TrimPrefix(pattern, "/"), file)
		return ok
	}
	// Match anywhere in the path.
	if ok, _ := path.Match(pattern, path.Base(file)); ok {
		return true
	}
	if ok, _ := path.Match(pattern, file); ok {
		return true
	}
	return false
}
