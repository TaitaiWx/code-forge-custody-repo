package auth

import (
	"context"
	"encoding/json"
	"errors"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

const totpChallengeKind = "totp-login"
const TwoFactorTTL = 5 * time.Minute

type pendingTOTPLogin struct {
	UserID         int64
	IP             string
	UserAgent      string
	PasswordDigest string
	Expires        time.Time
	BrowserBinding string
	PasskeyID      int64
}

func (s *Service) stageTOTP(ctx context.Context, pending pendingTOTPLogin) (string, error) {
	payload, err := json.Marshal(pending)
	if err != nil {
		return "", err
	}
	return s.st.SaveAuthChallenge(ctx, totpChallengeKind, pending.BrowserBinding, &pending.UserID, payload, pending.Expires)
}

func (s *Service) consumeTOTP(ctx context.Context, token, browser string) (pendingTOTPLogin, error) {
	var binding string
	if browser != "" {
		binding = store.AuthChallengeKey(browser)
	}
	payload, err := s.st.ConsumeAuthChallenge(ctx, totpChallengeKind, binding, token, time.Now())
	if binding != "" && errors.Is(err, store.ErrNotFound) {
		// Username/password clients can use TOTP without a browser cookie.
		payload, err = s.st.ConsumeAuthChallenge(ctx, totpChallengeKind, "", token, time.Now())
	}
	var pending pendingTOTPLogin
	if err != nil {
		return pending, err
	}
	err = json.Unmarshal(payload, &pending)
	return pending, err
}
