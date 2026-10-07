package http

import (
	"testing"
)

// ParseSuggestion is what makes "```suggestion ... ```" blocks actually usable
// — if this parser silently misbehaves, the "Apply suggestion" button on the
// PR Files tab applies the wrong text or no text. These cases were chosen by
// running the existing ParseSuggestion against the kinds of input that real
// reviewers paste.

func TestParseSuggestion(t *testing.T) {
	t.Parallel()
	cases := []struct {
		name string
		in   string
		want string
		ok   bool
	}{
		{
			name: "single-line suggestion",
			in:   "nit: rename this\n\n```suggestion\nfor i, v := range items {\n```",
			want: "for i, v := range items {",
			ok:   true,
		},
		{
			name: "multi-line suggestion (the common case)",
			in:   "use range here\n\n```suggestion\nfor i, v := range items {\n    fmt.Println(i, v)\n}\n```",
			want: "for i, v := range items {\n    fmt.Println(i, v)\n}",
			ok:   true,
		},
		{
			name: "leading explanation + trailing prose are stripped",
			in:   "before\n\n```suggestion\nx := 1\n```\n\nafter",
			want: "x := 1",
			ok:   true,
		},
		{
			name: "no fence → not a suggestion",
			in:   "this is just commentary",
			ok:   false,
		},
		{
			name: "unclosed fence → not a suggestion (avoid silently grabbing rest of body)",
			in:   "```suggestion\nx := 1",
			ok:   false,
		},
		{
			name: "empty body inside fence is allowed (deletes the line)",
			in:   "```suggestion\n\n```",
			want: "",
			ok:   true,
		},
		{
			name: "first suggestion wins when two are present",
			in:   "```suggestion\nfirst\n```\n\nand later\n\n```suggestion\nsecond\n```",
			want: "first",
			ok:   true,
		},
	}

	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			got, ok := ParseSuggestion(c.in)
			if ok != c.ok {
				t.Fatalf("ok = %v, want %v (got value = %q)", ok, c.ok, got)
			}
			if ok && got != c.want {
				t.Errorf("\n got:  %q\n want: %q", got, c.want)
			}
		})
	}
}
