package git

import (
	"bytes"
	"context"
	"errors"
	"io"
	"path/filepath"
	"sort"
	"strings"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// --- Tags ---

type Tag struct {
	Name      string `json:"name"`
	Commit    string `json:"commit"`
	ObjectID  string `json:"object_id"`
	Annotated bool   `json:"annotated"`
	Message   string `json:"message"`
}

func (s *Service) Tags(owner, name string) ([]Tag, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	iter, err := repo.Tags()
	if err != nil {
		return nil, err
	}
	var out []Tag
	err = iter.ForEach(func(ref *plumbing.Reference) error {
		t := Tag{Name: ref.Name().Short(), ObjectID: ref.Hash().String()}
		if obj, err := repo.TagObject(ref.Hash()); err == nil {
			// annotated
			t.Annotated = true
			t.Message = obj.Message
			if commit, err := peelTagCommit(repo, ref.Hash()); err == nil {
				t.Commit = commit.String()
			}
		} else {
			t.Commit = ref.Hash().String()
		}
		out = append(out, t)
		return nil
	})
	sort.Slice(out, func(i, j int) bool { return out[i].Name > out[j].Name })
	return out, err
}

// --- File history (commits that touched a path) ---

// LastPathChange returns the commit that last changed a literal path along
// the first-parent history, including a reversion to earlier file contents.
func (s *Service) LastPathChange(ctx context.Context, owner, name, head, path string) (string, error) {
	if !validObjectID(head) {
		return "", errors.New("invalid workflow revision")
	}
	out, err := queueGit(ctx, s.Path(owner, name), "--literal-pathspecs", "log", "--first-parent", "-1",
		"--format=%H", "--no-show-signature", head, "--", path).Output()
	if err != nil {
		return "", err
	}
	commit := strings.TrimSpace(string(out))
	if !validObjectID(commit) {
		return "", ErrNotFound
	}
	return commit, nil
}

func (s *Service) FileHistory(owner, name, ref, path string, limit int) ([]Commit, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, err
	}
	cleanPath := strings.TrimLeft(path, "/")
	iter, err := repo.Log(&gogit.LogOptions{From: hash, FileName: &cleanPath})
	if err != nil {
		return nil, err
	}
	defer iter.Close()
	var out []Commit
	count := 0
	err = iter.ForEach(func(c *object.Commit) error {
		if count >= limit {
			return io.EOF
		}
		count++
		subject, body := splitCommitMessage(c.Message)
		out = append(out, Commit{
			Hash:      c.Hash.String(),
			Author:    c.Author.Name,
			Email:     c.Author.Email,
			Timestamp: c.Author.When.UTC(),
			Subject:   subject,
			Body:      body,
		})
		return nil
	})
	if err != nil && !errors.Is(err, io.EOF) {
		return nil, err
	}
	return out, nil
}

// --- Blame ---

type BlameLine struct {
	Line      int    `json:"line"`
	Hash      string `json:"hash"`
	Author    string `json:"author"`
	Timestamp string `json:"timestamp"`
	Text      string `json:"text"`
}

func (s *Service) Blame(owner, name, ref, path string) ([]BlameLine, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, err
	}
	commit, err := repo.CommitObject(hash)
	if err != nil {
		return nil, err
	}
	cleanPath := strings.TrimLeft(path, "/")
	br, err := gogit.Blame(commit, cleanPath)
	if err != nil {
		return nil, mapErr(err)
	}
	out := make([]BlameLine, len(br.Lines))
	for i, l := range br.Lines {
		out[i] = BlameLine{
			Line:      i + 1,
			Hash:      l.Hash.String(),
			Author:    l.AuthorName,
			Timestamp: l.Date.UTC().Format("2006-01-02T15:04:05Z"),
			Text:      l.Text,
		}
	}
	return out, nil
}

// --- Language stats (bytes per extension at HEAD) ---

func (s *Service) LanguageStats(owner, name, ref string) (map[string]int64, int64, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, 0, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, 0, err
	}
	commit, err := repo.CommitObject(hash)
	if err != nil {
		return nil, 0, err
	}
	tree, err := commit.Tree()
	if err != nil {
		return nil, 0, err
	}
	stats := map[string]int64{}
	var total int64
	err = tree.Files().ForEach(func(f *object.File) error {
		if f.Size == 0 {
			return nil
		}
		ext := strings.ToLower(filepath.Ext(f.Name))
		lang := languageForExt(ext, f.Name)
		if lang == "" {
			return nil
		}
		stats[lang] += f.Size
		total += f.Size
		return nil
	})
	return stats, total, err
}

// --- isBinary / MIME helpers (used by HTTP blob handler for image preview) ---

func IsLikelyBinary(data []byte) bool {
	if len(data) == 0 {
		return false
	}
	// Check first 512 bytes for NUL or high non-text density.
	end := 512
	if len(data) < end {
		end = len(data)
	}
	nuls := 0
	for i := 0; i < end; i++ {
		if data[i] == 0 {
			nuls++
		}
	}
	if nuls > 0 {
		return true
	}
	// Crude heuristic: too many non-printable, non-utf8-control bytes.
	nonText := 0
	for _, b := range data[:end] {
		if b == '\n' || b == '\r' || b == '\t' || b == '\f' {
			continue
		}
		if b < 0x20 || b == 0x7f {
			nonText++
		}
	}
	return float64(nonText)/float64(end) > 0.30
}

// DetectImageContentType returns a Content-Type if the data looks like one of
// the common web image formats; otherwise "".
func DetectImageContentType(data []byte) string {
	if len(data) < 8 {
		return ""
	}
	switch {
	case bytes.HasPrefix(data, []byte("\x89PNG\r\n\x1a\n")):
		return "image/png"
	case bytes.HasPrefix(data, []byte("GIF87a")) || bytes.HasPrefix(data, []byte("GIF89a")):
		return "image/gif"
	case len(data) >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF:
		return "image/jpeg"
	case bytes.HasPrefix(data, []byte("RIFF")) && len(data) >= 12 && bytes.Equal(data[8:12], []byte("WEBP")):
		return "image/webp"
	case bytes.HasPrefix(bytes.TrimLeft(data, " \t\n\r"), []byte("<svg")) || bytes.HasPrefix(data, []byte("<?xml")) && bytes.Contains(data[:min(len(data), 256)], []byte("<svg")):
		return "image/svg+xml"
	}
	return ""
}

func min(a, b int) int {
	if a < b {
		return a
	}
	return b
}

// languageForExt is a tiny built-in map. Unknown ext returns "".
func languageForExt(ext, name string) string {
	switch ext {
	case ".go":
		return "Go"
	case ".js", ".mjs", ".cjs":
		return "JavaScript"
	case ".ts":
		return "TypeScript"
	case ".tsx":
		return "TSX"
	case ".jsx":
		return "JSX"
	case ".py":
		return "Python"
	case ".rb":
		return "Ruby"
	case ".java":
		return "Java"
	case ".kt":
		return "Kotlin"
	case ".rs":
		return "Rust"
	case ".c":
		return "C"
	case ".cc", ".cpp", ".cxx":
		return "C++"
	case ".h":
		return "C Header"
	case ".hpp", ".hh":
		return "C++ Header"
	case ".cs":
		return "C#"
	case ".swift":
		return "Swift"
	case ".php":
		return "PHP"
	case ".sh", ".bash", ".zsh":
		return "Shell"
	case ".sql":
		return "SQL"
	case ".html", ".htm":
		return "HTML"
	case ".css", ".scss":
		return "CSS"
	case ".md", ".markdown":
		return "Markdown"
	case ".yml", ".yaml":
		return "YAML"
	case ".toml":
		return "TOML"
	case ".json":
		return "JSON"
	case ".xml":
		return "XML"
	case ".vue":
		return "Vue"
	case ".lua":
		return "Lua"
	case ".dart":
		return "Dart"
	case ".scala":
		return "Scala"
	case ".clj", ".cljc":
		return "Clojure"
	case ".ex", ".exs":
		return "Elixir"
	case ".erl":
		return "Erlang"
	case ".hs":
		return "Haskell"
	case ".ml":
		return "OCaml"
	case ".pl", ".pm":
		return "Perl"
	case ".r":
		return "R"
	case ".jl":
		return "Julia"
	case ".zig":
		return "Zig"
	}
	switch strings.ToLower(name) {
	case "dockerfile", "containerfile":
		return "Dockerfile"
	case "makefile", "gnumakefile":
		return "Makefile"
	}
	return ""
}
