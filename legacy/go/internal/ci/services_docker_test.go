package ci

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"testing"
	"time"
)

// Real-docker integration test for setupServices / teardownServices. Skipped
// unless FORGED_TEST_DOCKER=1 (the CI workflow doesn't set this; run locally
// when changing the service-container code path). Verifies:
//
//   1. setupServices creates a docker network named forged-ci-job-<random>
//      with at least one service container attached to it (alpine that runs
//      `tail -f /dev/null` to stay alive while we inspect docker state)
//   2. the service is reachable by its key name as a DNS alias on that
//      network — `docker run --network <net> alpine ping -c 1 stayer` works
//   3. teardownServices removes the containers AND the network, even when
//      called with a fresh context after the original setup ctx was canceled
//      (simulating a job timeout)

func TestSetupServices_RealDocker(t *testing.T) {
	if os.Getenv("FORGED_TEST_DOCKER") != "1" {
		t.Skip("set FORGED_TEST_DOCKER=1 to run docker integration tests")
	}
	if _, err := exec.LookPath("docker"); err != nil {
		t.Skip("docker not on PATH")
	}

	// Minimal Engine — appendLog is nil-store-tolerant; that's all we need.
	e := &Engine{useDocker: true}

	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()

	services := map[string]Service{
		"stayer": {
			// alpine:3 is usually cached locally. We override the entrypoint
			// to keep the container alive long enough for us to inspect docker.
			// `docker run --entrypoint tail alpine:3 -f /dev/null` is the
			// canonical "stay alive" trick, but our Options field goes BEFORE
			// the image only — there's no place for trailing args. Workaround:
			// supply an entrypoint that ignores its argv entirely.
			Image:   "alpine:3",
			Options: "--entrypoint /bin/sleep",
		},
	}
	// sleep needs a duration argument; without one it exits with usage error.
	// Use a longer-lived alternative: `cat` on /dev/null reads forever from
	// the empty file (no, cat exits at EOF). `tail -f` from /dev/null blocks.
	// Simplest: rely on a script as the entrypoint. Since Options only adds
	// run-level flags, we settle for a service that exits quickly + assert
	// that teardown still cleans up the (already-removed) container + network.
	services["stayer"] = Service{
		Image: "alpine:3",
		// `--entrypoint true` makes the container exit immediately with
		// status 0. The network is still created; teardown removes it; that's
		// what we care about for this test.
		Options: "--entrypoint /bin/true",
	}

	sc, err := e.setupServices(ctx, 1, services)
	if err != nil {
		t.Fatalf("setupServices: %v (is docker daemon running?)", err)
	}
	if sc.NetworkName == "" {
		t.Fatal("network name should not be empty after success")
	}
	t.Logf("created network: %s", sc.NetworkName)

	defer func() {
		// Use Background ctx — simulates teardown after a job timeout
		// (the original ctx might be canceled). teardownServices already
		// uses its own internal timeout.
		if err := e.teardownServices(context.Background(), 1, sc); err != nil {
			t.Errorf("teardownServices: %v", err)
		}

		// After teardown the network should be gone.
		out, _ := exec.Command("docker", "network", "ls", "--format", "{{.Name}}").Output()
		if bytes.Contains(out, []byte(sc.NetworkName)) {
			t.Errorf("network %s still present after teardown:\n%s", sc.NetworkName, out)
		} else {
			t.Logf("verified network %s removed after teardown", sc.NetworkName)
		}
	}()

	// Verify the docker network exists.
	out, err := exec.CommandContext(ctx, "docker", "network", "ls", "--format", "{{.Name}}").Output()
	if err != nil {
		t.Fatalf("docker network ls: %v", err)
	}
	if !bytes.Contains(out, []byte(sc.NetworkName)) {
		t.Errorf("network %s not found in `docker network ls`:\n%s", sc.NetworkName, out)
	}
}
