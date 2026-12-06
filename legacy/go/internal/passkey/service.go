// Package passkey runs WebAuthn ceremonies for the configured browser origin.
package passkey

import (
	"context"
	"crypto/subtle"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net"
	"net/url"
	"strings"
	"time"

	"github.com/go-webauthn/webauthn/protocol"
	wa "github.com/go-webauthn/webauthn/webauthn"

	"github.com/fengwenxuan/forged/internal/store"
)

const (
	registerKind = "passkey-registration"
	loginKind    = "passkey-login"
	ceremonyTTL  = 5 * time.Minute
)

var ErrInvalidProof = errors.New("invalid or expired passkey verification")
var ErrSSORequired = errors.New("this organization requires its single sign-on provider")

type Service struct {
	store  *store.Store
	rp     *wa.WebAuthn
	origin string
}

func New(st *store.Store, publicURL string) *Service {
	u, err := url.Parse(strings.TrimSpace(publicURL))
	if err != nil || u.Hostname() == "" || u.User != nil {
		return nil
	}
	host := strings.ToLower(u.Hostname())
	if (u.Scheme != "https" && (u.Scheme != "http" || host != "localhost")) || net.ParseIP(host) != nil {
		return nil
	}
	origin := u.Scheme + "://" + host
	port := u.Port()
	if port != "" && !(u.Scheme == "https" && port == "443" || u.Scheme == "http" && port == "80") {
		origin += ":" + port
	}
	timeout := wa.TimeoutConfig{Enforce: true, Timeout: ceremonyTTL, TimeoutUVD: ceremonyTTL}
	rp, err := wa.New(&wa.Config{
		RPDisplayName: "Forge", RPID: host, RPOrigins: []string{origin},
		AuthenticatorSelection: protocol.AuthenticatorSelection{UserVerification: protocol.VerificationRequired},
		Timeouts:               wa.TimeoutsConfig{Login: timeout, Registration: timeout},
	})
	if err != nil {
		return nil
	}
	return &Service{store: st, rp: rp, origin: origin}
}

func (s *Service) Origin() string { return s.origin }

type identity struct {
	user        *store.User
	handle      []byte
	credentials wa.Credentials
}

func (i *identity) WebAuthnID() []byte                   { return i.handle }
func (i *identity) WebAuthnName() string                 { return i.user.Username }
func (i *identity) WebAuthnDisplayName() string          { return i.user.Username }
func (i *identity) WebAuthnCredentials() []wa.Credential { return i.credentials }

type registration struct {
	Session      wa.SessionData
	Label        string
	Verification string
}

func (s *Service) BeginRegistration(ctx context.Context, user *store.User, sessionToken, name, verification string) (*protocol.CredentialCreation, string, error) {
	handle, err := s.store.EnsurePasskeyHandle(ctx, user.ID)
	if err != nil {
		return nil, "", err
	}
	keys, err := s.store.ListPasskeys(ctx, user.ID)
	if err != nil {
		return nil, "", err
	}
	if len(keys) >= 10 {
		return nil, "", store.ErrPasskeyLimit
	}
	account := &identity{user: user, handle: handle}
	for _, key := range keys {
		if key.RPID != s.rp.Config.RPID {
			continue
		}
		var credential wa.Credential
		if err := json.Unmarshal([]byte(key.Credential), &credential); err != nil {
			return nil, "", err
		}
		account.credentials = append(account.credentials, credential)
	}
	options, session, err := s.rp.BeginRegistration(account, wa.WithResidentKeyRequirement(protocol.ResidentKeyRequirementRequired),
		wa.WithExclusions(account.credentials.CredentialDescriptors()), wa.WithRegistrationOrigin(s.origin))
	if err != nil {
		return nil, "", err
	}
	payload, err := json.Marshal(registration{
		Session: *session, Label: name, Verification: verification,
	})
	if err != nil {
		return nil, "", err
	}
	token, err := s.store.SaveAuthChallenge(ctx, registerKind, s.binding(sessionToken), &user.ID, payload, session.Expires)
	return options, token, err
}

func (s *Service) FinishRegistration(ctx context.Context, user *store.User, sessionToken, token string, response []byte) (store.Passkey, error) {
	payload, err := s.consume(ctx, registerKind, sessionToken, token)
	if err != nil {
		return store.Passkey{}, err
	}
	var saved registration
	if err := json.Unmarshal(payload, &saved); err != nil {
		return store.Passkey{}, err
	}
	handle, err := s.store.PasskeyHandle(ctx, user.ID)
	if err != nil {
		return store.Passkey{}, err
	}
	parsed, err := protocol.ParseCredentialCreationResponseBytes(response)
	if err != nil {
		return store.Passkey{}, ErrInvalidProof
	}
	credential, err := s.rp.CreateCredential(&identity{user: user, handle: handle}, saved.Session, parsed)
	if err != nil || len(credential.ID) == 0 {
		return store.Passkey{}, ErrInvalidProof
	}
	encoded, err := json.Marshal(credential)
	if err != nil {
		return store.Passkey{}, err
	}
	key, err := s.store.CreatePasskey(ctx, store.Passkey{
		UserID: user.ID, RPID: s.rp.Config.RPID, Name: saved.Label,
		CredentialID: base64.RawURLEncoding.EncodeToString(credential.ID), Credential: string(encoded),
	}, sessionToken, saved.Verification)
	if errors.Is(err, store.ErrNotFound) {
		return store.Passkey{}, ErrInvalidProof
	}
	return key, err
}

func (s *Service) BeginLogin(ctx context.Context, browserToken string) (*protocol.CredentialAssertion, string, error) {
	options, session, err := s.rp.BeginDiscoverableLogin(wa.WithUserVerification(protocol.VerificationRequired), wa.WithLoginOrigin(s.origin))
	if err != nil {
		return nil, "", err
	}
	payload, err := json.Marshal(session)
	if err != nil {
		return nil, "", err
	}
	token, err := s.store.SaveAuthChallenge(ctx, loginKind, s.binding(browserToken), nil, payload, session.Expires)
	return options, token, err
}

func (s *Service) FinishLogin(ctx context.Context, browserToken, token string, response []byte) (*store.User, int64, error) {
	payload, err := s.consume(ctx, loginKind, browserToken, token)
	if err != nil {
		return nil, 0, err
	}
	var session wa.SessionData
	if err := json.Unmarshal(payload, &session); err != nil {
		return nil, 0, err
	}
	parsed, err := protocol.ParseCredentialRequestResponseBytes(response)
	if err != nil {
		return nil, 0, ErrInvalidProof
	}
	// The discovery callback returns only the active account and credential
	// that match the authenticator's opaque handle and credential ID.
	var key store.Passkey
	var account *identity
	var lookupErr error
	_, credential, err := s.rp.ValidatePasskeyLogin(func(rawID, handle []byte) (wa.User, error) {
		key, account, lookupErr = s.resolve(ctx, rawID, handle)
		return account, lookupErr
	}, session, parsed)
	if lookupErr != nil && !errors.Is(lookupErr, ErrInvalidProof) {
		return nil, 0, lookupErr
	}
	if err != nil || credential == nil || credential.Authenticator.CloneWarning && !credential.Flags.BackupEligible {
		return nil, 0, ErrInvalidProof
	}
	policy, err := s.store.EffectivePoliciesForUser(ctx, account.user.ID)
	if err != nil {
		return nil, 0, err
	}
	if policy != nil && policy.RequireSSO {
		return nil, 0, ErrSSORequired
	}
	encoded, err := json.Marshal(credential)
	if err != nil {
		return nil, 0, err
	}
	if err := s.store.RecordPasskeyUse(ctx, key, string(encoded)); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			return nil, 0, ErrInvalidProof
		}
		return nil, 0, err
	}
	return account.user, key.ID, nil
}

func (s *Service) resolve(ctx context.Context, rawID, handle []byte) (store.Passkey, *identity, error) {
	key, err := s.store.PasskeyByCredential(ctx, s.rp.Config.RPID, base64.RawURLEncoding.EncodeToString(rawID))
	if errors.Is(err, store.ErrNotFound) {
		return key, nil, ErrInvalidProof
	}
	if err != nil {
		return key, nil, err
	}
	knownHandle, err := s.store.PasskeyHandle(ctx, key.UserID)
	if errors.Is(err, store.ErrNotFound) || err == nil && subtle.ConstantTimeCompare(handle, knownHandle) != 1 {
		return key, nil, ErrInvalidProof
	}
	if err != nil {
		return key, nil, err
	}
	user, err := s.store.GetActiveUserByID(ctx, key.UserID)
	if errors.Is(err, store.ErrNotFound) {
		return key, nil, ErrInvalidProof
	}
	if err != nil {
		return key, nil, err
	}
	var credential wa.Credential
	if err := json.Unmarshal([]byte(key.Credential), &credential); err != nil {
		return key, nil, err
	}
	return key, &identity{user: user, handle: knownHandle, credentials: wa.Credentials{credential}}, nil
}

func (s *Service) binding(token string) string {
	return store.AuthChallengeKey(s.origin + "\x00" + token)
}

func (s *Service) consume(ctx context.Context, kind, binding, token string) ([]byte, error) {
	payload, err := s.store.ConsumeAuthChallenge(ctx, kind, s.binding(binding), token, time.Now())
	if errors.Is(err, store.ErrNotFound) {
		return nil, ErrInvalidProof
	}
	return payload, err
}
