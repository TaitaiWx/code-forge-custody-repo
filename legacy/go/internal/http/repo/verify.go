package repo

import (
	"net/http"

	"github.com/go-chi/chi/v5"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// verificationDTO reports the result against the currently registered keys.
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
	info, err := h.Git.ReadCommitSignature(repo.OwnerUsername, repo.Name, hash)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	out := verificationDTO{Signed: info.Signed}
	if info.Signed {
		keys, err := h.Store.CommitVerificationKeys(r.Context())
		if err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not load public signing keys")
			return
		}
		for _, key := range keys {
			if signer, err := gitsvc.VerifyArmoredSignature(info.SignedData, info.SignatureASC, key); err == nil {
				out.Verified = true
				out.Signer = signer
				out.Method = "gpg"
				break
			}
		}
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}
