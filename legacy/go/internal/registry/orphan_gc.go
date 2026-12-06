package registry

import (
	"context"
	"errors"
	"fmt"
	"os"
)

// PruneOrphanBlobs sweeps aged blobs under the caller's exclusive blob GC
// lock. Publication uses the same lock so the reference set cannot gain a
// new root or accept a new upload between the scan and unlink.
func (b *BlobStore) PruneOrphanBlobs(ctx context.Context) (seen, removed int64, err error) {
	candidates, err := b.st.FindOrphanedBlobs(ctx)
	if err != nil || len(candidates) == 0 {
		return 0, 0, err
	}
	live, err := b.manifestReachability(ctx)
	if err != nil {
		return int64(len(candidates)), 0, err
	}
	for _, digest := range candidates {
		if err := ctx.Err(); err != nil {
			return int64(len(candidates)), removed, err
		}
		if _, keep := live[digest]; keep {
			continue
		}
		if err := b.removeBlob(ctx, digest); err != nil {
			return int64(len(candidates)), removed, err
		}
		removed++
	}
	return int64(len(candidates)), removed, nil
}

func (b *BlobStore) removeBlob(ctx context.Context, digest string) error {
	path, err := b.blobPath(digest)
	if err != nil {
		return err
	}
	if err := os.Remove(path); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return b.st.DeleteBlob(ctx, digest)
}

func (b *BlobStore) manifestReachability(ctx context.Context) (map[string]struct{}, error) {
	live := make(map[string]struct{})
	visited := make(map[string]struct{})
	err := b.st.VisitOCIManifests(ctx, func(digest, metadata string) error {
		if _, ok := visited[digest]; ok {
			return nil
		}
		var manifest imageManifest
		var err error
		if metadata != "" {
			manifest, err = parseManifest([]byte(metadata))
		} else {
			manifest, err = b.readManifest(digest)
		}
		if err != nil {
			return fmt.Errorf("read OCI manifest %s: %w", digest, err)
		}
		visited[digest] = struct{}{}
		return b.markManifestReferences(ctx, manifest, live, visited)
	})
	return live, err
}

func (b *BlobStore) markManifestReferences(ctx context.Context, manifest imageManifest, live, visited map[string]struct{}) error {
	for _, ref := range manifest.descriptors() {
		live[ref.Digest] = struct{}{}
	}
	live[manifest.Subject.Digest] = struct{}{}
	for _, child := range append(manifest.Manifests, manifest.Subject) {
		if err := ctx.Err(); err != nil {
			return err
		}
		if child.Digest == "" {
			continue
		}
		if _, ok := visited[child.Digest]; ok {
			continue
		}
		childManifest, err := b.readManifestReference(child)
		if errors.Is(err, os.ErrNotExist) {
			// The child can be external or a subject uploaded later.
			continue
		}
		if err != nil {
			return fmt.Errorf("read referenced OCI manifest %s: %w", child.Digest, err)
		}
		visited[child.Digest] = struct{}{}
		if err := b.markManifestReferences(ctx, childManifest, live, visited); err != nil {
			return err
		}
	}
	return nil
}
