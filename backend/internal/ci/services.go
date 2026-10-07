package ci

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"log/slog"
	"os/exec"
	"strings"
	"time"
)

// servicesContext is the bookkeeping for a single job's service-container
// network + sidecar containers. setupServices returns one of these; the
// caller MUST call Teardown when the job is done (success, failure, or
// timeout) to release docker resources.
//
// All operations are best-effort and never fail the calling job — a service
// teardown error is logged but does not change the job's exit status. The
// "container is gone before we tried to remove it" failure mode is common
// (e.g., after a docker daemon restart) and not worth a non-zero exit.
type servicesContext struct {
	NetworkName    string   // "forged-ci-job-<random>"
	ContainerNames []string // service container IDs in start order
}

// setupServices creates a docker network and starts every entry in `services`
// as a sidecar container on it. The main job's runStep is expected to attach
// to the same network (passed via ctx.NetworkName).
//
// Pre-conditions:
//   - useDocker is true. (The caller must skip this entirely in exec mode and
//     log a warning; we panic-check here so a bad path can't silently swallow
//     the user's intent.)
//   - docker is on $PATH (checked once at engine init).
//
// On any error during setup, partially-started containers are torn down before
// returning, so the caller never has to deal with cleanup.
func (e *Engine) setupServices(ctx context.Context, jobID int64, services map[string]Service) (*servicesContext, error) {
	if !e.useDocker {
		// Programming error: the caller should have filtered out the services
		// case before invoking this function. Panic so it shows up loudly in
		// tests; this branch is unreachable in production.
		panic("ci.setupServices called in exec mode")
	}
	if len(services) == 0 {
		return &servicesContext{}, nil
	}

	sc := &servicesContext{NetworkName: "forged-ci-job-" + randomToken(6)}

	// 1. Create a job-scoped bridge network. Containers attached to this
	//    network resolve each other by name, exactly like GitHub Actions'
	//    services do. Other jobs can't see them.
	createNet := exec.CommandContext(ctx, "docker", "network", "create", sc.NetworkName)
	if out, err := createNet.CombinedOutput(); err != nil {
		return nil, fmt.Errorf("create network: %w: %s", err, strings.TrimSpace(string(out)))
	}

	e.appendLog(ctx, jobID, "system", fmt.Sprintf("==> services: created network %s", sc.NetworkName))

	for name, spec := range services {
		if spec.Image == "" {
			_ = e.teardownServices(ctx, jobID, sc)
			return nil, fmt.Errorf("service %q: image required", name)
		}
		args := []string{
			"run", "--detach", "--rm",
			"--network", sc.NetworkName,
			"--network-alias", name, // primary DNS handle inside the network
			"--name", sc.NetworkName + "-" + name, // unique host-wide name for cleanup
		}
		for k, v := range spec.Env {
			args = append(args, "-e", k+"="+v)
		}
		for _, p := range spec.Ports {
			args = append(args, "-p", p)
		}
		if spec.Options != "" {
			// Split on whitespace. We deliberately do NOT support shell-style
			// quoting here — keep workflow YAML easy to audit; complex options
			// should land as proper Service fields above.
			for _, o := range strings.Fields(spec.Options) {
				args = append(args, o)
			}
		}
		args = append(args, spec.Image)

		runCmd := exec.CommandContext(ctx, "docker", args...)
		out, err := runCmd.CombinedOutput()
		if err != nil {
			_ = e.teardownServices(ctx, jobID, sc)
			return nil, fmt.Errorf("start service %q (%s): %w: %s", name, spec.Image, err, strings.TrimSpace(string(out)))
		}
		containerID := strings.TrimSpace(string(out))
		sc.ContainerNames = append(sc.ContainerNames, containerID)
		e.appendLog(ctx, jobID, "system", fmt.Sprintf("==> services: started %s (image=%s, id=%s)", name, spec.Image, containerID[:12]))

		// We deliberately do NOT poll for service readiness here. Different
		// services have different "ready" signals — postgres has pg_isready,
		// redis has PING, mysql has SELECT 1, etc. Encoding readiness checks
		// in the engine would bloat it forever. Users do `until pg_isready;
		// do sleep 0.2; done` in their first step instead. (GitHub Actions
		// has the same behavior: services come up, jobs wait themselves.)
	}

	// Brief settle so service containers move past "starting" before the main
	// container tries to dial them. 200ms is empirically enough for the
	// docker daemon to commit the network attachment without measurably
	// slowing the job.
	time.Sleep(200 * time.Millisecond)

	return sc, nil
}

// teardownServices removes every container started by setupServices and then
// the network. Errors are logged but never returned — there is no rational
// caller behavior for "teardown failed". Best-effort always.
func (e *Engine) teardownServices(ctx context.Context, jobID int64, sc *servicesContext) error {
	if sc == nil || sc.NetworkName == "" {
		return nil
	}
	// Use Background ctx so we tear down even when the job's ctx was canceled
	// by a timeout — that's the case where teardown matters MOST. Apply a
	// short hard limit so a docker hang can't pin the engine.
	tctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	for _, id := range sc.ContainerNames {
		out, err := exec.CommandContext(tctx, "docker", "rm", "-f", id).CombinedOutput()
		if err != nil {
			slog.Warn("ci: service container teardown failed",
				"job", jobID, "container", id, "err", err, "out", strings.TrimSpace(string(out)))
		}
	}
	if out, err := exec.CommandContext(tctx, "docker", "network", "rm", sc.NetworkName).CombinedOutput(); err != nil {
		// "network not found" after a forced docker daemon restart is normal
		// and not worth alarming about.
		slog.Warn("ci: service network teardown failed",
			"job", jobID, "network", sc.NetworkName, "err", err, "out", strings.TrimSpace(string(out)))
	}
	return nil
}

// randomToken returns 2*n hex chars from crypto/rand. Used to keep service
// network names unique across concurrent jobs without coordinating state.
func randomToken(n int) string {
	b := make([]byte, n)
	if _, err := rand.Read(b); err != nil {
		// rand.Read failing is essentially "the kernel is broken"; falling
		// back to a deterministic value still lets the job run.
		return fmt.Sprintf("%dx", time.Now().UnixNano())
	}
	return hex.EncodeToString(b)
}
