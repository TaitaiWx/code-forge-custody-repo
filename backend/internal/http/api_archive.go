package http

import (
	"errors"
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

// Tarball / zip archive download — the missing piece that makes pnpm / npm /
// yarn `install <forged-url>/tar.gz/<ref>` actually work.
//
// Routes (all GET, all auth-aware: anonymous OK for public repos, PAT-via-
// basic-auth otherwise — matches how git smart-http auth works on this server):
//
//   /:owner/:name/archive/:ref.tar.gz        — GitHub-style
//   /:owner/:name/archive/:ref.zip           — GitHub-style
//   /:owner/:name/tar.gz/:ref                — codeload.github.com-style
//   /:owner/:name/zipball/:ref               — codeload.github.com-style
//   /:owner/:name/tarball/:ref               — codeload.github.com legacy
//
// `:ref` accepts: branch name, tag name, full or short SHA, "HEAD".
//
// Auth model: identical to /repos/{owner}/{name} JSON endpoints. Public repos
// are downloadable by anyone, private repos require either a session cookie or
// `Authorization: Basic <base64(user:pat)>`. The basic-auth path is what
// matters for tooling — pnpm/npm follow the URL with the credentials embedded
// (`https://user:token@forge/owner/name/tar.gz/<sha>`).

// archiveAuth resolves the repo and verifies the caller can read it. Reuses
// the same Basic-auth flow as git smart-http so `pnpm install
// https://user:pat@forge/<owner>/<name>/tar.gz/<sha>` works without any
// additional plumbing on the client side.
func (h *Handler) archiveAuth(w http.ResponseWriter, r *http.Request) (*store.Repo, bool) {
	_, repo, ok := h.authorizeGit(w, r, false)
	return repo, ok
}

// handleArchiveGithubStyle handles /:owner/:name/archive/:ref.tar.gz and .zip.
// The `:ref.tar.gz` form means chi routes us with the suffix INCLUDED in the
// param — we strip it and detect the format.
func (h *Handler) handleArchiveGithubStyle(w http.ResponseWriter, r *http.Request) {
	raw := chi.URLParam(r, "spec")
	ref, format, ok := parseGithubArchiveSpec(raw)
	if !ok {
		http.Error(w, "expected <ref>.tar.gz or <ref>.zip", http.StatusBadRequest)
		return
	}
	repo, ok := h.archiveAuth(w, r)
	if !ok {
		return
	}
	h.streamArchive(w, r, repo, ref, format)
}

// handleArchiveCodeloadStyle handles /:owner/:name/{tar.gz,zipball,tarball}/:ref.
// The format is implied by the URL path segment, which chi captures as a
// separate `:type` param at route registration.
func (h *Handler) handleArchiveCodeloadStyle(w http.ResponseWriter, r *http.Request) {
	typ := chi.URLParam(r, "type")
	ref := chi.URLParam(r, "ref")
	if ref == "" {
		http.Error(w, "missing ref", http.StatusBadRequest)
		return
	}
	var format gitsvc.ArchiveFormat
	switch typ {
	case "tar.gz", "tarball":
		format = gitsvc.ArchiveTarGz
	case "zipball":
		format = gitsvc.ArchiveZip
	default:
		http.Error(w, "unknown archive format", http.StatusBadRequest)
		return
	}
	repo, ok := h.archiveAuth(w, r)
	if !ok {
		return
	}
	h.streamArchive(w, r, repo, ref, format)
}

func (h *Handler) streamArchive(w http.ResponseWriter, r *http.Request, repo *store.Repo, ref string, format gitsvc.ArchiveFormat) {
	// Set headers BEFORE writing any bytes — once Archive starts streaming
	// it's too late to change them. The Content-Disposition mimics GitHub's
	// so download managers + browsers name the file sensibly.
	ext := "tar.gz"
	mime := "application/gzip"
	if format == gitsvc.ArchiveZip {
		ext = "zip"
		mime = "application/zip"
	}
	filename := repo.Name + "-" + sanitizeFilenameRef(ref) + "." + ext
	w.Header().Set("Content-Type", mime)
	w.Header().Set("Content-Disposition", `attachment; filename="`+filename+`"`)
	// Tell intermediaries the body length is unknown but it's a stream — keeps
	// `curl -O` honest about progress.
	w.Header().Set("Transfer-Encoding", "chunked")

	// We can't write an ETag before resolving the ref (we don't know the SHA
	// yet). WriteArchive returns the resolved hash; we'd ideally emit a
	// trailer ETag, but most HTTP clients (curl, pnpm) ignore trailers. So
	// we accept that this endpoint doesn't cache via ETag — clients should
	// pin to immutable SHAs in their dep URLs, which is the npm convention
	// anyway. (Tagging a SHA in the URL is the cache key.)
	_, _, err := h.Git.WriteArchive(repo.OwnerUsername, repo.Name, ref, format, w)
	if err != nil {
		// Status header may already be 200. Only safe response is to truncate
		// the connection; loggers will pick it up.
		if errors.Is(err, gitsvc.ErrNotFound) {
			// If we haven't sent any bytes yet (Archive failed at resolveRef),
			// the response is still pristine; tell the client cleanly.
			http.Error(w, "ref not found", http.StatusNotFound)
			return
		}
		// Mid-stream error: close hijacked connection if possible. Otherwise
		// just log and let net/http terminate the response.
		if h, ok := w.(http.Hijacker); ok {
			if conn, _, err2 := h.Hijack(); err2 == nil {
				_ = conn.Close()
				return
			}
		}
		return
	}
}

// parseGithubArchiveSpec splits "<ref>.tar.gz" or "<ref>.zip" into (ref, format).
// `<ref>` may itself contain dots ("v1.2.3.tar.gz" → ("v1.2.3", tar.gz)).
func parseGithubArchiveSpec(spec string) (ref string, format gitsvc.ArchiveFormat, ok bool) {
	if strings.HasSuffix(spec, ".tar.gz") {
		return strings.TrimSuffix(spec, ".tar.gz"), gitsvc.ArchiveTarGz, true
	}
	if strings.HasSuffix(spec, ".tgz") {
		return strings.TrimSuffix(spec, ".tgz"), gitsvc.ArchiveTarGz, true
	}
	if strings.HasSuffix(spec, ".zip") {
		return strings.TrimSuffix(spec, ".zip"), gitsvc.ArchiveZip, true
	}
	return "", 0, false
}

// sanitizeFilenameRef makes a ref safe for use in a download filename —
// strips slashes (so `refs/heads/main` doesn't try to make a subdirectory)
// and the literal newline + null bytes (defense-in-depth against header
// injection if the ref came from user input).
func sanitizeFilenameRef(ref string) string {
	r := strings.NewReplacer("/", "-", "\\", "-", "\r", "", "\n", "", "\x00", "", `"`, "")
	return r.Replace(ref)
}
