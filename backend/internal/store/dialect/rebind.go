package dialect

import (
	"strconv"
	"strings"
)

// RebindDollar rewrites `?` positional placeholders into Postgres-style
// `$1, $2, ...`, numbered left to right.
//
// The store package (and the handful of raw-SQL call sites in internal/http
// that go through Store.DB()) is written with SQLite's `?` placeholders. Rather
// than duplicate every statement, the Postgres connection wrapper runs each
// query through this function just before it reaches pgx. That keeps one copy
// of every SQL string and makes the placeholder style a property of the
// connection, not of the call site.
//
// The scanner understands enough SQL lexing to avoid rewriting a `?` that is
// not a placeholder:
//   - single-quoted string literals ('what?', with doubled-quote escapes)
//   - double-quoted identifiers ("col?")
//   - dollar-quoted strings ($$...$$, $tag$...$tag$)
//   - line comments (-- why?) and block comments (/* why? */)
//
// Queries containing no `?` are returned unchanged (no allocation).
func RebindDollar(query string) string {
	if strings.IndexByte(query, '?') < 0 {
		return query
	}
	var b strings.Builder
	b.Grow(len(query) + 16)
	n := 0
	i := 0
	for i < len(query) {
		c := query[i]
		switch {
		case c == '\'' || c == '"':
			j := skipQuoted(query, i, c)
			b.WriteString(query[i:j])
			i = j
		case c == '-' && i+1 < len(query) && query[i+1] == '-':
			j := strings.IndexByte(query[i:], '\n')
			if j < 0 {
				j = len(query)
			} else {
				j += i
			}
			b.WriteString(query[i:j])
			i = j
		case c == '/' && i+1 < len(query) && query[i+1] == '*':
			j := strings.Index(query[i+2:], "*/")
			if j < 0 {
				j = len(query)
			} else {
				j += i + 4
			}
			b.WriteString(query[i:j])
			i = j
		case c == '$':
			j := skipDollarQuoted(query, i)
			b.WriteString(query[i:j])
			i = j
		case c == '?':
			n++
			b.WriteByte('$')
			b.WriteString(strconv.Itoa(n))
			i++
		default:
			b.WriteByte(c)
			i++
		}
	}
	return b.String()
}

// skipQuoted returns the index just past the closing quote of the literal
// starting at query[start] (which is the opening quote q). A doubled quote
// inside the literal is an escape, not a terminator. An unterminated literal
// runs to end of input.
func skipQuoted(query string, start int, q byte) int {
	i := start + 1
	for i < len(query) {
		if query[i] == q {
			if i+1 < len(query) && query[i+1] == q {
				i += 2
				continue
			}
			return i + 1
		}
		i++
	}
	return len(query)
}

// skipDollarQuoted handles `$tag$ ... $tag$` bodies. If query[start] does not
// open a dollar-quote (e.g. it is an existing `$1` placeholder) it returns
// start+1 so the caller copies the `$` verbatim and keeps scanning.
func skipDollarQuoted(query string, start int) int {
	j := start + 1
	for j < len(query) && (query[j] == '_' || isAlnum(query[j])) {
		j++
	}
	if j >= len(query) || query[j] != '$' {
		return start + 1
	}
	// $1$ is not a valid tag (tags cannot start with a digit).
	if j > start+1 && query[start+1] >= '0' && query[start+1] <= '9' {
		return start + 1
	}
	tag := query[start : j+1]
	end := strings.Index(query[j+1:], tag)
	if end < 0 {
		return len(query)
	}
	return j + 1 + end + len(tag)
}

func isAlnum(c byte) bool {
	return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')
}
