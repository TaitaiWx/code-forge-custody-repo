package registry

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

const maxManifestSize = 4 << 20

var (
	errInvalidManifest = errors.New("invalid manifest")
	errMissingBlob     = errors.New("manifest references a missing blob")
)

type manifestDescriptor struct {
	Digest string   `json:"digest"`
	URLs   []string `json:"urls"`
	Data   *[]byte  `json:"data"`
}

type imageManifest struct {
	Config    manifestDescriptor   `json:"config"`
	Layers    []manifestDescriptor `json:"layers"`
	Blobs     []manifestDescriptor `json:"blobs"`
	Manifests []manifestDescriptor `json:"manifests"`
	Subject   manifestDescriptor   `json:"subject"`
	FSLayers  []struct {
		BlobSum string `json:"blobSum"`
	} `json:"fsLayers"`
}

func (m imageManifest) descriptors() []manifestDescriptor {
	refs := m.blobDescriptors()
	return append(refs, m.Manifests...)
}

func (m imageManifest) blobDescriptors() []manifestDescriptor {
	refs := []manifestDescriptor{m.Config}
	refs = append(refs, m.Layers...)
	refs = append(refs, m.Blobs...)
	for _, layer := range m.FSLayers {
		refs = append(refs, manifestDescriptor{Digest: layer.BlobSum})
	}
	return refs
}

func (m imageManifest) localObjects() []store.OCIBlobReference {
	var refs []store.OCIBlobReference
	for _, desc := range m.blobDescriptors() {
		if desc.Digest != "" && len(desc.URLs) == 0 && desc.Data == nil {
			refs = append(refs, store.OCIBlobReference{Digest: desc.Digest, Kind: "blob"})
		}
	}
	for _, child := range m.Manifests {
		if child.Digest != "" && len(child.URLs) == 0 && child.Data == nil {
			refs = append(refs, store.OCIBlobReference{Digest: child.Digest, Kind: "manifest"})
		}
	}
	return refs
}

func (b *BlobStore) canReadOCIObject(ctx context.Context, packageID int64, ref store.OCIBlobReference) (bool, error) {
	found, err := b.st.ReadPackageOCIDigest(ctx, packageID, ref, time.Now().Add(-uploadLifetime))
	if err != nil || found {
		return found, err
	}
	// For upgraded packages, walk only manifests published before the scoped
	// reference index was introduced. Their tag roots already identify the package.
	versions, err := b.st.LegacyOCIManifests(ctx, packageID)
	if err != nil {
		return false, err
	}
	visited := map[store.OCIBlobReference]bool{}
	errFound := errors.New("OCI reference found")
	check := func(obj store.OCIBlobReference) error {
		if obj == ref {
			return errFound
		}
		return nil
	}
	for _, version := range versions {
		var manifest imageManifest
		if version.Metadata == "" {
			manifest, err = b.readManifest(version.Digest)
		} else {
			manifest, err = parseManifest([]byte(version.Metadata))
		}
		if err != nil {
			continue
		}
		err = b.walkOCIObjects(ctx, manifest, visited, check)
		if errors.Is(err, errFound) {
			return true, nil
		}
		if ctx.Err() != nil {
			return false, ctx.Err()
		}
	}
	return false, nil
}

func (b *BlobStore) manifestReferencesForPublish(ctx context.Context, packageID int64, manifest imageManifest) ([]store.OCIBlobReference, error) {
	for _, ref := range manifest.localObjects() {
		allowed, err := b.canReadOCIObject(ctx, packageID, ref)
		if err != nil {
			return nil, err
		}
		if !allowed {
			return nil, fmt.Errorf("%w: %s", errMissingBlob, ref.Digest)
		}
	}
	refs := make([]store.OCIBlobReference, 0)
	err := b.walkOCIObjects(ctx, manifest, map[store.OCIBlobReference]bool{}, func(ref store.OCIBlobReference) error {
		if _, ok := b.HasBlob(ref.Digest); !ok {
			return fmt.Errorf("%w: %s", errMissingBlob, ref.Digest)
		}
		refs = append(refs, ref)
		return nil
	})
	return refs, err
}

func (b *BlobStore) walkOCIObjects(ctx context.Context, manifest imageManifest, visited map[store.OCIBlobReference]bool, visit func(store.OCIBlobReference) error) error {
	for _, ref := range manifest.localObjects() {
		if err := ctx.Err(); err != nil {
			return err
		}
		if visited[ref] {
			continue
		}
		visited[ref] = true
		if err := visit(ref); err != nil {
			return err
		}
		if ref.Kind != "manifest" {
			continue
		}
		child, err := b.readManifest(ref.Digest)
		if err != nil {
			return fmt.Errorf("%w: read child %s: %w", errInvalidManifest, ref.Digest, err)
		}
		if err := b.walkOCIObjects(ctx, child, visited, visit); err != nil {
			return err
		}
	}
	return nil
}

func (b *BlobStore) readManifestReference(desc manifestDescriptor) (imageManifest, error) {
	manifest, err := b.readManifest(desc.Digest)
	if errors.Is(err, os.ErrNotExist) && desc.Data != nil {
		return parseManifest(*desc.Data)
	}
	return manifest, err
}

func parseManifest(body []byte) (imageManifest, error) {
	var manifest *imageManifest
	if err := json.Unmarshal(body, &manifest); err != nil {
		return imageManifest{}, fmt.Errorf("%w: %w", errInvalidManifest, err)
	}
	if manifest == nil {
		return imageManifest{}, errInvalidManifest
	}
	return *manifest, nil
}

func (b *BlobStore) readManifest(digest string) (imageManifest, error) {
	f, size, err := b.ReadBlob(digest)
	if err != nil {
		return imageManifest{}, err
	}
	defer f.Close()
	if size > maxManifestSize {
		return imageManifest{}, fmt.Errorf("%w: exceeds size limit", errInvalidManifest)
	}
	body, err := io.ReadAll(io.LimitReader(f, maxManifestSize+1))
	if err != nil {
		return imageManifest{}, err
	}
	if len(body) > maxManifestSize {
		return imageManifest{}, fmt.Errorf("%w: exceeds size limit", errInvalidManifest)
	}
	return parseManifest(body)
}
