// Package web embeds the built frontend (web/dist) into the binary.
// `make web` regenerates dist with the React build. If the React build hasn't
// been produced yet, a small fallback page is served so the binary still runs.
package web

import (
	"bytes"
	"embed"
	"io/fs"
	"net/http"
	"path"
	"strings"
	"time"
)

//go:embed all:dist
var staticFS embed.FS

const fallbackHTML = `<!doctype html>
<html lang="zh-CN"><head>
<meta charset="utf-8"/><meta name="viewport" content="width=device-width,initial-scale=1"/>
<title>forged</title>
<style>
:root{color-scheme:dark}
html,body{margin:0;height:100%;font-family:ui-sans-serif,system-ui,-apple-system,Helvetica,Arial,sans-serif}
body{display:flex;align-items:center;justify-content:center;background:#0b0c0f;color:#e7e9ee}
main{max-width:560px;padding:32px}
h1{font-size:22px;font-weight:600;letter-spacing:-.01em;margin:0 0 12px}
p{color:#9aa1ad;line-height:1.55;margin:8px 0;font-size:14px}
code{background:#16181d;padding:2px 6px;border-radius:4px;font-size:13px}
</style></head>
<body><main>
<h1>forged is running.</h1>
<p>The web UI hasn't been built yet. From the repo root:</p>
<p><code>make web &amp;&amp; make backend</code></p>
<p>Then re-run <code>./forged serve</code>.</p>
<p>API: <code>/api/auth/login</code> · Git over HTTP: <code>/&lt;owner&gt;/&lt;repo&gt;.git</code> · SSH: port 2222</p>
</main></body></html>
`

var (
	dist     fs.FS
	indexBuf []byte
)

func init() {
	sub, err := fs.Sub(staticFS, "dist")
	if err != nil {
		panic(err)
	}
	dist = sub
	if data, err := fs.ReadFile(sub, "index.html"); err == nil && len(data) > 0 {
		indexBuf = data
	} else {
		indexBuf = []byte(fallbackHTML)
	}
}

// Handler returns an http.HandlerFunc that serves the embedded SPA.
// On 404 it falls back to index.html so client-side routes work.
func Handler() http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		clean := strings.TrimPrefix(path.Clean("/"+r.URL.Path), "/")
		if clean == "" || clean == "." {
			serveIndex(w, r)
			return
		}
		f, err := dist.Open(clean)
		if err != nil {
			serveIndex(w, r)
			return
		}
		defer f.Close()
		stat, err := f.Stat()
		if err != nil || stat.IsDir() {
			serveIndex(w, r)
			return
		}
		if strings.HasPrefix(clean, "assets/") {
			w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
		} else {
			w.Header().Set("Cache-Control", "no-cache")
		}
		rs, ok := f.(readSeeker)
		if !ok {
			data, err := fs.ReadFile(dist, clean)
			if err != nil {
				serveIndex(w, r)
				return
			}
			rs = readSeekerWrap{Reader: bytes.NewReader(data)}
		}
		http.ServeContent(w, r, stat.Name(), stat.ModTime(), rs)
	}
}

func serveIndex(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-cache")
	http.ServeContent(w, r, "index.html", time.Time{}, bytes.NewReader(indexBuf))
}

type readSeeker interface {
	Read(p []byte) (int, error)
	Seek(offset int64, whence int) (int64, error)
}

type readSeekerWrap struct{ *bytes.Reader }

func (r readSeekerWrap) Close() error { return nil }
