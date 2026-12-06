package store

import (
	"errors"
	"fmt"
	"sync"
	"testing"
)

func TestCreateInitialAdminChoosesExactlyOneAccount(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	start := make(chan struct{})
	results := make(chan error, 4)
	var workers sync.WaitGroup
	for i := range 4 {
		workers.Go(func() {
			<-start
			name := fmt.Sprintf("admin-%d", i)
			_, err := st.CreateInitialAdmin(ctx, name, name+"@example.test", "fixture-password")
			results <- err
		})
	}
	close(start)
	workers.Wait()
	close(results)
	created := 0
	for err := range results {
		switch {
		case err == nil:
			created++
		case !errors.Is(err, ErrSetupComplete):
			t.Fatalf("initialization failed unexpectedly: %v", err)
		}
	}
	count, err := st.CountUsers(ctx)
	if err != nil || created != 1 || count != 1 {
		t.Fatalf("initialization created %d accounts; users=%d, error=%v", created, count, err)
	}
}
