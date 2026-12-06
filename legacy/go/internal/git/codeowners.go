package git

import (
	"context"
	"errors"
	"fmt"
	"path"
	"strings"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// CodeownersRule maps a file glob to a list of usernames.
type CodeownersRule struct {
	Pattern string
	Owners  []string // usernames (without "@")
}

// CheckCodeowners validates patterns before enforcing the file on a branch.
func CheckCodeowners(rules []CodeownersRule) error {
	for _, rule := range rules {
		if strings.HasPrefix(rule.Pattern, "!") || strings.Trim(rule.Pattern, "/") == "" || len(rule.Owners) == 0 {
			return fmt.Errorf("invalid CODEOWNERS rule for %q", rule.Pattern)
		}
		for part := range strings.SplitSeq(strings.Trim(rule.Pattern, "/"), "/") {
			if _, err := path.Match(part, ""); err != nil || part == "" || part == ".." {
				return fmt.Errorf("invalid CODEOWNERS pattern %q", rule.Pattern)
			}
		}
	}
	return nil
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
			if strings.HasPrefix(f, "#") {
				break
			}
			r.Owners = append(r.Owners, strings.TrimPrefix(f, "@"))
		}
		rules = append(rules, r)
	}
	return rules
}

// MatchedCodeownerRules returns each rule that owns at least one changed path.
// The last matching rule for a path wins.
func MatchedCodeownerRules(ctx context.Context, rules []CodeownersRule, changedPaths []string) ([]CodeownersRule, error) {
	selected := make([]bool, len(rules))
	for _, name := range changedPaths {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		for i := len(rules) - 1; i >= 0; i-- {
			if globMatch(rules[i].Pattern, name) {
				selected[i] = true
				break
			}
		}
	}
	var matched []CodeownersRule
	for i, rule := range rules {
		if selected[i] {
			matched = append(matched, rule)
		}
	}
	return matched, nil
}

// globMatch implements a simplified CODEOWNERS pattern matcher:
//   - `*` matches any sequence within a single path component (uses path.Match)
//   - `**` as a component matches any number of path components
//   - slash-qualified patterns are relative to the repository root
//   - trailing `/` matches a directory (anything beneath)
func globMatch(pattern, file string) bool {
	anchored := strings.HasPrefix(pattern, "/")
	pattern = strings.TrimPrefix(pattern, "/")
	if directory, ok := strings.CutSuffix(pattern, "/"); ok {
		if !strings.ContainsAny(directory, "*?[") {
			return directory != "" && strings.HasPrefix(file, directory+"/")
		}
		pattern = directory + "/**"
	}
	if !anchored && !strings.Contains(pattern, "/") {
		ok, _ := path.Match(pattern, path.Base(file))
		return ok
	}
	if !strings.Contains(pattern, "**") {
		ok, _ := path.Match(pattern, file)
		return ok
	}
	names := strings.Split(file, "/")
	matched := make([]bool, len(names)+1)
	matched[0] = true
	for part := range strings.SplitSeq(pattern, "/") {
		if part == "**" {
			for i := 1; i < len(matched); i++ {
				matched[i] = matched[i] || matched[i-1]
			}
			continue
		}
		for i := len(names); i > 0; i-- {
			ok, _ := path.Match(part, names[i-1])
			matched[i] = matched[i-1] && ok
		}
		matched[0] = false
	}
	return matched[len(names)]
}

// ChangedRevisionPaths compares immutable revisions without generating patches or
// collapsing renames. A merge-base comparison requires two commits.
func (s *Service) ChangedRevisionPaths(ctx context.Context, owner, name, base, head string, mergeBase bool) ([]string, error) {
	emptyBase := !mergeBase && (base == "" || base == plumbing.ZeroHash.String())
	if (!emptyBase && !plumbing.IsHash(base)) || !plumbing.IsHash(head) {
		return nil, ErrNotFound
	}
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	var left *object.Tree
	var right *object.Tree
	if mergeBase {
		from, err := repo.CommitObject(plumbing.NewHash(base))
		if err != nil {
			return nil, err
		}
		to, err := repo.CommitObject(plumbing.NewHash(head))
		if err != nil {
			return nil, err
		}
		bases, err := from.MergeBase(to)
		if err != nil {
			return nil, err
		}
		if len(bases) != 0 {
			left, err = bases[0].Tree()
			if err != nil {
				return nil, err
			}
		}
		right, err = to.Tree()
		if err != nil {
			return nil, err
		}
	} else {
		if !emptyBase {
			left, err = revisionTree(repo, plumbing.NewHash(base))
			if err != nil {
				return nil, err
			}
		}
		right, err = revisionTree(repo, plumbing.NewHash(head))
		if err != nil {
			return nil, err
		}
	}
	changes, err := object.DiffTreeWithOptions(ctx, left, right, nil)
	if err != nil {
		return nil, err
	}
	if len(changes) > 20000 {
		return nil, errors.New("too many changed files to evaluate revision paths")
	}
	paths := make([]string, 0, len(changes))
	for _, change := range changes {
		if change.From.Name != "" {
			paths = append(paths, change.From.Name)
		}
		if change.To.Name != "" && change.To.Name != change.From.Name {
			paths = append(paths, change.To.Name)
		}
	}
	return paths, nil
}
