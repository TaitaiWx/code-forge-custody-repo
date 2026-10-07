package repo

import (
	"net/http"

	"github.com/go-chi/chi/v5"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// VerifyCommitSignature: backend cache or fresh check.
type verificationDTO struct {
	Verified bool   `json:"verified"`
	Signed   bool   `json:"signed"`
	Signer   string `json:"signer"`
	Method   string `json:"method"`
}

func (h *Handler) VerifyCommit(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	hash := chi.URLParam(r, "hash")
	if cached, err := h.Store.GetCommitSignature(r.Context(), repo.ID, hash); err == nil {
		httpx.WriteJSON(w, http.StatusOK, verificationDTO{
			Verified: cached.Verified, Signed: cached.Method != "",
			Signer: cached.Signer, Method: cached.Method,
		})
		return
	}
	info, err := h.Git.ReadCommitSignature(repo.OwnerUsername, repo.Name, hash)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	out := verificationDTO{Signed: info.Signed}
	if info.Signed {
		// Try to find a matching key. We try every key any user has uploaded
		// (shared keyring). For multi-tenant deployments you'd scope per repo
		// or by author email — simple keyring is fine for self-host.
		users, _ := h.Store.ListUsers(r.Context())
		var ok bool
		for _, u := range users {
			keys, _ := h.Store.ListGPGKeys(r.Context(), u.ID)
			for _, k := range keys {
				if signer, err := gitsvc.VerifyArmoredSignature(info.SignedData, info.SignatureASC, k.PublicKey); err == nil {
					out.Verified = true
					out.Signer = signer
					out.Method = "gpg"
					ok = true
					break
				}
			}
			if ok {
				break
			}
		}
		_ = h.Store.PutCommitSignature(r.Context(), repo.ID, hash, out.Verified, out.Signer, out.Method)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}
