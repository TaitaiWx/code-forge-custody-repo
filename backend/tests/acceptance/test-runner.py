#!/usr/bin/env python3
"""Exercise Rust Forge and its Rust Runner with a local Docker daemon on Linux.

Set FORGED_TEST_RUNNER_POSTGRES_URL to a dedicated empty PostgreSQL test database.
"""

from contextlib import contextmanager
import http.cookiejar
import ipaddress
import json
import os
from pathlib import Path
import secrets
import select
import socket
from socketserver import BaseRequestHandler, ThreadingTCPServer
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPCookieProcessor, ProxyHandler, Request, build_opener


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = r"""
name: runner integration
on: [push]
jobs:
  build:
    runs-on: [self-hosted]
    image: alpine:3.24
    steps:
      - run: |
          echo 'runner is executing'
          touch .forged-job-running
          timeout 45 sh -c 'until test -f .forged-job-resume; do sleep 1; done'
          grep -qx "$FORGED_COMMIT" .git/HEAD
          test "$(cat README.md)" = "assigned source"
          test "$WORKER_SECRET" = "runner-redaction-test-secret"
          printf 'masked=%s\n' "$WORKER_SECRET"
          echo 'external job completed'
        env:
          WORKER_SECRET: ${{ secrets.WORKER_SECRET }}
"""

QUEUE_WORKFLOW = r"""
name: merge queue validation
on: [merge_queue]
jobs:
  validate:
    runs-on: [self-hosted]
    image: python:3.13-alpine
    steps:
      - run: |
          test -f candidate.txt
          test "$WORKER_SECRET" != "runner-redaction-test-secret"
          echo 'target workflow validated the merge result'
          python3 - <<'PY'
          import json, os
          from urllib.request import Request, urlopen
          dependency_report = {"results": [{"packages": [{"package": {
              "name": "runner-dependency-sample", "version": "1.0.0", "ecosystem": "npm",
          }}]}]}
          req = Request(os.environ["FORGED_API_BASE"] + "/api/ci/dependency-report", method="PUT",
                        headers={"Authorization": "Bearer " + os.environ["FORGED_JOB_TOKEN"],
                                 "Content-Type": "application/json"},
                        data=json.dumps(dependency_report).encode())
          with urlopen(req, timeout=10) as response:
              assert response.status == 201
          PY
        env:
          WORKER_SECRET: ${{ secrets.WORKER_SECRET }}
"""

CACHE_WORKFLOW = r"""
name: workflow cache
on: [push]
jobs:
  build:
    runs-on: [self-hosted]
    image: alpine:3.24
    steps:
      - id: deps
        uses: actions/cache@v4
        with:
          path: |
            dependency-data
            ~/.forge-dependency-data
          key: ${{ runner.os }}-${{ runner.arch }}-deps-${{ hashFiles('*.lock', '**/workspace.lock') }}
          restore-keys: ${{ runner.os }}-${{ runner.arch }}-deps-
      - if: steps.deps.outputs.cache-hit != 'true'
        run: |
          if [ -f dependency-data/index ]; then
            test "$(cat dependency-data/index)" = "worktree cache sample"
            test "$(cat "$HOME/.forge-dependency-data/index")" = "home cache sample"
            echo 'cache fallback restored'
          else
            mkdir -p dependency-data "$HOME/.forge-dependency-data"
            printf 'worktree cache sample\n' > dependency-data/index
            printf 'home cache sample\n' > "$HOME/.forge-dependency-data/index"
            echo 'cache populated'
          fi
      - if: steps.deps.outputs.cache-hit == 'true'
        run: |
          test "${{ steps.deps.outputs.cache-hit }}" = "true"
          test "$(cat dependency-data/index)" = "worktree cache sample"
          test "$(cat "$HOME/.forge-dependency-data/index")" = "home cache sample"
          echo 'cache exact hit restored'
      - run: test ! -f fail-cache-job
"""


def docker_bridge_address():
    network, = json.loads(subprocess.check_output(["docker", "network", "inspect", "bridge"]))
    for config in network.get("IPAM", {}).get("Config", []):
        gateway = config.get("Gateway", "")
        try:
            address = ipaddress.IPv4Address(gateway)
        except ipaddress.AddressValueError:
            continue
        if not address.is_unspecified and not address.is_loopback:
            return str(address)
    raise RuntimeError("Runner integration requires a local Docker bridge with an IPv4 gateway")


@contextmanager
def bridge_job_api(bridge, control_port):
    # The Runner registration token stays on the loopback control connection.
    # Only the job's API URL is reached through the Docker bridge.
    class Relay(BaseRequestHandler):
        def handle(self):
            try:
                with socket.create_connection(("127.0.0.1", control_port), timeout=10) as upstream:
                    peers = {self.request: upstream, upstream: self.request}
                    while peers:
                        readable, _, _ = select.select(peers, [], [], 60)
                        if not readable:
                            return
                        for source in readable:
                            destination = peers[source]
                            data = source.recv(65536)
                            if data:
                                destination.sendall(data)
                            else:
                                del peers[source]
                                destination.shutdown(socket.SHUT_WR)
            except OSError:
                # A disconnect is reported to the container through the closed socket.
                return

    with ThreadingTCPServer((bridge, 0), Relay) as server:
        server.daemon_threads = True
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://{bridge}:{server.server_address[1]}"
        finally:
            server.shutdown()
            worker.join()


def port():
    with socket.socket() as handle:
        handle.bind(("127.0.0.1", 0))
        return handle.getsockname()[1]


def until(fn, timeout=30):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        result = fn()
        if result:
            return result
        time.sleep(0.2)
    raise RuntimeError("timed out waiting for " + fn.__name__)


def main():
    forged = os.environ.get("FORGED_BIN", str(ROOT / "forged"))
    runner = os.environ.get("FORGED_RUNNER_BIN", str(ROOT / "forged-runner"))
    bridge = docker_bridge_address()
    env = {k: v for k, v in os.environ.items() if not k.startswith("FORGED_")}
    env.update(
        FORGED_DB_DRIVER="sqlite", FORGED_CI_DOCKER="false",
        FORGED_CI_REQUIRE_EXTERNAL_RUNNER="true", FORGED_BACKUP_SCHEDULE_HOURS="0",
        FORGED_REPOSITORY_LAYOUT="id", FORGED_CI_WORKERS="1", FORGED_CI_PROTECT_SECRETS="true",
        GIT_TERMINAL_PROMPT="0", GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
        NO_PROXY="127.0.0.1", no_proxy="127.0.0.1",
    )
    if postgres_url := os.environ.get("FORGED_TEST_RUNNER_POSTGRES_URL"):
        env.update(FORGED_DB_DRIVER="postgres", FORGED_DATABASE_URL=postgres_url)
    with tempfile.TemporaryDirectory(prefix="forged-runner-test-") as temp:
        root = Path(temp).resolve()
        probe = root / "mount-probe"
        probe.mkdir()
        (probe / "marker").touch()
        observed = subprocess.run([
            "docker", "run", "--rm", "--network", "none", "--mount",
            f"type=bind,source={probe},target=/probe,readonly", "alpine:3.24",
            "sh", "-ec", "test -f /probe/marker",
        ], env=env, capture_output=True, text=True, timeout=60)
        if observed.returncode:
            raise RuntimeError(
                "Runner integration could not mount its test workspace in Docker. "
                "Run the acceptance test where the Docker daemon can read the same workspace path.\n"
                + observed.stderr.strip()
            )
        data = root / "data"
        checkout = root / "source"
        worker_dir = root / "external-runner"
        checkout.mkdir()
        password = secrets.token_hex(16)
        subprocess.run(
            [forged, "--data-dir", str(data), "init", "--admin", "admin", "--password-stdin"],
            input=password + "\n", text=True, env=env, check=True,
            stdout=subprocess.DEVNULL,
        )
        http_port = port()
        base = f"http://127.0.0.1:{http_port}"
        cookies = http.cookiejar.CookieJar()
        opener = build_opener(ProxyHandler({}), HTTPCookieProcessor(cookies))

        def api(path, data=None, method=None, actor=None):
            browser, session_cookies = actor if actor is not None else (opener, cookies)
            headers = {}
            if data is not None:
                headers["Content-Type"] = "application/json"
                token = next((x.value for x in session_cookies if x.name == "forged_csrf"), "")
                headers["X-CSRF-Token"] = token
            req = Request(base + path, headers=headers, method=method,
                          data=None if data is None else json.dumps(data).encode())
            try:
                with browser.open(req, timeout=6) as resp:
                    if resp.status == 204:
                        return None
                    return json.load(resp)
            except HTTPError as err:
                raise RuntimeError(f"{path}: HTTP {err.code}") from err

        def ready():
            try:
                health = api("/api/health")
                if health.get("runtime") != "rust":
                    raise RuntimeError("Runner integration requires the Rust Forge binary")
                return health.get("status") == "ok" and health.get("db") is True
            except (URLError, ConnectionError):
                return None

        def wait_for_runner_metrics(*, queued, online):
            expected = {
                "forged_ci_runner_queued_jobs": str(queued),
                "forged_ci_runners_online": str(online),
            }
            actual = {}

            def matches():
                actual.clear()
                with opener.open(base + "/metrics", timeout=6) as response:
                    for line in response.read().decode().splitlines():
                        name, _, value = line.partition(" ")
                        if name in expected:
                            actual[name] = value
                missing = expected.keys() - actual.keys()
                if missing:
                    raise RuntimeError(f"Forge metrics response is missing {sorted(missing)}")
                return actual == expected

            try:
                # Database-backed scrape values are cached for ten seconds.
                until(matches, timeout=20)
            except RuntimeError as error:
                raise RuntimeError(f"runner metrics {actual}, expected {expected}") from error

        def git(*args):
            result = subprocess.run(
                ["git", *args], cwd=checkout, env=env, capture_output=True,
            )
            if result.returncode != 0:
                raise RuntimeError(f"git {args[0]} failed in the acceptance checkout")
            return result.stdout.decode()

        log_path = root / "server.log"
        def boot(server_log, listen_http=http_port):
            return subprocess.Popen(
                [forged, "--data-dir", str(data), "serve", "--http", f"127.0.0.1:{listen_http}",
                 "--no-ssh"], env=env, stdout=server_log, stderr=subprocess.STDOUT,
            )

        def start_runner(token_file, job_api=None):
            args = [runner, "--server", base, "--token-file", str(token_file), "--work-dir", str(worker_dir), "--once"]
            if job_api:
                args += ["--job-api-url", job_api]
            return subprocess.Popen(args, env=env)

        def terminate(process):
            if process is None or process.poll() is not None:
                return
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()

        with log_path.open("a") as server_log:
            server = boot(server_log)
            worker = None
            peer = None
            try:
                until(ready)
                api("/api/auth/login", {"username": "admin", "password": password})
                repo = api("/api/repos", {"name": "runner-test", "is_private": True})
                repo_api = "/api/repos/admin/runner-test"
                api(repo_api + "/secrets", {"name": "WORKER_SECRET", "value": "runner-redaction-test-secret"}, method="PUT")
                created = api("/api/runners", {"name": "docker-test", "scope": "repo",
                                               "repo_id": repo["id"], "labels": ["self-hosted"]})
                token_file = root / "runner.token"
                token_file.write_text(created["token"])
                token_file.chmod(0o600)
                git("init", "-qb", "main")
                (checkout / "README.md").write_text("assigned source\n")
                (checkout / ".forge").mkdir()
                (checkout / ".forge" / "workflow.yaml").write_text(WORKFLOW)
                git("add", ".")
                git("-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
                    "-c", "commit.gpgsign=false", "commit", "-qm", "Run on external worker")
                remote = f"http://admin:{password}@127.0.0.1:{http_port}/admin/runner-test.git"
                git("push", "-q", remote, "main")

                def queued_job():
                    pipelines = api(repo_api + "/pipelines")
                    if pipelines:
                        details = api(repo_api + f"/pipelines/{pipelines[0]['id']}")
                        job = next((j for j in details["jobs"] if j["status"] == "queued-external"), None)
                        if job:
                            return pipelines[0]["id"], job["id"]
                        if details["pipeline"]["status"] in ("success", "failure", "canceled"):
                            raise RuntimeError(f"pipeline ended before runner claim: {details}")
                    return None

                pipeline_id, job_id = until(queued_job)
                wait_for_runner_metrics(queued=1, online=0)
                protection = api(repo_api + "/protections", {"pattern": "main", "require_pr": True,
                                 "required_approvals": 1, "block_force_push": True, "block_deletion": True})
                worker = start_runner(token_file)

                def paused_job():
                    lines = api(repo_api + f"/jobs/{job_id}/logs")
                    if any(line["line"] == "runner is executing" for line in lines):
                        return next(worker_dir.glob(".forged-runner-*/jobs/forge-job-*/checkout/.forged-job-running"), None)
                    return None

                marker = until(paused_job, timeout=120)
                wait_for_runner_metrics(queued=0, online=1)
                terminate(server)
                server = boot(server_log)
                until(ready)
                marker.with_name(".forged-job-resume").touch()
                if worker.wait(timeout=120) != 0:
                    raise RuntimeError("runner exited unsuccessfully after Forge restarted")

                def terminal():
                    details = api(repo_api + f"/pipelines/{pipeline_id}")
                    state = details["pipeline"]["status"]
                    return details if state in ("success", "failure", "canceled") else None

                result = until(terminal)
                lines = [log["line"] for log in api(repo_api + f"/jobs/{job_id}/logs")]
                if (result["pipeline"]["status"] != "success"
                        or result["jobs"][0]["status"] != "success"
                        or "external job completed" not in lines
                        or "masked=***" not in lines
                        or any("runner-redaction-test-secret" in line for line in lines)):
                    raise RuntimeError(f"unexpected runner result: {result}; logs: {lines}")
                with opener.open(base + repo_api + f"/jobs/{job_id}/logs/stream", timeout=8) as response:
                    stream = response.read().decode()
                if "external job completed" not in stream or "event: end" not in stream or "runner-redaction-test-secret" in stream:
                    raise RuntimeError("runner log stream lost persisted or redacted output")
                print(f"Docker runner verified ({env['FORGED_DB_DRIVER']}): private revision, scoped variables, "
                      "redacted logs, Forge restart and completed pipeline.")
                api(repo_api + f"/protections/{protection['id']}", {}, method="DELETE")

                workflow_dir = checkout / ".github" / "workflows"
                workflow_dir.mkdir(parents=True)
                workflow_path = ".github/workflows/merge-queue.yaml"
                (checkout / workflow_path).write_text(QUEUE_WORKFLOW)
                (checkout / ".forge/workflow.yaml").write_text(WORKFLOW.replace("on: [push]", "on: [workflow_dispatch]"))
                git("add", workflow_path, ".forge/workflow.yaml")
                git("-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
                    "-c", "commit.gpgsign=false", "commit", "-qm", "Configure queue validation")
                git("push", "-q", remote, "main")
                contributor, contributor_password = "fork-validator", secrets.token_hex(16)
                api("/api/admin/users", {"username": contributor, "email": "contributor@example.test",
                                         "password": contributor_password})
                api(repo_api + "/collaborators", {"username": contributor, "perm": "read"})
                contributor_cookies = http.cookiejar.CookieJar()
                contributor_session = (build_opener(ProxyHandler({}), HTTPCookieProcessor(contributor_cookies)), contributor_cookies)
                api("/api/auth/login", {"username": contributor, "password": contributor_password},
                    actor=contributor_session)
                api(repo_api + "/fork", {}, actor=contributor_session)
                fork_remote = f"http://{contributor}:{contributor_password}@127.0.0.1:{http_port}/{contributor}/runner-test.git"
                git("switch", "-qc", "queue-candidate")
                (checkout / "candidate.txt").write_text("merge queue candidate\n")
                (checkout / workflow_path).write_text(QUEUE_WORKFLOW.replace(
                    "echo 'target workflow validated the merge result'", "exit 41"))
                git("add", ".")
                git("-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
                    "-c", "commit.gpgsign=false", "commit", "-qm", "Propose a change to the validation workflow")
                git("push", "-q", fork_remote, "queue-candidate")
                api(repo_api + "/merge-queue", {"branch": "main", "workflow": workflow_path,
                                               "dependency_scan_job": "validate"}, method="PUT")
                proposal = {"title": "Validate fork merge result",
                            "source_owner": contributor, "source_name": "runner-test",
                            "source_branch": "queue-candidate", "target_branch": "main"}
                try:
                    api(repo_api + "/cross-fork-prs", proposal, actor=contributor_session)
                except RuntimeError as error:
                    if not str(error).endswith("HTTP 403"):
                        raise
                else:
                    raise RuntimeError("A read-only collaborator published changes from a private fork")
                api(repo_api + "/collaborators", {"username": contributor, "perm": "write"})
                pr = api(repo_api + "/cross-fork-prs", proposal, actor=contributor_session)
                pr_api = repo_api + f"/pulls/{pr['number']}"
                reviewed = api(pr_api + "/diff")
                if reviewed["ahead"] != 1 or len(reviewed["files"]) != 2:
                    raise RuntimeError("fork comparison must include the proposed candidate and workflow")
                blocked = subprocess.run(["git", "push", "-q", remote, "HEAD:main"], cwd=checkout, env=env, capture_output=True)
                if blocked.returncode == 0 or b"requires the merge queue" not in blocked.stderr:
                    raise RuntimeError("Git allowed a direct update to the merge queue branch")

                if env["FORGED_DB_DRIVER"] == "postgres":
                    peer_http = port()
                    peer_base = f"http://127.0.0.1:{peer_http}"
                    peer = boot(server_log, peer_http)

                    def peer_ready():
                        try:
                            with opener.open(peer_base + "/readyz", timeout=6) as resp:
                                return resp.status == 200
                        except (URLError, ConnectionError):
                            return False

                    until(peer_ready)
                api(pr_api + "/merge-queue", {}, method="PUT")

                def queue_claim_ready():
                    entry = api(pr_api).get("merge_queue_entry")
                    if not entry or not entry.get("pipeline_id"):
                        return None
                    details = api(repo_api + f"/pipelines/{entry['pipeline_id']}")
                    if details["jobs"] and details["jobs"][0]["status"] == "queued-external":
                        return entry, details["jobs"][0]["id"]
                    return None

                entry, validation_job = until(queue_claim_ready)
                terminate(server)
                recovery = "restart"
                if peer is None:
                    server = boot(server_log)
                else:
                    server, peer = peer, None
                    base = peer_base
                    recovery = "replica takeover"
                until(ready)
                recovered, recovered_job = until(queue_claim_ready)
                if recovered["pipeline_id"] != entry["pipeline_id"] or recovered_job != validation_job:
                    raise RuntimeError("Forge restart replaced the existing merge queue validation")
                legacy_claim = Request(base + "/api/runners/claim", method="POST",
                                       headers={"Authorization": "Bearer " + created["token"]})
                with opener.open(legacy_claim, timeout=6) as response:
                    if response.status != 204:
                        raise RuntimeError("old runner claimed a job with an immutable workflow")
                def queue_merged():
                    current = api(pr_api)
                    state = current.get("merge_queue_entry", {}).get("status")
                    if state in ("failed", "canceled"):
                        raise RuntimeError(f"queue validation failed: {current['merge_queue_entry']}")
                    return current if state == "merged" else None

                with bridge_job_api(bridge, int(base.rsplit(":", 1)[1])) as job_api:
                    worker = start_runner(token_file, job_api)
                    merged = until(queue_merged, timeout=120)
                    if worker.wait(timeout=20) != 0:
                        raise RuntimeError("runner exited unsuccessfully after queue validation")
                published = api(pr_api + "/diff")
                if any(published[key] != reviewed[key] for key in ("base_sha", "head_sha", "ahead", "commits", "files")):
                    raise RuntimeError("queue merge changed the reviewed commits or file diff")
                logs = [log["line"] for log in api(repo_api + f"/jobs/{validation_job}/logs")]
                if (merged["merge_commit"] != entry["candidate_sha"]
                        or "target workflow validated the merge result" not in logs):
                    raise RuntimeError("runner did not validate the exact published result using the target workflow")
                upstream = base.replace("http://", f"http://admin:{password}@", 1) + "/admin/runner-test.git"
                if git("ls-remote", upstream, "refs/heads/main").split() != [entry["candidate_sha"], "refs/heads/main"]:
                    raise RuntimeError("Git main does not point to the tested merge queue commit")
                report = api(repo_api + f"/pipelines/{entry['pipeline_id']}/dependency-reports/{validation_job}")
                if report["package_count"] != 1 or report["finding_count"] != 0 or report["job_status"] != "success":
                    raise RuntimeError("required dependency report did not follow the tested pipeline")
                print(f"Cross-fork merge queue verified ({env['FORGED_DB_DRIVER']}): direct pushes blocked, queue survived {recovery}, pinned workflow "
                      "executed by a capable runner, dependency report accepted, repository secrets withheld and tested commit published.")

                def verify_cache(branch, external):
                    nonlocal worker
                    git("switch", "-qc", branch)
                    workflow = CACHE_WORKFLOW if external else CACHE_WORKFLOW.replace("[self-hosted]", "[linux]")
                    (checkout / ".forge/workflow.yaml").write_text(workflow)
                    lock = checkout / "deps.lock"
                    no_publication = []
                    for count, (revision, expected, failure) in enumerate((
                            ("initial", "cache populated", False),
                            ("initial", "cache exact hit restored", False),
                            ("updated", "cache fallback restored", False),
                            ("after-failed-job", "cache fallback restored", True),
                            ("after-failed-job", "cache fallback restored", False)), start=1):
                        lock.write_text(revision)
                        (checkout / "cache-test-run.txt").write_text(str(count))
                        marker = checkout / "fail-cache-job"
                        if failure:
                            marker.touch()
                        else:
                            marker.unlink(missing_ok=True)
                        git("add", "--all")
                        git("-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
                            "-c", "commit.gpgsign=false", "commit", "-qm", f"Verify cache {count}")
                        sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=checkout, env=env, text=True).strip()
                        active_remote = base.replace("http://", f"http://admin:{password}@", 1) + "/admin/runner-test.git"
                        git("push", "-q", active_remote, branch)

                        def cache_pipeline():
                            return next((p for p in api(repo_api + "/pipelines") if p["commit_sha"] == sha), None)

                        pipeline = until(cache_pipeline)
                        pipeline_path = repo_api + f"/pipelines/{pipeline['id']}"

                        def cache_job():
                            jobs = api(pipeline_path)["jobs"]
                            if jobs and (not external or jobs[0]["status"] == "queued-external"):
                                return jobs[0]
                            return None

                        job = until(cache_job)
                        if external:
                            worker = start_runner(token_file)

                        def cache_complete():
                            result = api(pipeline_path)
                            if result["pipeline"]["status"] in ("success", "failure", "canceled"):
                                return result
                            return None

                        result = until(cache_complete, timeout=120)
                        if external and worker.wait(timeout=20) != 0:
                            raise RuntimeError("runner exited unsuccessfully after the cache job")
                        logs = [line["line"] for line in api(repo_api + f"/jobs/{job['id']}/logs")]
                        if result["pipeline"]["status"] != ("failure" if failure else "success") or expected not in logs:
                            raise RuntimeError(f"unexpected cache job result: {result}; logs: {logs}")
                        expect_save = not failure and expected != "cache exact hit restored"
                        if expect_save:
                            def cache_saved():
                                entries = api(repo_api + f"/jobs/{job['id']}/logs")
                                return any(entry["line"] == "Workflow cache saved" for entry in entries)

                            until(cache_saved, timeout=60)
                        else:
                            no_publication.append(job["id"])
                    # One embedded worker processes the cache cases in order.
                    # Check negative cases after the last job published to catch late writes.
                    for job_id in no_publication:
                        entries = api(repo_api + f"/jobs/{job_id}/logs")
                        if any(entry["line"] == "Workflow cache saved" for entry in entries):
                            raise RuntimeError(f"unexpected cache publication from job {job_id}")
                    mode = "external Docker runner" if external else "built-in executor"
                    print(f"Workflow cache verified ({env['FORGED_DB_DRIVER']}, {mode}): miss, exact hit, prefix restore, "
                          "home files, and failed jobs cannot publish cache entries.")

                verify_cache("runner-cache", external=True)
                api(f"/api/runners/{created['runner']['id']}", {}, method="DELETE")
                wait_for_runner_metrics(queued=0, online=0)
                terminate(server)
                env["FORGED_CI_REQUIRE_EXTERNAL_RUNNER"] = "false"
                env["FORGED_CI_LOCAL_RUNNER_DIR"] = str(root / "local-runner")
                server = boot(server_log, int(base.rsplit(":", 1)[1]))
                until(ready)
                verify_cache("embedded-cache", external=False)
            except Exception:
                lines = log_path.read_text().splitlines()
                print("\n".join(line for line in lines if "level=WARN" in line or "level=ERROR" in line))
                print("\n".join(lines[-10:]))
                raise
            finally:
                terminate(worker)
                terminate(peer)
                terminate(server)


if __name__ == "__main__":
    main()
