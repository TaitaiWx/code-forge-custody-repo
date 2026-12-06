package repo

import (
	"testing"
)

// ---------------- PR template frontmatter parser ----------------

func TestParseTemplateFrontmatter_NoFrontmatter(t *testing.T) {
	t.Parallel()
	name, title := parseTemplateFrontmatter([]byte("just markdown body"))
	if name != "" || title != "" {
		t.Errorf("no frontmatter: name=%q title=%q", name, title)
	}
}

func TestParseTemplateFrontmatter_NameAndTitle(t *testing.T) {
	t.Parallel()
	body := []byte("---\nname: Bug Report\ntitle: \"[BUG]\"\n---\nBody here")
	name, title := parseTemplateFrontmatter(body)
	if name != "Bug Report" {
		t.Errorf("name: %q", name)
	}
	if title != "[BUG]" {
		t.Errorf("title: %q", title)
	}
}

func TestParseTemplateFrontmatter_NoClosingDashes(t *testing.T) {
	t.Parallel()
	body := []byte("---\nname: never closed\n")
	name, title := parseTemplateFrontmatter(body)
	if name != "" || title != "" {
		t.Errorf("no close: name=%q title=%q", name, title)
	}
}

func TestParseTemplateFrontmatter_QuotedValues(t *testing.T) {
	t.Parallel()
	body := []byte("---\nname: 'Single Quoted'\ntitle: \"Double Quoted\"\n---\n")
	name, title := parseTemplateFrontmatter(body)
	if name != "Single Quoted" {
		t.Errorf("single-quoted name: %q", name)
	}
	if title != "Double Quoted" {
		t.Errorf("double-quoted title: %q", title)
	}
}
