package git

import (
	"bytes"
	"errors"
	"strings"

	"github.com/ProtonMail/go-crypto/openpgp"
	"github.com/ProtonMail/go-crypto/openpgp/clearsign"
	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// CommitSignatureInfo describes a commit's PGP signature, if any.
type CommitSignatureInfo struct {
	Signed       bool   // commit had a `gpgsig` header
	SignatureASC string // ASCII-armored signature block
	SignedData   string // canonical commit text the signature covers
}

// ReadCommitSignature returns signature info for the given commit. If the commit
// is unsigned, `Signed` is false.
func (s *Service) ReadCommitSignature(owner, name, sha string) (*CommitSignatureInfo, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash := plumbing.NewHash(sha)
	commit, err := repo.CommitObject(hash)
	if err != nil {
		return nil, mapErr(err)
	}
	info := &CommitSignatureInfo{}
	if commit.PGPSignature == "" {
		return info, nil
	}
	info.Signed = true
	info.SignatureASC = commit.PGPSignature

	// Canonical signed payload = commit object without the gpgsig header.
	var buf bytes.Buffer
	if err := writeCommitWithoutSig(&buf, commit); err != nil {
		return nil, err
	}
	info.SignedData = buf.String()
	return info, nil
}

// VerifyArmoredSignature verifies a detached PGP signature against signedData
// using the given armored public key. Returns the signer's primary identity
// (usually email) on success.
func VerifyArmoredSignature(signedData, signatureASC, publicKeyASC string) (string, error) {
	keyring, err := openpgp.ReadArmoredKeyRing(strings.NewReader(publicKeyASC))
	if err != nil {
		return "", err
	}
	// commit.PGPSignature looks like "-----BEGIN PGP SIGNATURE----- ... -----END PGP SIGNATURE-----"
	// CheckArmoredDetachedSignature wants the signature reader directly.
	signer, err := openpgp.CheckArmoredDetachedSignature(keyring, strings.NewReader(signedData), strings.NewReader(signatureASC), nil)
	if err != nil {
		return "", err
	}
	if signer == nil || signer.PrimaryKey == nil {
		return "", errors.New("no signer")
	}
	for _, id := range signer.Identities {
		return id.Name, nil
	}
	return signer.PrimaryKey.KeyIdString(), nil
}

// FingerprintFromArmoredKey extracts the long key id (16 hex) and full fingerprint
// from an ASCII-armored public key block. Returns ("", "", "", err) on failure.
// Returns (keyID, fingerprint, primaryEmails, nil) where primaryEmails is comma-separated.
func FingerprintFromArmoredKey(armored string) (string, string, string, error) {
	keys, err := openpgp.ReadArmoredKeyRing(strings.NewReader(armored))
	if err != nil {
		return "", "", "", err
	}
	if len(keys) == 0 {
		return "", "", "", errors.New("no key in keyring")
	}
	pk := keys[0].PrimaryKey
	keyID := pk.KeyIdString()
	fp := strings.ToUpper(hexFingerprint(pk.Fingerprint))
	emails := []string{}
	for _, id := range keys[0].Identities {
		if id.UserId != nil && id.UserId.Email != "" {
			emails = append(emails, id.UserId.Email)
		}
	}
	return keyID, fp, strings.Join(emails, ","), nil
}

func hexFingerprint(fp []byte) string {
	const hex = "0123456789ABCDEF"
	out := make([]byte, len(fp)*2)
	for i, b := range fp {
		out[i*2] = hex[b>>4]
		out[i*2+1] = hex[b&0x0f]
	}
	return string(out)
}

// writeCommitWithoutSig writes the commit object's canonical bytes EXCLUDING
// the gpgsig header — this is exactly what Git considers the signed payload.
func writeCommitWithoutSig(w *bytes.Buffer, c *object.Commit) error {
	w.WriteString("tree " + c.TreeHash.String() + "\n")
	for _, p := range c.ParentHashes {
		w.WriteString("parent " + p.String() + "\n")
	}
	w.WriteString("author " + c.Author.String() + "\n")
	w.WriteString("committer " + c.Committer.String() + "\n")
	w.WriteString("\n")
	w.WriteString(c.Message)
	return nil
}

// silence unused import in some build paths
var _ = clearsign.Encode
