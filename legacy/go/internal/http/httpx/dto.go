package httpx

import (
	"github.com/fengwenxuan/forged/internal/store"
)

type MeResp struct {
	ID            int64  `json:"id"`
	Username      string `json:"username"`
	Email         string `json:"email"`
	IsAdmin       bool   `json:"is_admin"`
	EmailVerified bool   `json:"email_verified"`
}

// --- PR review comments (inline diff comments) ---

type ReviewDTO struct {
	ID        int64  `json:"id"`
	Author    string `json:"author"`
	File      string `json:"file"`
	Line      int    `json:"line"`
	StartLine int    `json:"start_line,omitempty"`
	Side      string `json:"side"`
	Body      string `json:"body"`
	CreatedAt string `json:"created_at"`
	// Migration 0020 fields. Omitted from JSON when zero so older clients see
	// the same shape they always saw.
	ReviewID   int64  `json:"review_id,omitempty"`
	ResolvedAt string `json:"resolved_at,omitempty"`
	ResolvedBy int64  `json:"resolved_by,omitempty"`
}

func ToReviewDTO(c *store.ReviewComment) ReviewDTO {
	d := ReviewDTO{
		ID: c.ID, Author: c.AuthorName, File: c.File, Line: c.Line, StartLine: c.StartLine,
		Side: c.Side, Body: c.Body,
		CreatedAt:  c.CreatedAt.Format("2006-01-02T15:04:05Z"),
		ReviewID:   c.ReviewID,
		ResolvedBy: c.ResolvedBy,
	}
	if !c.ResolvedAt.IsZero() {
		d.ResolvedAt = c.ResolvedAt.Format("2006-01-02T15:04:05Z")
	}
	return d
}

type PRCommentDTO struct {
	ID        int64  `json:"id"`
	Author    string `json:"author"`
	Body      string `json:"body"`
	CreatedAt string `json:"created_at"`
}

type AddCommentReq struct {
	Body string `json:"body"`
}

type RepoDTO struct {
	ID            int64  `json:"id"`
	Owner         string `json:"owner"`
	Name          string `json:"name"`
	Description   string `json:"description"`
	IsPrivate     bool   `json:"is_private"`
	IsArchived    bool   `json:"is_archived"`
	WikiEnabled   bool   `json:"wiki_enabled"`
	ParentID      *int64 `json:"parent_id"`
	DefaultBranch string `json:"default_branch"`
	UpdatedAt     string `json:"updated_at"`
}

func ToRepoDTO(r *store.Repo) RepoDTO {
	return RepoDTO{
		ID:            r.ID,
		Owner:         r.OwnerUsername,
		Name:          r.Name,
		Description:   r.Description,
		IsPrivate:     r.IsPrivate,
		IsArchived:    r.IsArchived,
		WikiEnabled:   r.WikiEnabled,
		ParentID:      r.ParentID,
		DefaultBranch: r.DefaultBranch,
		UpdatedAt:     r.UpdatedAt.Format("2006-01-02T15:04:05Z"),
	}
}
