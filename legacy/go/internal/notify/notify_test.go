package notify

import (
	"testing"
)

func TestExtractMentions(t *testing.T) {
	cases := []struct {
		body string
		want []string
	}{
		{"hi @alice and @bob", []string{"alice", "bob"}},
		{"@alice mentioned at start", []string{"alice"}},
		{"email me at user@example.com", nil},              // email, not a mention
		{"please cc @Alice and @ALICE", []string{"alice"}}, // dedup case-insensitive
		{"hello @alice-bot @x_y_z @too-many-dashes-1", []string{"alice-bot", "x_y_z", "too-many-dashes-1"}},
		{"backtick `@notamention` should still match", []string{"notamention"}}, // we don't parse code spans
		{"@1leadingdigit not allowed", nil},                                     // must start with letter
	}
	for _, c := range cases {
		got := ExtractMentions(c.body)
		if len(got) != len(c.want) {
			t.Errorf("body %q: want %v, got %v", c.body, c.want, got)
			continue
		}
		for i, w := range c.want {
			if got[i] != w {
				t.Errorf("body %q [%d]: want %q got %q", c.body, i, w, got[i])
			}
		}
	}
}
