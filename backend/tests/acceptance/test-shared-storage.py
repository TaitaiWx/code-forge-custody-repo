#!/usr/bin/env python3
"""Verify shared storage and process failover, or both Compose installations."""

import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
import hashlib
import http.cookiejar
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from queue import Queue
import secrets
from shlex import quote
from shutil import which
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
from threading import Barrier, Event, Thread, local as thread_local
import time
from urllib.error import HTTPError
from urllib.parse import parse_qsl, quote as quote_path, unquote, urlencode, urlsplit
from urllib.request import HTTPCookieProcessor, Request, build_opener


ROOT = Path(__file__).resolve().parents[3]
SERVER_BINARY = os.environ.get("FORGED_BIN", str(ROOT / "forged"))
WORKFLOW = """name: Shared storage
on: [push]
jobs:
  build:
    runs-on: [self-hosted]
    steps:
      - run: echo building
"""


def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def until(check, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(0.2)
    raise RuntimeError("timed out waiting for " + check.__name__)


class Client:
    def __init__(self, address, process=None):
        self.base = address
        self.process = process
        self.jar = http.cookiejar.CookieJar()
        self.http = build_opener(HTTPCookieProcessor(self.jar))

    def request(self, method, path, body=None, auth=None, expected=(200,), extra_headers=None, return_headers=False,
                return_status=False):
        headers = dict(extra_headers or {})
        if auth:
            headers["Authorization"] = auth
        if isinstance(body, dict):
            body = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        if method != "GET":
            csrf = next((cookie.value for cookie in self.jar if cookie.name == "forged_csrf"), "")
            if csrf:
                headers["X-CSRF-Token"] = csrf
        request = Request(self.base + path, data=body, headers=headers, method=method)
        try:
            response = self.http.open(request, timeout=60)
        except HTTPError as err:
            response = err
        with response:
            if isinstance(expected, int):
                expected = (expected,)
            if response.status not in expected:
                raise RuntimeError(f"{method} {path}: HTTP {response.status}")
            if return_status:
                return response.status
            if return_headers:
                return response.headers
            if response.status == 204:
                return None
            if response.headers.get_content_type().endswith("json"):
                return json.load(response)
            return response.read()

    def ready(self):
        try:
            return self.request("GET", "/readyz")
        except (OSError, RuntimeError):
            return None


def initialize(binary, data, env, password, *, quiet=True):
    args = [binary, "init", "--data-dir", str(data), "--admin", "admin", "--password-stdin"]
    subprocess.run(args, input=password + "\n", env=env, text=True, check=True, timeout=30,
                   stdout=subprocess.DEVNULL if quiet else None)


@contextmanager
def server(binary, data, env):
    http_port = port()
    addr = f"127.0.0.1:{http_port}"
    ssh_addr = f"127.0.0.1:{port()}"
    log = data.parent / f"{data.name}-{http_port}.log"
    args = [binary, "serve", "--data-dir", str(data), "--http", addr, "--ssh", ssh_addr, "--migrate"]
    with log.open("wb") as output:
        proc = subprocess.Popen(
            args, env=env, stdout=output, stderr=subprocess.STDOUT,
        )
        try:
            client = Client("http://" + addr, proc)
            client.ssh_addr = ssh_addr
            until(client.ready)
            health = client.request("GET", "/api/health")
            assert health.get("runtime") == "rust", health
            yield client
        except Exception:
            print("\n".join(log.read_text().splitlines()[-20:]), flush=True)
            raise
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


def git(path, basic, *args, check=True):
    env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull,
               GIT_TERMINAL_PROMPT="0", GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="http.extraHeader",
               GIT_CONFIG_VALUE_0=f"Authorization: {basic}")
    result = subprocess.run(["git", *args], cwd=path, env=env, text=True, capture_output=True)
    if check and result.returncode != 0:
        raise RuntimeError(f"git {args[0]}: {result.stderr.strip()}")
    return result


def seed_git_repo(path, base, basic, repo="shared", workflow=WORKFLOW, owner="admin"):
    path.mkdir()
    (path / ".forge").mkdir()
    (path / ".forge" / "workflow.yaml").write_text(workflow)
    for args in [
        ["init", "-qb", "main"], ["add", "."],
        ["-c", "user.name=Forge test", "-c", "user.email=forge@example.test", "-c", "commit.gpgsign=false", "commit", "-qm", "Queue a job"],
        ["push", "-q", f"{base}/{owner}/{repo}.git", "main"],
    ]:
        git(path, basic, *args)


def repository_git_dir(data, repo_id):
    return data / "repos" / ".forged-repositories" / f"{repo_id % 256:02x}" / f"{repo_id}.git"


def verify_organization_git_quota():
    binary = SERVER_BINARY
    env = {key: value for key, value in os.environ.items() if not key.startswith("FORGED_")}
    env.update(FORGED_DB_DRIVER="sqlite", FORGED_CI_REQUIRE_EXTERNAL_RUNNER="1", FORGED_BACKUP_SCHEDULE_HOURS="0")
    with tempfile.TemporaryDirectory(prefix="forged-storage-quota-") as scratch:
        root = Path(scratch)
        password = secrets.token_hex(16)
        data = root / "node"
        initialize(binary, data, env, password)
        with server(binary, data, env) as client:
            client.request("POST", "/api/auth/login", {"username": "admin", "password": password})
            for org in ("limited", "other-org"):
                client.request("POST", "/api/orgs", {"name": org}, expected=201)
                client.request("POST", "/api/repos", {"owner": org, "name": "project", "is_private": True}, expected=201)
            token = client.request("POST", "/api/user/tokens", {"name": "storage-check", "scopes": ["repo"]}, expected=201)["plain"]
            basic = "Basic " + base64.b64encode(f"admin:{token}".encode()).decode()
            limited = client.base + "/limited/project.git"
            other = client.base + "/other-org/project.git"
            storage = "/api/orgs/limited/storage"
            client.request("PUT", storage, {"quota_bytes": 32768}, expected=204)
            checkout = root / "checkout"
            checkout.mkdir()
            git(checkout, basic, "init", "-qb", "main")
            (checkout / "large.bin").write_bytes(secrets.token_bytes(128 * 1024))
            git(checkout, basic, "add", "large.bin")
            git(checkout, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
                "-c", "commit.gpgsign=false", "commit", "-qm", "Test Git storage quota")
            sha = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
            for ref in ("refs/tags/v1", "refs/heads/main"):
                refused = git(checkout, basic, "push", limited, "HEAD:" + ref, check=False)
                assert refused.returncode and "storage quota exceeded" in refused.stderr, refused.stderr
                assert not git(checkout, basic, "ls-remote", limited, ref).stdout
            git(checkout, basic, "push", "-q", other, "HEAD:refs/heads/main")

            def other_git_usage_updated():
                return client.request("GET", "/api/orgs/other-org/storage")["git_bytes"] >= 128 * 1024

            until(other_git_usage_updated)

            client.request("PUT", storage, {"quota_bytes": 2 << 20}, expected=204)
            git(checkout, basic, "push", "--atomic", "-q", limited, "HEAD:refs/heads/main", "HEAD:refs/tags/v1")
            usage = client.request("GET", storage)
            assert 128 * 1024 < usage["git_bytes"] < 2 << 20, usage
            client.request("PUT", storage, {"quota_bytes": 1}, expected=204)
            client.request("PUT", "/api/repos/limited/project/files", {
                "branch": "main", "path": "rejected.txt", "content": "over quota", "message": "Must be refused",
            }, expected=507)
            assert git(checkout, basic, "ls-remote", limited, "refs/heads/main").stdout.split()[0] == sha
            git(checkout, basic, "push", "-q", limited, ":refs/tags/v1")
    print("Git storage quota verified: branch and tag growth rejected, another organization could push, raising the quota admitted the push, and a browser edit could not grow the capped repository.")


def verify_agent(image, test_binary, homepage):
    name = "forged-agent-test-" + secrets.token_hex(6)
    network, volume = name + "-net", name + "-data"
    database = name + "-pg"
    http, ssh = port(), port()
    env = dict(os.environ, POSTGRES_USER="postgres", POSTGRES_DB="forge_test",
               POSTGRES_PASSWORD=secrets.token_hex(24), FORGED_POSTGRES_PASSWORD=secrets.token_hex(24))
    env["FORGED_DATABASE_URL"] = f"postgres://forged:{env['FORGED_POSTGRES_PASSWORD']}@{database}/forge_test?sslmode=disable"

    def docker(*args, check=True, body=None):
        return subprocess.run(["docker", "--host", "unix:///var/run/docker.sock", *args], check=check,
                              env=env, text=True, input=body, stdout=subprocess.PIPE, timeout=120).stdout.strip()

    with tempfile.TemporaryDirectory(prefix=name) as directory, ExitStack() as cleanup:
        state = Path(directory)
        web = state / "web"
        web.mkdir(mode=0o755)
        for path in (ROOT / "web/index.html", Path(homepage)):
            content = path.read_bytes()
            revision = hashlib.sha256(content).hexdigest()
            site = web / revision
            site.mkdir(mode=0o755)
            (site / "index.html").write_bytes(content)
            if not (web / "current").exists():
                (web / "current").symlink_to(revision)
        docker("network", "create", network)
        cleanup.callback(docker, "network", "rm", network)
        docker("volume", "create", volume)
        cleanup.callback(docker, "volume", "rm", volume)
        docker("run", "-d", "--rm", "--name", database, "--network", network, "-e", "POSTGRES_USER",
               "-e", "POSTGRES_DB", "-e", "POSTGRES_PASSWORD", "postgres:16-alpine")
        cleanup.callback(docker, "rm", "-f", database)
        until(lambda: "accepting connections" in docker("exec", database, "pg_isready", "-h", "127.0.0.1",
                                                       "-U", "postgres", check=False))
        docker("exec", "-i", "-e", "FORGED_POSTGRES_PASSWORD", database, "sh", "-s",
               body=(ROOT / "deploy/postgres-init.sh").read_text())
        original = docker("run", "-d", "--name", name, "--network", network,
                          "--memory", "768m", "--cpus", "1.5", "--pids-limit", "256",
                          "-p", f"127.0.0.1:{http}:8080", "-p", f"127.0.0.1:{ssh}:2222",
                          "-v", f"{volume}:/data", "-v", f"{web}:/srv/forged-web:ro",
                          "-e", "FORGED_DB_DRIVER=postgres", "-e", "FORGED_DATABASE_URL",
                          "-e", "FORGED_BACKUP_SCHEDULE_HOURS=0", "-e", "FORGED_REPOSITORY_LAYOUT=id",
                          "-e", "FORGED_WEB_DIR=/srv/forged-web/current", image, "serve", "--migrate")

        def remove_containers():
            for container in [name, name + "-previous-" + original[:12], name + "-candidate-" + original[:12]]:
                if docker("ps", "-aq", "--filter", f"name=^/{container}$"):
                    docker("rm", "-f", container)

        cleanup.callback(remove_containers)
        client = Client(f"http://127.0.0.1:{http}")
        until(client.ready)
        client.request("POST", "/api/setup/init", {
            "username": "admin", "email": "admin@example.test", "password": secrets.token_hex(24),
        })
        client.request("POST", "/api/repos", {"name": "shared", "is_private": True}, expected=201)
        token = client.request("POST", "/api/user/tokens", {"name": name, "scopes": ["repo"]}, expected=201)["plain"]
        (state / "forge-token").write_text(token)
        client.request("POST", "/api/repos/admin/shared/init", {"branch": "main"}, expected=201)
        test_env = {k: v for k, v in os.environ.items() if not k.startswith("FORGED_")}
        test_env.update(FORGED_UPDATE_SERVICE=name, FORGED_UPDATE_HTTP_PORT=str(http), FORGED_UPDATE_SSH_PORT=str(ssh),
                        FORGED_UPDATE_REPOSITORY="shared", STATE_DIRECTORY=directory, CREDENTIALS_DIRECTORY=directory)
        subprocess.run([test_binary, "--ignored", "--exact", "deploy::tests::isolated_deployment"],
                       env=test_env, check=True, timeout=240)
        assert client.request("GET", "/") == Path(homepage).read_bytes()


def verify_compose(image, driver):
    env = {name: value for name, value in os.environ.items() if not name.startswith(("FORGED_", "COMPOSE_", "AWS_"))}
    env.update(FORGED_IMAGE=image, FORGED_HTTP_PUBLISH="127.0.0.1:0", FORGED_SSH_PUBLISH="127.0.0.1:0",
               FORGED_BACKUP_SCHEDULE_HOURS="0")
    project = f"forged-compose-{driver}-{secrets.token_hex(5)}"
    compose = ["docker", "compose", "--env-file", os.devnull, "-p", project, "-f", "docker-compose.yml"]
    if driver == "postgres":
        compose += ["-f", "docker-compose.postgres.yml"]
        env.update(FORGED_POSTGRES_PASSWORD=secrets.token_hex(24),
                   FORGED_POSTGRES_ADMIN_PASSWORD=secrets.token_hex(24))

    def run(*args, capture=False, check=True):
        return subprocess.run([*compose, *args], cwd=ROOT, env=env, text=True, check=check,
                              stdout=subprocess.PIPE if capture else None)

    try:
        run("up", "-d", "--no-build", "--wait", "--wait-timeout", "90")
        address = run("port", "forged", "8080", capture=True).stdout.strip()
        client = Client("http://" + address)
        health = client.request("GET", "/api/health")
        assert health.get("runtime") == "rust", health
        assert client.request("GET", "/api/setup/status")["needs_setup"]
        if driver == "sqlite":
            run("exec", "-T", "forged", "test", "-f", "/data/forged.db")
        else:
            run("exec", "-T", "forged", "test", "!", "-e", "/data/forged.db")
            role = run("exec", "-T", "postgres", "psql", "-U", "postgres", "-At", "-d", "forged", "-c",
                       "SELECT rolsuper FROM pg_roles WHERE rolname='forged'", capture=True).stdout.strip()
            assert role == "f", role
        password = secrets.token_hex(16)
        client.request("POST", "/api/setup/init", {
            "username": "admin", "email": "admin@example.test", "password": password,
        })
        repo = client.request("POST", "/api/repos", {"name": "shared", "is_private": True}, expected=201)
        repo_id = repo["id"]
        shard = format(repo_id % 256, "02x")
        run("exec", "-T", "forged", "test", "-f",
            f"/data/repos/.forged-repositories/{shard}/{repo_id}.git/HEAD")
        pat = client.request("POST", "/api/user/tokens", {"name": "container-test", "scopes": ["repo"]}, expected=201)["plain"]
        basic = "Basic " + base64.b64encode(f"admin:{pat}".encode()).decode()
        runner_labels = ["ubuntu-latest", "001"]
        workflow_selector = '[ubuntu-latest, 123, "001"]'
        runner = client.request("POST", "/api/runners", {
            "name": "compose-runner", "scope": "repo", "repo_id": repo["id"], "labels": runner_labels,
        }, expected=201)
        with tempfile.TemporaryDirectory(prefix="forged-container-git-") as scratch:
            checkout = Path(scratch) / "checkout"
            seed_git_repo(checkout, client.base, basic, workflow=WORKFLOW.replace("[self-hosted]", workflow_selector))
            sha = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
            remote = git(checkout, basic, "ls-remote", client.base + "/admin/shared.git", "refs/heads/main")
            assert remote.stdout.split() == [sha, "refs/heads/main"]

        worker = Client(client.base)
        runner_auth = "Bearer " + runner["token"]

        def claim():
            return worker.request("POST", "/api/runners/claim", auth=runner_auth, expected=(200, 204),
                                  extra_headers={"X-Forge-Merge-Queue": "1"})

        claimed = until(claim)
        job = claimed["job"]
        assert job["repo_id"] == repo["id"] and job["commit_sha"] == sha
        worker.request("POST", f"/api/runners/jobs/{job['id']}/status", {"status": "success"},
                       auth=runner_auth, extra_headers={"X-Job-Token": claimed["token"]}, expected=204)
        verify_workflow_sources(client, worker, runner_auth, basic)
        run("restart", "forged")
        address = run("port", "forged", "8080", capture=True).stdout.strip()
        client = Client("http://" + address)
        until(client.ready)
        assert not client.request("GET", "/api/setup/status")["needs_setup"]
        client.request("POST", "/api/auth/login", {"username": "admin", "password": password})
    except Exception:
        run("logs", "--no-color", "--tail", "25", "forged", check=False)
        raise
    finally:
        run("down", "--volumes")
    print(f"Rust {driver} Compose verified: initial setup, private Git, independent Runner claim and data after restart.")


def verify_workflow_sources(client, worker, runner_auth, basic):
    repo = "/api/repos/admin/shared"
    git_url = client.base + "/admin/shared.git"
    native_workflow = ".forge/workflow.yaml"
    invalid_workflow = ".github/workflows/invalid.yml"

    def validation_runs(commit, trigger):
        return [run for run in client.request("GET", repo + "/pipelines")
                if run["commit_sha"] == commit and run["trigger"] == trigger]

    def claim_valid_job():
        return worker.request("POST", "/api/runners/claim", auth=runner_auth, expected=(200, 204),
                              extra_headers={"X-Forge-Merge-Queue": "1"})

    def finish_valid_job(pipeline_id):
        claimed = until(claim_valid_job)
        assert claimed["job"]["pipeline_id"] == pipeline_id, claimed["job"]
        job_id = claimed["job"]["id"]
        worker.request("POST", f"/api/runners/jobs/{job_id}/status", {"status": "success"},
                       auth=runner_auth, extra_headers={"X-Job-Token": claimed["token"]}, expected=204)
        assert claim_valid_job() is None

    with tempfile.TemporaryDirectory(prefix="forged-ci-validation-") as scratch:
        root = Path(scratch)
        git(root, basic, "clone", "-q", "--branch", "main", git_url, "checkout")
        checkout = root / "checkout"
        workflow_path = checkout / invalid_workflow
        workflow_path.parent.mkdir(parents=True)
        workflow_path.write_text("""on: [push, pull_request, workflow_dispatch]
jobs:
  build:
    if: success()
    steps:
      - run: echo rejected workflow
""")
        git(checkout, basic, "add", invalid_workflow)
        git(checkout, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
            "-c", "commit.gpgsign=false", "commit", "-qm", "Add a GitHub workflow beside the native workflow")
        mixed = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
        git(checkout, basic, "push", "-q", git_url, "HEAD:refs/heads/native-ci")
        native_runs = until(lambda: validation_runs(mixed, "push"))
        assert [run["workflow"] for run in native_runs] == [native_workflow], native_runs
        finish_valid_job(native_runs[0]["id"])

        original = (checkout / native_workflow).read_text()
        web_flow = ".forge/workflows/web.yaml"
        (checkout / web_flow).parent.mkdir()
        (checkout / web_flow).write_text(original.replace("on: [push]", "on:\n  push:\n    paths: ['.forge/workflows/**']"))
        (checkout / native_workflow).write_text(original.replace("on: [push]", "on:\n  push:\n    paths: ['backend/**']"))
        git(checkout, basic, "add", ".forge")
        git(checkout, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
            "-c", "commit.gpgsign=false", "commit", "-qm", "Select a nested native workflow by changed paths")
        filtered = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
        git(checkout, basic, "push", "-q", git_url, "HEAD:refs/heads/native-ci")
        selected = until(lambda: validation_runs(filtered, "push"))
        assert [run["workflow"] for run in selected] == [web_flow], selected
        finish_valid_job(selected[0]["id"])

        git(checkout, basic, "rm", web_flow)
        git(checkout, basic, "mv", native_workflow, ".github/workflows/build.yml")
        (checkout / ".github/workflows/build.yml").write_text(original)
        git(checkout, basic, "add", ".github/workflows/build.yml")
        git(checkout, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
            "-c", "commit.gpgsign=false", "commit", "-qm", "Exercise GitHub-only CI compatibility")
        commit = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
        git(checkout, basic, "push", "-q", git_url, "HEAD:refs/heads/invalid-ci")

    def pushed_runs():
        runs = validation_runs(commit, "push")
        return runs if len(runs) >= 2 else None

    pushed = until(pushed_runs)
    assert len(pushed) == 2, pushed
    invalid = next(run for run in pushed if run["workflow"] == invalid_workflow)
    assert invalid["status"] == "failure", invalid
    detail = client.request("GET", repo + f"/pipelines/{invalid['id']}")
    assert len(detail["jobs"]) == 1, detail
    failed = detail["jobs"][0]
    assert failed["name"] == "Workflow validation" and failed["status"] == "failure", failed
    logs = client.request("GET", repo + f"/jobs/{failed['id']}/logs")
    assert len(logs) == 1 and logs[0]["stream"] == "system", logs

    expected_pipeline = next(run["id"] for run in pushed if run["workflow"] != invalid_workflow)
    finish_valid_job(expected_pipeline)

    client.request("POST", repo + "/prs", {"title": "CI validation", "source_branch": "invalid-ci",
                   "target_branch": "main"}, expected=201)
    pull = validation_runs(commit, "pull_request")
    assert len(pull) == 1 and pull[0]["status"] == "failure", pull
    manual = client.request("POST", repo + "/pipelines/dispatch", {"branch": "invalid-ci"})
    detail = client.request("GET", repo + f"/pipelines/{manual['pipeline_id']}")
    assert detail["pipeline"]["status"] == "failure", detail
    client.request("POST", repo + f"/pipelines/{invalid['id']}/retry", expected=422)


def verify_shared_git(first, second, checkout, basic, bearer):
    origin = first.base + "/admin/shared.git"
    peer = second.base + "/admin/shared.git"
    main = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
    git(checkout.parent, basic, "clone", "-q", peer, "peer-checkout")
    cloned = checkout.parent / "peer-checkout"
    assert git(cloned, basic, "rev-parse", "HEAD").stdout.strip() == main

    first.request("POST", "/api/repos/admin/shared/protections", {"pattern": "main", "require_pr": True},
                  auth=bearer, expected=201)
    git(cloned, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
        "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "Commit through the second node")
    denied = git(cloned, basic, "push", "-q", peer, "HEAD:refs/heads/main", check=False)
    assert denied.returncode != 0 and "open a pull request" in denied.stderr, denied.stderr
    git(cloned, basic, "push", "-q", peer, "HEAD:refs/heads/shared-storage-test")
    refs = git(checkout, basic, "ls-remote", origin, "refs/heads/main", "refs/heads/shared-storage-test").stdout.splitlines()
    shared = git(cloned, basic, "rev-parse", "HEAD").stdout.strip()
    assert set(refs) == {f"{main}\trefs/heads/main", f"{shared}\trefs/heads/shared-storage-test"}, refs

    route = "/api/setup/ssh-fingerprint"
    first_key = first.request("GET", route)["fingerprint"]
    assert first_key and first_key == second.request("GET", route)["fingerprint"]


def verify_shared_registry(first, second, basic):
    path = "/v2/admin/shared-package"
    start = first.request("POST", path + "/blobs/uploads/", auth=basic, expected=202, return_headers=True)
    location = start["Location"]
    head = {"Content-Type": "application/octet-stream", "Content-Range": "0-2"}
    first.request("PATCH", location, b"abc", auth=basic, expected=202, extra_headers=head)
    second.request("PATCH", location, b"abc", auth=basic, expected=416, extra_headers=head)
    progress = second.request("GET", location, auth=basic, expected=204, return_headers=True)
    assert progress["Range"] == "0-2"
    tail = dict(head, **{"Content-Range": "3-5"})
    second.request("PATCH", location, b"def", auth=basic, expected=202, extra_headers=tail)
    digest = "sha256:" + hashlib.sha256(b"abcdef").hexdigest()
    second.request("PUT", location + "?digest=" + digest, auth=basic, expected=201)
    assert first.request("GET", path + "/blobs/" + digest, auth=basic) == b"abcdef"
    manifest = {"schemaVersion": 2, "config": {"digest": digest, "size": 6}, "layers": []}
    first.request("PUT", path + "/manifests/v1", manifest, auth=basic, expected=201)
    assert second.request("GET", path + "/manifests/v1", auth=basic) == manifest

    jar = "/api/registry/maven/admin/com/example/lib/1.0/lib-1.0.jar"
    first.request("PUT", jar, b"maven payload", auth=basic, expected=201)
    assert second.request("GET", jar, auth=basic) == b"maven payload"

    npm = "/api/registry/npm/admin/lib"
    second.request("PUT", npm, {
        "name": "admin/lib", "versions": {"1.0.0": {"version": "1.0.0"}},
        "_attachments": {"lib-1.0.0.tgz": {"data": base64.b64encode(b"npm payload").decode()}},
    }, auth=basic, expected=201)
    assert first.request("GET", npm + "/-/lib-1.0.0.tgz", auth=basic) == b"npm payload"

    wheel = "lib-1.0.0-py3-none-any.whl"
    boundary = "forged-package-upload"
    form = (
        f'--{boundary}\r\nContent-Disposition: form-data; name="name"\r\n\r\nlib\r\n'
        f'--{boundary}\r\nContent-Disposition: form-data; name="version"\r\n\r\n1.0.0\r\n'
        f'--{boundary}\r\nContent-Disposition: form-data; name="content"; filename="{wheel}"\r\n'
        f'Content-Type: application/octet-stream\r\n\r\npypi payload\r\n--{boundary}--\r\n'
    ).encode()
    first.request("POST", "/api/registry/pypi", form, auth=basic,
                  extra_headers={"Content-Type": f"multipart/form-data; boundary={boundary}"})
    assert second.request("GET", f"/api/registry/pypi/files/admin/lib/{wheel}", auth=basic) == b"pypi payload"



def verify_protected_tags(root, data, first, second, admin_basic):
    name = "protected-tags"
    api = f"/api/repos/admin/{name}"
    rules = api + "/tag-protections"
    first.request("POST", "/api/repos", {"name": name, "is_private": True}, expected=201)
    writer_password = secrets.token_hex(16)
    first.request("POST", "/api/admin/users", {
        "username": "tag-writer", "email": "tag-writer@example.test", "password": writer_password,
    }, expected=201)
    first.request("POST", api + "/collaborators", {"username": "tag-writer", "perm": "write"}, expected=201)
    writer = Client(second.base, second.process)
    writer.request("POST", "/api/auth/login", {"username": "tag-writer", "password": writer_password})
    token = writer.request("POST", "/api/user/tokens", {"name": "tag verification", "scopes": ["repo"]}, expected=201)["plain"]
    writer_basic = "Basic " + base64.b64encode(f"tag-writer:{token}".encode()).decode()
    first.request("POST", rules, {"pattern": "release/*", "allowed_to_create": "administrators"}, expected=201)
    checkout = root / "protected-tag-checkout"
    seed_git_repo(checkout, first.base, admin_basic, name, """name: Tagged release
on:
  push:
    tags: ['release/**']
jobs:
  release:
    runs-on: [self-hosted]
    steps: [{run: echo release}]
""")
    commit = git(checkout, admin_basic, "rev-parse", "HEAD").stdout.strip()
    git(checkout, admin_basic, "-c", "user.name=Forge release test", "-c", "user.email=release@example.test",
        "-c", "tag.gpgSign=false", "tag", "-a", "release/v1", "-m", "Release v1")
    annotated_oid = git(checkout, admin_basic, "rev-parse", "refs/tags/release/v1").stdout.strip()
    remote = second.base + f"/admin/{name}.git"
    additional = ("refs/heads/tag-preview", "refs/tags/trial")
    refused = git(checkout, writer_basic, "push", "--atomic", remote,
                  *("HEAD:" + ref for ref in additional), "refs/tags/release/v1", check=False)
    assert refused.returncode and "protected tag" in refused.stderr, refused.stderr
    assert not git(checkout, writer_basic, "ls-remote", remote, *additional, "refs/tags/release/v1").stdout
    git(checkout, admin_basic, "push", remote, "refs/tags/release/v1")

    key = root / "tag-writer-key"
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True, timeout=10)
    writer.request("POST", "/api/user/keys", {
        "title": "protected tags", "public_key": key.with_suffix(".pub").read_text(),
    }, expected=201)
    host_key = subprocess.check_output(["ssh-keygen", "-y", "-f", data / "ssh_host_ed25519"], text=True, timeout=10).strip()
    host, ssh_port = second.ssh_addr.split(":")
    known_hosts = root / "tag-known-hosts"
    known_hosts.write_text(f"[{host}]:{ssh_port} {host_key}\n")
    ssh = f"ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile={quote(str(known_hosts))} -i {quote(str(key))}"
    ssh_remote = f"ssh://git@{second.ssh_addr}/admin/{name}.git"
    refused = git(checkout, "", "-c", "core.sshCommand=" + ssh,
                  "push", ssh_remote, "HEAD:refs/tags/release/v2", check=False)
    assert refused.returncode and "protected tag" in refused.stderr, refused.stderr
    git(checkout, "", "-c", "core.sshCommand=" + ssh, "push", ssh_remote, "HEAD:refs/tags/preview")
    refused = git(checkout, admin_basic, "push", "--force", remote, "+HEAD:refs/tags/release/v1", check=False)
    assert refused.returncode and "protected tag" in refused.stderr, refused.stderr
    refused = git(checkout, admin_basic, "push", remote, ":refs/tags/release/v1", check=False)
    assert refused.returncode and "protected tag" in refused.stderr, refused.stderr

    def tagged_pipeline():
        records = first.request("GET", api + "/pipelines")
        return next((p for p in records if p["ref"] == "refs/tags/release/v1"), None)

    assert until(tagged_pipeline)["commit_sha"] == commit
    tags = first.request("GET", api + "/tags")
    protected, = [tag for tag in tags if tag["protected"]]
    assert protected["object_id"] == annotated_oid and protected["commit"] == commit and protected["can_delete"]
    first.request("DELETE", api + f"/tags?name=release%2Fv1&object_id={annotated_oid}", expected=204)
    assert all(tag["name"] != "release/v1" for tag in first.request("GET", api + "/tags"))

    def deletion_dispatched():
        events = first.request("GET", api + "/activity")
        return any(e["kind"] == "push" and e["payload"].get("deleted") and
                   e["payload"]["ref"] == "refs/tags/release/v1" for e in events)

    until(deletion_dispatched)
    assert len(first.request("GET", api + "/pipelines")) == 1
    print("Protected tags verified across HTTP, SSH, the Forge API, and tag-only pipeline dispatch.")
    verify_secret_protection(first, checkout, api, remote, ssh, ssh_remote, admin_basic, writer_basic)
    verify_group_secret_protection(first, second, checkout, ssh, admin_basic, writer_basic)
    verify_codeowner_push_protection(first, checkout, api, remote, ssh, ssh_remote, admin_basic, writer_basic)


def verify_codeowner_push_protection(first, checkout, api, remote, ssh, ssh_remote, admin_basic, writer_basic):
    git(checkout, admin_basic, "switch", "main")
    (checkout / ".forge" / "CODEOWNERS").write_text("/config/** @tag-writer\n")
    (checkout / ".github").mkdir(exist_ok=True)
    (checkout / ".github" / "CODEOWNERS").write_text("* @admin\n")
    (checkout / "CODEOWNERS").write_text("* @admin\n")
    git(checkout, admin_basic, "add", ".forge/CODEOWNERS", ".github/CODEOWNERS", "CODEOWNERS")
    author = ("-c", "user.name=Forge test", "-c", "user.email=forge@example.test", "-c", "commit.gpgsign=false")
    git(checkout, admin_basic, *author, "commit", "-qm", "Set file ownership")
    git(checkout, admin_basic, "push", remote, "main")
    base = git(checkout, admin_basic, "rev-parse", "main").stdout.strip()
    first.request("POST", api + "/protections", {"pattern": "main", "require_codeowner_review": True}, expected=201)

    git(checkout, writer_basic, "switch", "-qc", "ownership-review")
    (checkout / "config").mkdir()
    (checkout / "config" / "build.txt").write_text("review before merging\n")
    git(checkout, writer_basic, "add", "config/build.txt")
    git(checkout, writer_basic, *author, "commit", "-qm", "Update project settings")
    for result in (
        git(checkout, writer_basic, "push", remote, "HEAD:refs/heads/main", check=False),
        git(checkout, "", "-c", "core.sshCommand=" + ssh,
            "push", ssh_remote, "HEAD:refs/heads/main", check=False),
    ):
        assert result.returncode and "open a pull request" in result.stderr, result.stderr
    git(checkout, writer_basic, "push", remote, "ownership-review")
    assert git(checkout, admin_basic, "ls-remote", remote, "refs/heads/main").stdout.split()[0] == base
    pr = first.request("POST", api + "/prs", {
        "title": "Verify ownership", "source_branch": "ownership-review", "target_branch": "main",
    }, expected=201)
    reviewers = first.request("GET", f"{api}/prs/{pr['number']}/reviewers")
    assert [(r["username"], r["state"]) for r in reviewers] == [("tag-writer", "pending")], reviewers
    print("CODEOWNERS precedence, automatic reviewers and push protection verified across Git HTTP and SSH.")


def verify_secret_protection(first, checkout, api, remote, ssh, ssh_remote, admin_basic, writer_basic):
    settings = api + "/secret-protection"
    first.request("PUT", settings, {"mode": "block"})
    marker = "-----BEGIN OPENSSH " + "PRIVATE KEY-----"
    secret_sample = marker + "\n" + "X" * 48 + "\n"
    git(checkout, admin_basic, "switch", "-qc", "secret-protection-check")
    (checkout / "test-key.txt").write_text(secret_sample)
    git(checkout, admin_basic, "add", "test-key.txt")
    git(checkout, admin_basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
        "-c", "commit.gpgsign=false", "commit", "-qm", "Add detectable secret sample")
    git(checkout, admin_basic, "rm", "test-key.txt")
    git(checkout, admin_basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
        "-c", "commit.gpgsign=false", "commit", "-qm", "Remove secret sample from branch tip")
    for result in (
        git(checkout, writer_basic, "push", remote, "HEAD:refs/heads/secret-protection-check", check=False),
        git(checkout, "", "-c", "core.sshCommand=" + ssh,
            "push", ssh_remote, "HEAD:refs/heads/secret-protection-check", check=False),
    ):
        assert result.returncode and "secret push protection blocked" in result.stderr, result.stderr
        assert marker not in result.stderr and "X" * 48 not in result.stderr
    assert "secret-protection-check" not in [b["name"] for b in first.request("GET", api + "/branches")]

    git(checkout, admin_basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
        "-c", "tag.gpgSign=false", "tag", "-a", "secret-annotation", "main", "-m", secret_sample)
    rejected = git(checkout, writer_basic, "push", remote, "refs/tags/secret-annotation", check=False)
    assert rejected.returncode and "private-key in tag" in rejected.stderr and marker not in rejected.stderr, rejected.stderr

    first.request("PUT", settings, {"mode": "monitor"})
    reported = git(checkout, writer_basic, "push", remote, "HEAD:refs/heads/secret-protection-check")
    assert "Forge secret protection" in reported.stderr and marker not in reported.stderr, reported.stderr
    first.request("PUT", settings, {"mode": "block"})
    (checkout / "clean-update.txt").write_text("safe update\n")
    git(checkout, admin_basic, "add", "clean-update.txt")
    git(checkout, admin_basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
        "-c", "commit.gpgsign=false", "commit", "-qm", "Clean follow-up")
    git(checkout, writer_basic, "push", remote, "HEAD:refs/heads/secret-protection-check")

    history = first.request("POST", settings + "/scan", {})
    assert history["complete"] and len(history["findings"]) == 1, history
    assert history["findings"][0]["rule"] == "private-key" and marker not in json.dumps(history)
    events = first.request("GET", settings)["events"]
    assert sum(e["outcome"] == "blocked" for e in events) == 3, events
    assert sum(e["outcome"] == "reported" for e in events) == 1, events
    assert marker not in json.dumps(events) and "X" * 48 not in json.dumps(events)
    print("Secret protection verified: HTTP and SSH blocked history and annotated tags, monitor allowed with redacted audit, and clean follow-up passed.")


def verify_group_secret_protection(first, second, checkout, ssh, admin_basic, writer_basic):
    parent, subgroup, project = "secure-group", "engineering", "protected"
    namespace = f"{parent}/{subgroup}"
    encoded = quote_path(namespace, safe="")
    api = f"/api/repos/{encoded}/{project}"
    policy = "/api/groups/secret-protection?"
    first.request("POST", "/api/orgs", {"name": parent}, expected=201)
    first.request("POST", "/api/groups/subgroups", {"parent_path": parent, "name": subgroup}, expected=201)
    first.request("POST", "/api/repos", {"owner": namespace, "name": project, "is_private": True}, expected=201)
    first.request("POST", api + "/collaborators", {"username": "tag-writer", "perm": "write"}, expected=201)
    first.request("PUT", policy + urlencode({"path": parent}), {"mode": "block"})
    assert first.request("GET", policy + urlencode({"path": namespace}))["effective_mode"] == "block"
    settings = first.request("PUT", api + "/secret-protection", {"mode": "disabled"})
    assert settings == {"mode": "disabled", "inherited_minimum": "block", "effective_mode": "block"}, settings

    target = second.base + f"/{encoded}/{project}.git"
    ssh_target = f"ssh://git@{second.ssh_addr}/{namespace}/{project}.git"
    git(checkout, admin_basic, "push", target, "main:refs/heads/main")
    for result in (
        git(checkout, writer_basic, "push", target, "HEAD:refs/heads/secret-protection-check", check=False),
        git(checkout, "", "-c", "core.sshCommand=" + ssh,
            "push", ssh_target, "HEAD:refs/heads/secret-protection-check", check=False),
    ):
        assert result.returncode and "secret push protection blocked" in result.stderr, result.stderr
    assert "secret-protection-check" not in [b["name"] for b in first.request("GET", api + "/branches")]
    first.request("PUT", policy + urlencode({"path": parent}), {"mode": "monitor"})
    reported = git(checkout, writer_basic, "push", target, "HEAD:refs/heads/secret-protection-check")
    assert "Forge secret protection" in reported.stderr, reported.stderr
    print("Group secret protection verified: an inherited policy covers HTTP and SSH pushes to an existing subgroup repository.")

    approvals = "/api/groups/merge-approvals?" + urlencode({"path": parent})
    first.request("PUT", approvals, {"branch": "", "required_approvals": 1})
    protected_tip = git(checkout, admin_basic, "ls-remote", target, "refs/heads/main").stdout.strip()
    for refused in (
        git(checkout, writer_basic, "push", target, "HEAD:refs/heads/main", check=False),
        git(checkout, "", "-c", "core.sshCommand=" + ssh, "push", ssh_target, ":refs/heads/main", check=False),
    ):
        assert refused.returncode and "organization approval policy" in refused.stderr, refused.stderr
    git(checkout, writer_basic, "push", target, "HEAD:refs/heads/approval-review")
    assert git(checkout, admin_basic, "ls-remote", target, "refs/heads/main").stdout.strip() == protected_tip
    print("Group approvals verified across Git HTTP and SSH, with normal pushes to a review branch.")


def verify_image_permissions(admin, client):
    challenge = client.request("GET", "/v2/", expected=401, return_headers=True)
    assert challenge["WWW-Authenticate"].startswith("Basic ")
    image = "/v2/admin/project/site"
    digest = "sha256:" + hashlib.sha256(b"site").hexdigest()
    for scope in ("repository:admin/*:pull", "repository:admin/../site:pull", "repository:admin/site:pull,write:packages"):
        admin.request("POST", "/api/registry/tokens", {"scope": scope}, expected=400)

    def issue(actions):
        return admin.request("POST", "/api/registry/tokens", {
            "name": "site " + actions, "scope": "repository:admin/project/site:" + actions,
        }, expected=201)

    reader, writer = issue("pull"), issue("pull,push")
    auth = "Basic " + base64.b64encode(("admin:" + reader["token"]).encode()).decode()
    publish = "Bearer " + writer["token"]
    client.request("GET", "/v2/", auth=auth)
    client.request("POST", image + "/blobs/uploads/?digest=" + digest, b"site", auth=publish, expected=201)
    assert client.request("GET", image + "/blobs/" + digest, auth=auth) == b"site"
    client.request("POST", image + "/blobs/uploads/", auth=auth, expected=401)
    for path in ("/v2/admin/project", image + "-other", "/v2/other/project/site"):
        client.request("POST", path + "/blobs/uploads/", auth=publish, expected=401)
        client.request("GET", path + "/tags/list", auth=auth, expected=401)
    client.request("GET", "/v2/_catalog", auth=auth, expected=401)
    client.request("GET", "/api/registry/npm/admin/project", auth=auth, expected=401)
    for token in (reader, writer):
        admin.request("DELETE", f"/api/registry/tokens/{token['id']}", expected=204)
    client.request("GET", image + "/blobs/" + digest, auth=auth, expected=401)


def verify_organization_registry(first, second, password, audit_file):
    first.request("POST", "/api/auth/login", {"username": "admin", "password": password})
    verify_image_permissions(first, Client(second.base))
    org = first.request("POST", "/api/orgs", {"name": "packages-team"}, expected=201)
    sink = first.request("POST", "/api/admin/audit-sinks", {
        "kind": "file", "target": str(audit_file), "enabled": True, "filter": "org.member.",
    }, expected=201)
    credentials = {}
    for username, role in (("package-publisher", "admin"), ("package-reader", "member")):
        user_password = secrets.token_hex(16)
        first.request("POST", "/api/admin/users", {
            "username": username, "email": username + "@example.test", "password": user_password,
        }, expected=201)
        first.request("POST", "/api/orgs/packages-team/members", {"username": username, "role": role}, expected=204)
        client = Client(first.base, first.process)
        client.request("POST", "/api/auth/login", {"username": username, "password": user_password})
        token = client.request("POST", "/api/registry/tokens", {"name": "registry check"}, expected=201)["token"]
        credentials[username] = "Bearer " + token

    storage = "/api/orgs/packages-team/storage"
    first.request("PUT", storage, {"quota_bytes": 9}, expected=204)
    publisher, reader = credentials["package-publisher"], credentials["package-reader"]
    image = "/v2/packages-team/image"
    layer = "sha256:" + hashlib.sha256(b"layer!").hexdigest()
    first.request("POST", image + "/blobs/uploads/?digest=" + layer, b"layer!", auth=publisher, expected=201)
    assert second.request("GET", image + "/blobs/" + layer, auth=reader) == b"layer!"
    second.request("POST", image + "/blobs/uploads/", auth=reader, expected=403)

    maven = "/api/registry/maven/packages-team/com/example/library/1.0/"
    first.request("PUT", maven + "duplicate.jar", b"layer!", auth=publisher, expected=201)
    first.request("PUT", maven + "admitted.jar", b"new", auth=publisher, expected=201)
    second.request("PUT", maven + "overflow.jar", b"no-room", auth=publisher, expected=507)
    second.request("GET", maven + "overflow.jar", auth=reader, expected=404)
    assert first.request("GET", storage)["package_bytes"] == 9
    first.request("DELETE", "/api/orgs/packages-team/members/package-reader", expected=204)
    second.request("GET", image + "/blobs/" + layer, auth=reader, expected=401)
    audit_viewer = Client(second.base, second.process)
    audit_viewer.request("POST", "/api/auth/login", {"username": "admin", "password": password})
    events = audit_viewer.request("GET", f"/api/admin/audit?target_type=org&target_id={org['id']}")
    membership = [event for event in events if event["action"].startswith("org.member.")]
    assert [event["action"] for event in membership] == ["org.member.remove", "org.member.add", "org.member.add"]
    assert all(event["actor_name"] == "admin" and event["target_name"] == "packages-team" for event in membership)
    assert json.loads(membership[0]["detail"])["username"] == "package-reader"

    def dispatched_audit_ids():
        if not audit_file.exists():
            return None
        contents = audit_file.read_text()
        if not contents.endswith("\n"):
            return None
        lines = contents.splitlines()
        return [json.loads(line)["id"] for line in lines] if len(lines) >= 3 else None

    assert sorted(until(dispatched_audit_ids)) == sorted(event["id"] for event in membership)
    first.request("DELETE", f"/api/admin/audit-sinks/{sink['id']}", expected=204)
    first.request("DELETE", "/api/admin/users/package-publisher", expected=204)
    assert second.request("GET", maven + "admitted.jar", auth="Bearer " + first.request(
        "POST", "/api/registry/tokens", {"name": "site operator verification"}, expected=201)["token"]) == b"new"
    print("Organization registry verified: cross-replica reads, shared quota, immediate revocation and membership audit delivery.")


def seed_registry_gc(client, auth, database):
    path = "/v2/admin/registry-gc"
    layer, unused, renewed = b"registry GC indexed layer", b"registry GC orphaned layer", b"registry GC recently retried upload"

    def upload(payload):
        digest = "sha256:" + hashlib.sha256(payload).hexdigest()
        client.request("POST", path + "/blobs/uploads/?digest=" + digest, payload, auth=auth, expected=201)
        return digest

    layer_digest = upload(layer)
    unused_digest = upload(unused)
    renewed_digest = upload(renewed)
    child = {"schemaVersion": 2, "layers": [{"digest": layer_digest, "size": len(layer)}]}
    child_digest = client.request("PUT", path + "/manifests/platform", child, auth=auth, expected=201,
                                  return_headers=True)["Docker-Content-Digest"]
    index = {"schemaVersion": 2, "manifests": [{"digest": child_digest}]}
    client.request("PUT", path + "/manifests/latest", index, auth=auth, expected=201)
    client.request("DELETE", path + "/manifests/platform", auth=auth, expected=202)

    conn = urlsplit(database)
    pg_env = dict(os.environ, PGHOST=conn.hostname, PGPORT=str(conn.port or 5432),
                  PGDATABASE=unquote(conn.path.removeprefix("/")), PGUSER=unquote(conn.username or ""),
                  PGPASSWORD=unquote(conn.password or ""))
    for key, value in parse_qsl(conn.query):
        if key in ("sslmode", "sslrootcert", "sslcert", "sslkey", "options"):
            pg_env["PG" + key.upper()] = value
    subprocess.run([
        "psql", "--no-psqlrc", "--quiet", "--set=ON_ERROR_STOP=1", "--set", f"layer={layer_digest}",
        "--set", f"unused={unused_digest}", "--set", f"renewed={renewed_digest}", "--set", f"child={child_digest}",
    ], env=pg_env, check=True, text=True, input="""
        UPDATE package_blobs SET created_at = '2000-01-01T00:00:00.000000000Z'
            WHERE digest IN (:'layer', :'unused', :'renewed', :'child');
        UPDATE package_uploaded_blobs SET uploaded_at = '2000-01-01T00:00:00.000000000Z'
            WHERE digest IN (:'layer', :'unused', :'renewed', :'child');
        DELETE FROM storage_jobs WHERE kind = 'orphan_gc';
    """)
    # Reupload an old digest and give the client time to publish its manifest.
    upload(renewed)
    return path + "/blobs/" + unused_digest, {
        path + "/manifests/latest": index,
        path + "/manifests/" + child_digest: child,
        path + "/blobs/" + layer_digest: layer,
        path + "/blobs/" + renewed_digest: renewed,
    }


def verify_registry_gc(client, auth, unused, kept, registry):
    digest = unused.rsplit("sha256:", 1)[1]
    blob = registry / "blobs" / "sha256" / digest[:2] / digest

    def removed():
        response = client.request("GET", unused, auth=auth, expected=(200, 404))
        return (not blob.exists() and isinstance(response, dict)
                and response["errors"][0]["code"] == "BLOB_UNKNOWN")

    until(removed)
    for path, expected in kept.items():
        assert client.request("GET", path, auth=auth) == expected


def upload_lfs(client, auth, payload, repo="admin/shared"):
    oid = hashlib.sha256(payload).hexdigest()
    path = f"/{repo}.git/info/lfs/objects/{oid}"
    client.request("PUT", path, payload, auth=auth)
    return path


def asset_mib():
    mib = int(os.environ.get("FORGED_TEST_LFS_MIB", "1"))
    if not 1 <= mib <= 5120:
        raise ValueError("FORGED_TEST_LFS_MIB must be in 1..5120")
    return mib


def verify_lfs_batch(admin, peer, root):
    repo = admin.request("POST", "/api/repos", {"name": "textures", "is_private": True}, expected=201)
    token = admin.request("POST", "/api/user/tokens", {"name": "LFS batch", "scopes": ["repo"]}, expected=201)
    auth = "Basic " + base64.b64encode(f"admin:{token['plain']}".encode()).decode()
    objects = "/admin/textures.git/info/lfs/objects/"
    weights = (1, 1, 2, 4, 8, 16, 32, 64)
    total = asset_mib() << 20
    unit = total // (128 * sum(weights))
    repeated = secrets.token_bytes(128)
    client = Client(peer.base)
    worker = thread_local()

    def connect():
        worker.writer = Client(admin.base)
        worker.reader = Client(peer.base)

    def upload(payload):
        oid = hashlib.sha256(payload).hexdigest()
        worker.writer.request("PUT", objects + oid, payload, auth)
        return {"oid": oid, "size": len(payload)}

    def upload_random(weight):
        return upload(secrets.token_bytes(unit * weight))

    with ThreadPoolExecutor(max_workers=16, initializer=connect) as pool:
        began = time.monotonic()
        entries = list(pool.map(upload_random, weights * 128))
        upload_elapsed = time.monotonic() - began
        assert sum(entry["size"] for entry in entries) == total
        entries.append(pool.submit(upload, repeated).result())
        assert pool.submit(upload, repeated).result() == entries[-1]
        request = {"operation": "download", "objects": [*entries, entries[0],
                   dict(entries[1], oid=entries[1]["oid"].upper()), dict(entries[2], size=0),
                   {"oid": "f" * 64, "size": 1}, {"oid": "invalid", "size": 1}]}
        client.request("POST", objects + "batch", request, expected=(401, 404))
        uploaded = client.request("POST", objects + "batch", {"operation": "upload", "objects": entries}, auth)
        assert uploaded["objects"] == entries
        durations = []
        for _ in range(9):
            began = time.monotonic()
            result = client.request("POST", objects + "batch", request, auth)
            durations.append(time.monotonic() - began)
        rows = result["objects"]
        assert result["transfer"] == "basic" and len(rows) == len(entries) + 5
        assert rows[-5:-3] == rows[:2]
        assert [row["error"]["code"] for row in rows[-3:]] == [422, 404, 422]

        def download(index):
            row = rows[index]
            assert (row["oid"], row["size"]) == (entries[index]["oid"], entries[index]["size"])
            action = row["actions"]["download"]
            assert action["href"] == peer.base + objects + row["oid"]
            assert action["header"]["Authorization"] == auth
            target = objects + row["oid"]
            if index == len(entries) - 1:
                client.request("HEAD", target, auth=auth)
                client.request("GET", target, auth=auth, extra_headers={"Range": "bytes=999-"}, expected=416)
                return
            verify_lfs_download(worker.reader, target, auth, row["oid"])

        began, cpu = time.monotonic(), time.process_time()
        list(pool.map(download, range(len(entries))))
        elapsed = time.monotonic() - began
        print(f"LFS client cpu_s={time.process_time() - cpu:.2f}", flush=True)
    print(f"LFS batch objects={len(entries)} bytes={total} median_ms={sorted(durations)[4] * 1000:.2f} "
          f"uploads_s={upload_elapsed:.2f} downloads_s={elapsed:.2f}", flush=True)
    texture, size, oid = make_asset(root, 16)
    send_asset(client, objects + oid, auth, texture)
    with closing(HTTPConnection(urlsplit(peer.base).netloc, timeout=30)) as partial:
        partial.connect()
        partial.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        partial.request("GET", objects + oid, headers={"Authorization": auth})
        with partial.getresponse() as response:
            assert response.status == 200 and response.length == size
            assert len(response.read(1)) == 1
    return repo["id"], entries[-1]["oid"], oid, len(entries) - 1


def verify_download_records(root, env, repo_id, untouched, interrupted, completed):
    query = (f"SELECT count(*), sum(CASE WHEN oid IN ('{untouched}','{interrupted}') THEN 1 ELSE 0 END), "
             "count(DISTINCT last_used_at) FROM lfs_objects "
             f"WHERE repo_id={int(repo_id)} AND last_used_at <> ''")
    if env["FORGED_DB_DRIVER"] == "sqlite":
        with closing(sqlite3.connect(f"file:{root}/node/forged.db?mode=ro", uri=True)) as connection:
            counts = connection.execute(query).fetchone()
    else:
        _, pg = postgres_commands(env)
        result = pg("psql", env["FORGED_DATABASE_URL"], "-XAtq", "-c", query, capture=True)
        counts = tuple(map(int, result.split("|")))
    assert counts[:2] == (completed, 0), counts
    print(f"LFS access records={completed} timestamps={counts[2]}", flush=True)


def make_asset(root, mib=None):
    texture = root / "texture.bin"
    digest = hashlib.sha256()
    if mib is None:
        mib = asset_mib()
    with texture.open("wb") as file:
        for _ in range(mib):
            block = secrets.token_bytes(1 << 20)
            file.write(block)
            digest.update(block)
    size, oid = texture.stat().st_size, digest.hexdigest()
    return texture, size, oid


def send_asset(client, path, auth, texture, start=None):
    with texture.open("rb") as file:
        if start is not None:
            start.wait()
        client.request("PUT", path, file, auth, extra_headers={"Content-Length": str(texture.stat().st_size)})


def verify_lfs_download(client, path, auth, oid, texture=None, offset=None):
    headers = {"Authorization": auth}
    if offset is not None:
        headers.update({"Range": f"bytes={offset}-", "If-Range": f'"{oid}"'})
    received = hashlib.sha256()
    with client.http.open(Request(client.base + path, headers=headers), timeout=90) as response:
        if offset is None:
            assert response.status == 200
        else:
            size = texture.stat().st_size
            assert response.status == 206 and response.headers["Content-Range"] == f"bytes {offset}-{size - 1}/{size}"
            with texture.open("rb") as local:
                while offset:
                    block = local.read(min(1 << 20, offset))
                    assert block
                    received.update(block)
                    offset -= len(block)
        while block := response.read(1 << 20):
            received.update(block)
    assert received.hexdigest() == oid


def verify_lfs_concurrency(admin, peer, root):
    count = 8
    storage = "/api/orgs/assets/storage"
    objects = "/assets/game.git/info/lfs/objects/"
    admin.request("POST", "/api/orgs", {"name": "assets"}, expected=201)
    admin.request("POST", "/api/repos", {"owner": "assets", "name": "game", "is_private": True}, expected=201)
    members = []
    for i in range(count):
        name, password = f"artist-{i}", secrets.token_hex(16)
        admin.request("POST", "/api/admin/users", {
            "username": name, "email": f"{name}@example.test", "password": password,
        }, expected=201)
        admin.request("POST", "/api/orgs/assets/members", {"username": name, "role": "admin"}, expected=204)
        member = Client(admin.base)
        member.request("POST", "/api/auth/login", {"username": name, "password": password})
        token = member.request("POST", "/api/user/tokens", {"name": "Git LFS", "scopes": ["repo"]}, expected=201)
        members.append("Basic " + base64.b64encode(f"{name}:{token['plain']}".encode()).decode())

    texture, size, oid = make_asset(root)
    path = objects + oid
    admin.request("PUT", storage, {"quota_bytes": size}, expected=204)
    start = Barrier(count + 1, timeout=15)

    def transfer(index):
        client, auth = Client(peer.base if index % 2 else admin.base), members[index]
        target = objects + (oid.upper() if index % 2 else oid)
        send_asset(client, target, auth, texture, start)
        client = Client(admin.base if index % 2 else peer.base)
        batch = client.request("POST", objects + "batch", {
            "operation": "upload", "objects": [{"oid": oid, "size": size}],
        }, auth)
        assert batch["objects"] == [{"oid": oid, "size": size}], batch
        offset = index * size // count
        verify_lfs_download(client, path, auth, oid, texture, offset)

    with closing(HTTPConnection(urlsplit(admin.base).netloc, timeout=30)) as first:
        first.putrequest("PUT", path)
        first.putheader("Authorization", members[0])
        first.putheader("Content-Length", "2")
        first.endheaders(b"x")
        staging = root / "node" / "lfs"
        until(lambda: any(staging.rglob(".forged-object-*")))
        with ThreadPoolExecutor(max_workers=count) as pool:
            transfers = [pool.submit(transfer, index) for index in range(count)]
            start.wait()
            first.send(b"x")
            with first.getresponse() as rejection:
                assert rejection.status == 422
            for transfer_result in transfers:
                transfer_result.result()
        assert not any(staging.rglob(".forged-object-*"))
    client = Client(admin.base)
    client.request("PUT", path, b"corrupt", members[0], expected=422)
    client.request("GET", path, expected=(401, 404))
    usage = admin.request("GET", storage)
    assert usage["lfs_bytes"] == size and usage["reserved_bytes"] == 0, usage
    admin.request("PUT", storage, {"quota_bytes": size + 8192}, expected=204)
    start = Barrier(count, timeout=15)

    def compete(index):
        extra = secrets.token_bytes(8192)
        client = Client(peer.base if index % 2 else admin.base)
        target = objects + hashlib.sha256(extra).hexdigest()
        start.wait()
        status = client.request("PUT", target, extra, members[index], expected=(200, 507), return_status=True)
        if status == 507:
            client.request("GET", target, auth=members[index], expected=404)
            return False
        assert client.request("GET", target, auth=members[index]) == extra
        return True

    with ThreadPoolExecutor(max_workers=count) as pool:
        assert sum(pool.map(compete, range(count))) == 1
    usage = admin.request("GET", storage)
    assert usage["lfs_bytes"] == size + 8192 and usage["reserved_bytes"] == 0, usage
    print(f"Git LFS verified {count} concurrent writers and resumed reads of {size} bytes at exact quota.", flush=True)


def postgres_commands(env):
    pg_bin = os.environ.get("FORGED_TEST_PG_BIN")
    if pg_bin is None:
        pg_bin = subprocess.check_output(["pg_config", "--bindir"], text=True, env=env).strip()

    def pg(tool, *args, capture=False):
        result = subprocess.run(
            [Path(pg_bin) / tool, *map(str, args)], check=True, text=True, env=env,
            stdout=subprocess.PIPE if capture else subprocess.DEVNULL, timeout=35,
        )
        return result.stdout.strip() if capture else None

    return Path(pg_bin), pg


@contextmanager
def restore_environments(root, driver):
    env = {name: value for name, value in os.environ.items() if not name.startswith(("FORGED_", "PG"))}
    env.update(FORGED_DB_DRIVER=driver, FORGED_CI_REQUIRE_EXTERNAL_RUNNER="1", FORGED_BACKUP_SCHEDULE_HOURS="0",
               FORGED_BACKUP_PASSPHRASE=secrets.token_hex(24))
    if driver == "sqlite":
        yield env, env
        return

    pg_bin, pg = postgres_commands(env)
    db_dir, db_port = root / "postgres", port()
    pg("initdb", "-D", db_dir, "--username=postgres", "--auth=trust", "--no-locale")
    try:
        pg("pg_ctl", "-D", db_dir, "-l", root / "postgres.log", "-o",
           f"-h 127.0.0.1 -p {db_port} -c unix_socket_directories=''", "-w", "-t", 20, "start")
        pg("psql", "-X", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1", "-p", db_port, "-U", "postgres",
           "-c", "CREATE ROLE forged LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE",
           "-c", "CREATE DATABASE drill_source OWNER forged",
           "-c", "CREATE DATABASE drill_restored OWNER forged")
        env["PATH"] = str(pg_bin) + os.pathsep + env.get("PATH", os.defpath)
        address = f"postgres://forged@127.0.0.1:{db_port}"
        yield (
            dict(env, FORGED_DATABASE_URL=address + "/drill_source?sslmode=disable"),
            dict(env, FORGED_DATABASE_URL=address + "/drill_restored?sslmode=disable"),
        )
    finally:
        if (db_dir / "postmaster.pid").exists():
            pg("pg_ctl", "-D", db_dir, "-w", "-t", 20, "-m", "fast", "stop")


def seed_restore_organizations(client, root):
    identities = {}
    for org in ("restore-team", "other-team"):
        username, password = org + "-admin", secrets.token_hex(16)
        client.request("POST", "/api/admin/users", {
            "username": username, "email": f"{username}@example.test", "password": password,
        }, expected=201)
        client.request("POST", "/api/orgs", {"name": org}, expected=201)
        client.request("POST", f"/api/orgs/{org}/members", {"username": username, "role": "admin"}, expected=204)
        repo = client.request("POST", "/api/repos", {"owner": org, "name": "project", "is_private": True}, expected=201)
        member = Client(client.base)
        member.request("POST", "/api/auth/login", {"username": username, "password": password})
        pat = member.request("POST", "/api/user/tokens", {"name": "restore drill", "scopes": ["repo"]}, expected=201)["plain"]
        for path in ("user/keys", "user/tokens", "account/gpg-keys", "account/totp", "account/sessions"):
            member.request("GET", "/api/" + path, auth="Bearer " + pat, expected=403)
        member.request("POST", "/api/user/tokens", {"name": "site", "scopes": "repo,admin"}, expected=403)
        member.request("POST", "/api/user/tokens", {"name": "nested"}, auth="Bearer " + pat, expected=403)
        member.request("POST", "/api/user/tokens", {"name": "invalid", "scopes": ["unknown"]}, expected=400)
        key_token = member.request("POST", "/api/user/tokens",
                                   {"name": "SSH management", "scopes": ["repo", "account:ssh"]}, expected=201)
        key_auth = "Bearer " + key_token["plain"]
        key = root / (org + "-key")
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True, timeout=10)
        registered = member.request("POST", "/api/user/keys", {
            "title": "account key", "public_key": key.with_suffix(".pub").read_text(),
        }, auth=key_auth, expected=201)
        assert member.request("GET", "/api/user/keys", auth=key_auth)[0]["id"] == registered["id"]
        member.request("DELETE", f"/api/user/keys/{registered['id']}", auth=key_auth, expected=204)
        member.request("DELETE", f"/api/user/tokens/{key_token['token']['id']}", expected=204)
        registry = member.request("POST", "/api/registry/tokens", {"name": "restore drill"}, expected=201)["token"]
        basic = "Basic " + base64.b64encode(f"{username}:{pat}".encode()).decode()
        identities[org] = (repo["id"], basic, "Bearer " + pat, "Bearer " + registry)
    return identities


def verify_wrong_passphrase_is_rejected(command, env):
    wrong_passphrase = dict(env, FORGED_BACKUP_PASSPHRASE="incorrect drill passphrase")
    rejected = subprocess.run(command, env=wrong_passphrase, text=True, capture_output=True, timeout=120)
    assert rejected.returncode != 0 and "wrong passphrase" in rejected.stderr, rejected.stderr


def verify_restore_drill(driver):
    binary = SERVER_BINARY
    repo = "/api/repos/restore-team/project"
    git_repo = "/restore-team/project.git"
    forge_key = "/api/setup/ssh-fingerprint"
    artifact_content = b"pipeline bytes at the recovery point\n"
    release_content = b"release bytes at the recovery point\n"
    package_content = b"package bytes at the recovery point\n"
    release_path = "/restore-team/project/releases/download/v1/restore-sample.txt"
    package_path = "/api/registry/maven/restore-team/com/example/library/1.0/library-1.0.jar"
    other_package = "/api/registry/maven/other-team/com/example/library/1.0/library-1.0.jar"
    abandoned_receive = Path("repos/.forged-receive-interrupted")

    with tempfile.TemporaryDirectory(prefix=f"forged-restore-drill-{driver}-") as scratch:
        root = Path(scratch)
        data, recovered_data, checkout = root / "original", root / "recovered", root / "checkout"
        texture, asset_size, oid = make_asset(root)
        quota = asset_size + (64 << 20)
        archive_timeout = max(120, asset_size / (16 << 20))
        lfs_path = f"{git_repo}/info/lfs/objects/{oid}"
        archive = root / "drill.tar.gz"
        password = secrets.token_hex(16)
        with restore_environments(root, driver) as (source_env, target_env):
            initialize(binary, data, source_env, password, quiet=False)
            with server(binary, data, source_env) as original:
                original.request("POST", "/api/auth/login", {"username": "admin", "password": password})
                credential_client = Client(original.base)
                for scopes, expected in (("repo", 403), ("repo,admin", 200)):
                    token = original.request("POST", "/api/user/tokens", {"name": scopes, "scopes": scopes}, expected=201)
                    for path in ("/api/admin/users", "/api/runners"):
                        credential_client.request("GET", path, auth="Bearer " + token["plain"], expected=expected)
                    original.request("DELETE", f"/api/user/tokens/{token['token']['id']}", expected=204)
                identities = seed_restore_organizations(original, root)
                repo_id, basic, bearer, registry = identities["restore-team"]
                other_id, other_basic, other_bearer, other_registry = identities["other-team"]
                original.request("PUT", "/api/orgs/restore-team/storage", {"quota_bytes": quota}, expected=204)
                original.request("PUT", repo + "/secret-protection", {"mode": "block"})
                original.request("POST", repo + "/tag-protections",
                                 {"pattern": "release/*", "allowed_to_create": "administrators"}, expected=201)
                runner = original.request("POST", "/api/runners", {
                    "name": "restore-drill", "scope": "repo", "repo_id": repo_id, "labels": ["self-hosted"],
                }, expected=201)
                runner_auth = "Bearer " + runner["token"]
                seed_git_repo(checkout, original.base, basic, repo="project", owner="restore-team")
                other_checkout = root / "other-checkout"
                seed_git_repo(other_checkout, original.base, other_basic, repo="project", owner="other-team",
                              workflow=WORKFLOW.replace("Shared storage", "Other organization"))
                commit = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
                other_commit = git(other_checkout, other_basic, "rev-parse", "HEAD").stdout.strip()
                for days in (0, -1, 366):
                    original.request("POST", "/api/user/tokens", {"name": "invalid", "expires_in_days": days}, expected=400)
                scope = f"git:read:{repo_id}"
                original.request("POST", "/api/user/tokens", {"name": "mixed", "scopes": [scope, "repo"]}, expected=400)
                read = original.request("POST", "/api/user/tokens", {
                    "name": "checkout", "scopes": [scope], "expires_in_days": 1,
                }, expected=201)
                assert abs(read["token"]["expires_at"] - time.time() - 86400) < 60
                read_auth = "Basic " + base64.b64encode(("admin:" + read["plain"]).encode()).decode()
                git(checkout, read_auth, "ls-remote", original.base + git_repo)
                assert git(checkout, read_auth, "ls-remote", original.base + "/other-team/project.git", check=False).returncode
                assert git(checkout, read_auth, "push", original.base + git_repo, "HEAD:refs/heads/forbidden", check=False).returncode
                credential_client.request("GET", "/api/auth/me", auth="Bearer " + read["plain"], expected=401)
                key = original.request("GET", forge_key)["fingerprint"]
                assert key
                send_asset(credential_client, lfs_path, basic, texture)
                verify_lfs_download(credential_client, lfs_path, read_auth, oid)
                original.request("POST", repo + "/releases", {"tag": "v1"}, expected=201)
                original.request("PUT", repo + "/releases/v1/assets/restore-sample.txt", release_content, expected=201)
                credential_client.request("PUT", package_path, package_content, auth=registry, expected=201)
                credential_client.request("PUT", other_package, b"other organization package", auth=other_registry, expected=201)
                first_issue = original.request("POST", repo + "/issues", {
                    "title": "At the recovery point", "description": "Review the published archive",
                }, expected=201)
                issue_path = f"{repo}/issues/{first_issue['number']}"
                original.request("POST", issue_path + "/comments", {"body": "Verified v1"}, expected=201)
                original.request("POST", issue_path + "/action", {"action": "close"})

                def claim_job():
                    return credential_client.request("POST", "/api/runners/claim", auth=runner_auth, expected=(200, 204))

                claim = until(claim_job)
                job = claim["job"]
                assert job["commit_sha"] == commit and job["repo_id"] == repo_id, job
                job_headers = {"X-Job-Token": claim["token"]}
                credential_client.request("POST", f"/api/runners/jobs/{job['id']}/log",
                                          {"lines": [{"stream": "stdout", "line": "Recorded before backup"}]},
                                          auth=runner_auth, extra_headers=job_headers, expected=204)
                job_auth = "Bearer " + claim["token"]
                artifact_id = credential_client.request("PUT", "/api/ci/artifacts/restore-sample.txt", artifact_content,
                                                        auth=job_auth, expected=201)["id"]
                credential_client.request("PUT", "/api/ci/dependency-report", {"results": [{"packages": [
                    {"package": {"name": "restore-sample-package", "version": "1.0.0", "ecosystem": "npm"}},
                ]}]}, auth=job_auth, expected=201)
                credential_client.request("PUT", "/api/ci/sast-report", {
                    "version": "1.187.0", "paths": {"scanned": [".forge/workflow.yaml"]}, "errors": [], "results": [],
                }, auth=job_auth, expected=201)
                credential_client.request("POST", f"/api/runners/jobs/{job['id']}/status", {"status": "success", "exit_code": 0},
                                          auth=runner_auth, extra_headers=job_headers, expected=204)
                pipeline_path = f"{repo}/pipelines/{job['pipeline_id']}"

                def pipeline_succeeded():
                    return original.request("GET", pipeline_path)["pipeline"]["status"] == "success"

                until(pipeline_succeeded)
                (checkout / "README.md").write_text("Verified release contents\n")
                git(checkout, basic, "add", "README.md")
                git(checkout, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
                    "commit", "-qm", "Record release verification")
                reviewed = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
                git(checkout, basic, "push", "--atomic", original.base + git_repo,
                    "HEAD:refs/heads/change", "HEAD^:refs/heads/target")
                pr = original.request("POST", repo + "/prs", {
                    "title": "Release notes", "description": "Archive verified",
                    "source_branch": "change", "target_branch": "target",
                }, expected=201)
                pr_path = f"{repo}/prs/{pr['number']}"
                original.request("POST", pr_path + "/comments", {"body": "Ready to merge"}, expected=201)
                original.request("POST", pr_path + "/action", {"action": "merge"})
                records = {path: original.request("GET", path) for path in (
                    issue_path, issue_path + "/comments", pr_path, pr_path + "/comments", repo + "/releases/v1",
                )}
                assert records[issue_path]["state"] == "closed"
                assert records[pr_path]["state"] == "merged" and records[pr_path]["merge_commit"] == reviewed
                assert records[issue_path + "/comments"][0]["body"] == "Verified v1"
                assert records[pr_path + "/comments"][0]["body"] == "Ready to merge"
                history_path = repo + "/secret-protection/scan"
                original.request("POST", history_path + "?background=1", expected=202)

                def history_scanned():
                    report = original.request("GET", history_path)
                    return report if report["complete"] and not report["cleanup_pending"] else None

                history = until(history_scanned)

            # No app process writes to the source while the archive and dump
            # are captured. Reopen the source only to establish a later boundary.
            (data / abandoned_receive).mkdir()
            (data / abandoned_receive / "pre-receive").write_text("abandoned receive workspace\n")
            cmd = [binary, "backup", "--encrypt", "--data-dir", str(data)]
            if driver == "postgres":
                cmd.append("--pg-dump")
            began = time.monotonic()
            subprocess.run([*cmd, str(archive)], env=source_env, check=True, timeout=archive_timeout)
            backup_elapsed = time.monotonic() - began
            encrypted = archive.with_suffix(".gz.enc")
            assert encrypted.is_file() and not archive.exists()
            with server(binary, data, source_env) as original:
                original.request("POST", "/api/auth/login", {"username": "admin", "password": password})
                after_issue = original.request("POST", repo + "/issues", {"title": "Written after backup"}, expected=201)
                original.request("PUT", repo + "/files", {
                    "branch": "main", "path": "after-backup.txt", "content": "outside the archive", "message": "Advance source",
                })
                source_head = git(checkout, basic, "ls-remote", original.base + git_repo, "refs/heads/main").stdout.split()[0]
                assert source_head != commit

            # Hide the old paths while testing the restore so a stale path
            # cannot accidentally serve data from the original installation.
            offline_data = data.rename(root / "source-offline")
            restore_commands = []
            if driver == "postgres":
                dump = archive.with_suffix(".gz.pgdump.enc")
                assert dump.is_file() and not archive.with_suffix(".gz.pgdump").exists()
                restore_commands.append([binary, "restore", "--pg-dump", str(dump)])
            restore_commands.append([binary, "restore", "--data-dir", str(recovered_data), str(encrypted)])
            for command in restore_commands:
                verify_wrong_passphrase_is_rejected(command, target_env)
            assert not recovered_data.exists()
            began = time.monotonic()
            for command in restore_commands:
                subprocess.run(command, env=target_env, check=True, timeout=archive_timeout)
            assert not (recovered_data / abandoned_receive).exists()
            with server(binary, recovered_data, target_env) as recovered:
                ready_elapsed = time.monotonic() - began
                recovered.request("POST", "/api/auth/login", {"username": "admin", "password": password})
                credential_client = Client(recovered.base)
                assert recovered.request("GET", forge_key)["fingerprint"] == key
                assert credential_client.request("GET", repo, auth=bearer)["id"] == repo_id
                assert credential_client.request("GET", "/api/repos/other-team/project", auth=other_bearer)["id"] == other_id
                usage = recovered.request("GET", "/api/orgs/restore-team/storage")
                assert usage["quota_bytes"] == quota and usage["lfs_bytes"] == asset_size and usage["reserved_bytes"] == 0
                assert recovered.request("GET", repo + "/secret-protection")["effective_mode"] == "block"
                rules = recovered.request("GET", repo + "/tag-protections")
                assert len(rules) == 1 and rules[0]["pattern"] == "release/*"
                assert rules[0]["allowed_to_create"] == "administrators", rules
                git(root, basic, "clone", "-q", "--branch", "main", recovered.base + git_repo, "recovered-checkout")
                cloned = root / "recovered-checkout"
                assert git(cloned, basic, "rev-parse", "HEAD").stdout.strip() == commit
                assert (cloned / ".forge" / "workflow.yaml").read_text() == WORKFLOW
                other_remote = git(other_checkout, other_basic, "ls-remote",
                                   recovered.base + "/other-team/project.git", "refs/heads/main").stdout.split()
                assert other_remote == [other_commit, "refs/heads/main"], other_remote
                assert git(cloned, basic, "rev-parse", "origin/target").stdout.strip() == reviewed
                branches = recovered.request("GET", repo + "/branches?page=1&per_page=1&focus=target")
                assert branches["total"] == 3 and len(branches["items"]) == 1
                assert branches["focus"] == {"name": "target", "commit": reviewed}
                tree = repo + "/tree/target/"
                page = recovered.request("GET", tree + "?page=1&per_page=1")
                assert page["total"] == 2 and page["items"][0]["Name"] == ".forge"
                assert page["focus"]["Name"] == "README.md"
                assert page["focus"]["Size"] == (checkout / "README.md").stat().st_size
                assert recovered.request("GET", tree + "?page=2&per_page=1")["items"] == [page["focus"]]
                assert not recovered.request("GET", tree + "?page=3&per_page=1")["items"]
                recovered.request("GET", tree + "?page=0", expected=400)
                for path, record in records.items():
                    assert recovered.request("GET", path) == record, path
                recovered.request("GET", repo + f"/issues/{after_issue['number']}", expected=404)
                assert credential_client.request("GET", pipeline_path, auth=bearer)["pipeline"]["status"] == "success"
                logs = repo + f"/jobs/{job['id']}/logs"
                assert "Recorded before backup" in json.dumps(credential_client.request("GET", logs, auth=bearer))
                artifact_path = f"/api/ci/artifacts/download/{artifact_id}"
                assert credential_client.request("GET", artifact_path, auth=bearer) == artifact_content
                verify_lfs_download(credential_client, lfs_path, basic, oid)
                verify_lfs_download(credential_client, lfs_path, basic, oid, texture, asset_size - 4096)
                assert credential_client.request("GET", release_path, auth=bearer) == release_content
                assert credential_client.request("GET", package_path, auth=registry) == package_content
                assert credential_client.request("GET", other_package, auth=other_registry) == b"other organization package"
                dependency = pipeline_path + f"/dependency-reports/{job['id']}"
                sast = pipeline_path + f"/sast-reports/{job['id']}"
                assert credential_client.request("GET", dependency, auth=bearer)["package_count"] == 1
                assert credential_client.request("GET", sast, auth=bearer)["complete"]
                assert credential_client.request("GET", history_path, auth=bearer) == history

                for path in (repo, *records, pipeline_path, logs, artifact_path, release_path, dependency, sast, history_path):
                    credential_client.request("GET", path, auth=other_bearer, expected=(403, 404))
                credential_client.request("GET", lfs_path, auth=other_basic, expected=403)
                credential_client.request("GET", package_path, auth=other_registry, expected=(401, 403, 404))
                credential_client.request("GET", git_repo + "/info/refs?service=git-upload-pack", auth=other_basic, expected=403)

                recovered.request("POST", repo + "/issues", {"title": "Write on restored instance"}, expected=201)
                issues = repo + "/issues?state=all&view=summary&limit=1"
                first_page = recovered.request("GET", issues)
                assert len(first_page["items"]) == 1 and "description" not in first_page["items"][0]
                assert first_page["next"] == first_page["items"][0]["number"]
                second_page = recovered.request("GET", issues + f"&before={first_page['next']}")
                assert second_page["items"][0]["number"] == first_issue["number"] and not second_page["next"]
                prs = recovered.request("GET", repo + "/prs?state=merged&view=summary")
                assert prs["items"][0]["number"] == pr["number"] and prs["items"][0]["target_branch"] == "target"
                assert "description" not in prs["items"][0] and not prs["next"]
                recovered.request("GET", repo + "/prs?view=summary&limit=0", expected=400)
                credential_client.request("GET", issues, auth=other_bearer, expected=(403, 404))
                verify_asset = repo + "/releases/v1/assets/restore-sample.txt/digest"
                credential_client.request("GET", verify_asset, auth=other_bearer, expected=(403, 404))
                assert recovered.request("GET", verify_asset) == {
                    "size": len(release_content), "sha256": hashlib.sha256(release_content).hexdigest(),
                }
                history = repo + "/import/github-history"
                issue, pull = records[issue_path], records[pr_path]
                comment = records[pr_path + "/comments"][0]
                imported = {
                    "source": "restore-team/project",
                    "items": [
                        dict(issue, kind="issue", body=issue["description"]),
                        dict(pull, kind="issue", number=100, body=pull["description"], pull={
                            "base": "target", "head": "removed:change", "draft": False,
                            "base_sha": commit, "head_sha": reviewed, "merge_commit": reviewed,
                        }),
                        dict(comment, kind="comment", number=100),
                    ],
                }
                credential_client.request("POST", history, imported, auth=other_bearer, expected=(403, 404))
                conflict = dict(imported, items=[*imported["items"], {
                    "kind": "release", "tag": "v1", "id": 1, "draft": False, "prerelease": False,
                    "author": issue["author"], "created_at": issue["created_at"], "updated_at": issue["updated_at"],
                }])
                recovered.request("POST", history, conflict, expected=409)
                assert recovered.request("POST", history, imported) == {"inserted": 3, "existing": 0}
                assert recovered.request("POST", history, imported) == {"inserted": 0, "existing": 3}
                assert recovered.request("GET", issue_path) == issue
                copied = recovered.request("GET", repo + "/issues?state=all")[0]
                assert copied["github_key"] == f"restore-team/project#{issue['number']}"
                assert copied["number"] != issue["number"] and copied["state"] == "closed"
                migrated = repo + "/prs/100"
                assert recovered.request("GET", migrated)["merge_commit"] == reviewed
                assert recovered.request("GET", migrated + "/diff")["head_sha"] == reviewed
                notes = recovered.request("GET", migrated + "/comments")
                assert len(notes) == 1 and notes[0]["author"] == "github:" + comment["author"]
                assert notes[0]["body"] == comment["body"]
                verified_elapsed = time.monotonic() - began

            offline_data.rename(data)
            with server(binary, data, source_env) as original:
                original.request("POST", "/api/auth/login", {"username": "admin", "password": password})
                source_issues = original.request("GET", repo + "/issues")
                assert "Written after backup" in json.dumps(source_issues)
                assert "Write on restored instance" not in json.dumps(source_issues)
    print(f"Rust {driver} restore drill: encrypted backup {backup_elapsed:.2f}s, "
          f"restore to ready {ready_elapsed:.2f}s, "
          f"restore through verification {verified_elapsed:.2f}s. Verified Git, SSH identity, LFS ({asset_size} bytes), CI, "
          "issues, merged PRs, comments, release assets, packages, wrong-passphrase rejection, "
          "snapshot boundary and cross-organization access.")


def verify_postgres_replicas():
    with tempfile.TemporaryDirectory(prefix="forged-replicas-") as scratch:
        root = Path(scratch)
        data = root / "shared"
        password = secrets.token_hex(20)
        with restore_environments(root, "postgres") as (env, _):
            env["FORGED_PR_PLAN_CONCURRENCY"] = "1"
            env["FORGED_POSTGRES_POOL_LIMIT"] = "4"
            initialize(SERVER_BINARY, data, env, password)
            with server(SERVER_BINARY, data, env) as first, server(SERVER_BINARY, data, env) as second:
                first.request("POST", "/api/auth/login", {"username": "admin", "password": password})
                token = first.request("POST", "/api/user/tokens", {"name": "failover"}, expected=201)["plain"]
                basic = "Basic " + base64.b64encode(f"admin:{token}".encode()).decode()
                verify_process_failover(first, second, root / "checkout", password, basic, "Bearer " + token)
                verify_contended_claim(second, root / "claim", basic, "Bearer " + token, env)
                verify_concurrent_merge(second, root / "checkout", basic, "Bearer " + token, env)


def verify_contended_claim(client, checkout, basic, bearer, env):
    repo = client.request("POST", "/api/repos", {"name": "claim", "is_private": True}, auth=bearer, expected=201)
    runner = client.request("POST", "/api/runners", {
        "name": "claim-runner", "scope": "repo", "repo_id": repo["id"], "labels": ["self-hosted"],
    }, auth=bearer, expected=201)
    runner_auth = "Bearer " + runner["token"]
    seed_git_repo(checkout, client.base, basic, "claim")
    psql = ["psql", "-XAtq", env["FORGED_DATABASE_URL"], "-v", "ON_ERROR_STOP=1"]
    ready = ("SELECT 1 FROM jobs j JOIN pipelines p ON p.id=j.pipeline_id "
             f"WHERE p.repo_id={int(repo['id'])} AND j.status='queued-external'")
    until(lambda: subprocess.check_output(psql + ["-c", ready], env=env, text=True).strip() == "1")
    with ThreadPoolExecutor(1) as worker, subprocess.Popen(
        psql, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as writer:
        writer.stdin.write("BEGIN; SELECT 1 FROM ci_workspace_dispatch WHERE workspace_id IN "
                           f"(SELECT workspace_id FROM repository_workspaces WHERE repo_id={int(repo['id'])}) FOR UPDATE;\n")
        writer.stdin.flush()
        assert writer.stdout.readline().strip() == "1"
        request = worker.submit(client.request, "POST", "/api/runners/claim", auth=runner_auth,
                                extra_headers={"Prefer": "wait=2"})
        try:
            request.result(timeout=0.3)
            raise AssertionError("claimed a job while the workspace was locked")
        except TimeoutError:
            pass
        finally:
            writer.stdin.write("COMMIT;\n")
            writer.stdin.close()
        assignment = request.result(timeout=3)
    assert assignment["job"]["repo_id"] == repo["id"]
    finish_shared_job(client, runner_auth, assignment)
    print("Runner claimed queued work on the same long poll after workspace lock release.")


def verify_concurrent_merge(client, checkout, basic, bearer, env):
    burst = range(6)
    git(checkout, basic, "-c", "user.name=Forge", "-c", "user.email=forge@example.test",
        "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "Concurrent merge")
    head = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
    git(checkout, basic, "push", "-q", client.base + "/admin/failover.git", "HEAD:refs/heads/change",
        "HEAD^:refs/heads/stable", "HEAD:refs/heads/backport", "HEAD^:refs/heads/test", "HEAD:refs/heads/topic",
        "HEAD^:refs/heads/review", "HEAD:refs/heads/revision", "HEAD:refs/heads/parallel",
        "HEAD^:refs/heads/checkpoint", "HEAD^:refs/heads/advanced", "HEAD:refs/heads/same-result",
        "HEAD^:refs/heads/original", "HEAD:refs/heads/moving-source",
        *(ref for i in burst for ref in (f"HEAD:refs/heads/change-{i}", f"HEAD^:refs/heads/base-{i}")))
    path = "/api/repos/admin/failover/prs"

    def open_pull(source, target, endpoint=path):
        pull = client.request("POST", endpoint, {"title": source, "head": source, "base": target},
                              auth=bearer, expected=201)
        return endpoint + f"/{pull['number']}"

    def merge(pull, stale=False):
        result = client.request("POST", pull + "/action", {"action": "merge"}, auth=bearer,
                                expected=409 if stale else 200)
        merged = client.request("GET", pull, auth=bearer)
        if stale:
            assert "branch changed" in result["error"] and merged["state"] == "open"
        else:
            assert merged["state"] == "merged" and merged["merge_commit"] == head

    psql = ["psql", "-XAtq", env["FORGED_DATABASE_URL"], "-v", "ON_ERROR_STOP=1"]

    def advance(parent):
        return git(checkout, basic, "-c", "user.name=Forge", "-c", "user.email=forge@example.test",
                   "commit-tree", "HEAD^{tree}", "-p", parent, "-m", "Competing change").stdout.strip()

    competing = advance("HEAD^")
    stale = {
        open_pull("revision", "review"): ("review", competing),
        open_pull("same-result", "advanced"): ("advanced", head),
        open_pull("moving-source", "original"): ("moving-source", advance("HEAD")),
    }
    independent = open_pull("backport", "stable")
    client.request("POST", "/api/orgs", {"name": "release"}, auth=bearer, expected=201)
    client.request("POST", "/api/repos", {"owner": "release", "name": "service", "is_private": True},
                   auth=bearer, expected=201)
    remote = client.base + "/release/service.git"
    git(checkout, basic, "push", "-q", remote, "HEAD^:refs/heads/main", "HEAD:refs/heads/change")
    cases = [
        (None, "SELECT 1 FROM repo_counters WHERE repo_id=(SELECT id FROM repos WHERE name='failover') FOR UPDATE"),
        (open_pull("change", "main"), "UPDATE repos SET description='Updated' WHERE name='failover' RETURNING 1"),
        (independent, "SELECT 1 FROM pull_requests WHERE source_branch='backport' FOR UPDATE"),
        *((pull_path, f"SELECT 1 FROM pull_requests WHERE repo_id=(SELECT id FROM repos WHERE name='failover') "
                       f"AND number={int(pull_path.rsplit('/', 1)[1])} FOR UPDATE") for pull_path in stale),
    ]
    for path_to_merge, statement in cases:
        with ThreadPoolExecutor(len(burst) + 2) as workers, subprocess.Popen(
            psql, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        ) as writer:
            writer.stdin.write(f"BEGIN; {statement}; SELECT pg_backend_pid();\n")
            writer.stdin.flush()
            assert writer.stdout.readline().strip() == "1"
            pid = int(writer.stdout.readline())
            future = (workers.submit(merge, path_to_merge, path_to_merge in stale)
                      if path_to_merge else workers.submit(client.request, "POST", path,
                          {"title": "parallel", "head": "parallel", "base": "checkpoint"}, auth=bearer, expected=409))
            try:
                query = f"SELECT EXISTS (SELECT FROM pg_stat_activity WHERE {pid} = ANY(pg_blocking_pids(pid)))"
                until(lambda: subprocess.check_output(psql + ["-c", query], env=env, text=True).strip() == "t", timeout=10)
                if path_to_merge is None:
                    waiting = [workers.submit(open_pull, f"change-{i}", f"base-{i}") for i in burst]
                    pull = workers.submit(open_pull, "change", "main", "/api/repos/release/service/prs").result(timeout=8)
                    workers.submit(git, checkout, basic, "push", "-q", client.base + "/admin/failover.git",
                                   competing + ":refs/heads/checkpoint").result(timeout=8)
                    assert not future.done()
                    assert all(not request.done() for request in waiting)
                elif path_to_merge == independent:
                    workers.submit(merge, open_pull("topic", "test")).result(timeout=8)
                    assert not future.done()
                elif path_to_merge in stale:
                    branch, commit = stale[path_to_merge]
                    git(checkout, basic, "push", "-q", client.base + "/admin/failover.git", commit + ":refs/heads/" + branch)
                    assert not future.done()
            finally:
                writer.stdin.write("COMMIT;\n")
                writer.stdin.close()
            result = future.result()
            if path_to_merge is None:
                assert "branches changed" in result["error"]
                numbers = sorted(int(request.result(timeout=8).rsplit("/", 1)[1]) for request in waiting)
                assert numbers == list(range(numbers[0], numbers[0] + len(burst)))
                assert all(pr["source_branch"] != "parallel" for pr in client.request("GET", path, auth=bearer))
                print("Independent PR creation verified while another repository counter was locked. Concurrent PRs exceeded pool capacity and received consecutive numbers.")
                print("A blocked PR left its target writable and rolled back after the target changed.")
    expected = {"refs/heads/" + branch: commit for branch, commit in stale.values()}
    expected["refs/heads/original"] = git(checkout, basic, "rev-parse", "HEAD^").stdout.strip()
    actual = git(checkout, basic, "ls-remote", client.base + "/admin/failover.git", *expected)
    assert {ref: sha for sha, ref in (line.split() for line in actual.stdout.splitlines())} == expected
    print("PostgreSQL concurrent publication verified, including source, target and same-result races.")
    policy = "/api/groups/merge-approvals?path=release"
    client.request("PUT", policy, {"branch": "main", "required_approvals": 1}, auth=bearer)
    extra = ("refs/heads/publish-test", "refs/tags/publish-test")
    denied_push = git(checkout, basic, "push", "--atomic", remote, "HEAD:refs/heads/main",
                      *("HEAD:" + ref for ref in extra), check=False)
    assert denied_push.returncode and "organization approval policy" in denied_push.stderr, denied_push.stderr
    assert not git(checkout, basic, "ls-remote", remote, *extra).stdout
    denied = client.request("POST", pull + "/action", {"action": "merge"}, auth=bearer, expected=403)
    assert "organization approvals" in denied["error"]
    assert client.request("GET", pull, auth=bearer)["state"] == "open"
    assert git(checkout, basic, "ls-remote", remote, "refs/heads/main").stdout.split()[0] == git(
        checkout, basic, "rev-parse", "HEAD^").stdout.strip()
    client.request("PUT", policy, {"branch": "main", "required_approvals": 0}, auth=bearer)
    merge(pull)
    print("Organization approval changes verified at publication.")
    (checkout / "revision.txt").write_text("Ready for review\n")
    git(checkout, basic, "add", "revision.txt")
    git(checkout, basic, "-c", "user.name=Forge", "-c", "user.email=forge@example.test",
        "-c", "commit.gpgsign=false", "commit", "-qm", "Prepare release")
    git(checkout, basic, "push", "-q", remote, competing + ":refs/heads/next", "HEAD:refs/heads/proposal")
    pull = open_pull("proposal", "next", "/api/repos/release/service/prs")
    client.request("POST", pull + "/action", {"action": "merge", "style": "rebase"}, auth=bearer)
    git(checkout, basic, "fetch", "-q", remote, "refs/heads/next")
    merged = client.request("GET", pull, auth=bearer)
    assert merged["state"] == "merged" and merged["merge_commit"] == git(checkout, basic, "rev-parse", "FETCH_HEAD").stdout.strip()
    git(checkout, basic, "merge-base", "--is-ancestor", competing, "FETCH_HEAD")
    assert git(checkout, basic, "show", "FETCH_HEAD:revision.txt").stdout == "Ready for review\n"
    print("Rebased publication preserved the target and proposed content.")


def verify_process_failover(first, second, checkout, password, basic, bearer):
    deliveries = Queue()
    release = Event()

    class Receiver(BaseHTTPRequestHandler):
        def do_POST(self):
            payload = self.rfile.read(int(self.headers["Content-Length"]))
            deliveries.put((self.headers.get("X-Forged-Delivery"), payload))
            if release.wait(timeout=15):
                self.send_response(204)
                self.end_headers()

        def log_message(self, *_):
            pass

    first.request("POST", "/api/auth/login", {"username": "admin", "password": password})
    repo = first.request("POST", "/api/repos", {"name": "failover", "is_private": True}, expected=201)
    runner = first.request("POST", "/api/runners", {
        "name": "failover-runner", "scope": "repo", "repo_id": repo["id"], "labels": ["self-hosted"],
    }, expected=201)
    runner_auth = "Bearer " + runner["token"]
    webhooks = "/api/repos/admin/failover/webhooks"
    with ThreadingHTTPServer(("127.0.0.1", 0), Receiver) as receiver:
        listening = Thread(target=receiver.serve_forever, daemon=True)
        listening.start()
        try:
            hook = first.request("POST", webhooks, {
                "url": f"http://127.0.0.1:{receiver.server_port}/events", "events": ["push"],
            }, expected=201)
            # Make the first process acquire the lease before forcing its exit.
            second.process.send_signal(signal.SIGSTOP)
            try:
                seed_git_repo(checkout, first.base, basic, "failover")
                delivery_id, payload = deliveries.get(timeout=12)
                assert delivery_id and json.loads(payload)["data"]["ref"] == "refs/heads/main"
                unavailable_since = time.monotonic()
                first.process.kill()
                assert first.process.wait(timeout=10) == -signal.SIGKILL
            finally:
                second.process.send_signal(signal.SIGCONT)
                release.set()

            until(second.ready)
            sha = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
            remote = git(checkout, basic, "ls-remote", second.base + "/admin/failover.git", "refs/heads/main")
            assert remote.stdout.split() == [sha, "refs/heads/main"]
            read_elapsed = time.monotonic() - unavailable_since

            def claim():
                return second.request("POST", "/api/runners/claim", auth=runner_auth, expected=(200, 204))

            claimed = until(claim)
            job = claimed["job"]
            assert job["repo_id"] == repo["id"] and job["commit_sha"] == sha
            claim_elapsed = time.monotonic() - unavailable_since
            second.request("POST", f"/api/runners/jobs/{job['id']}/status", {"status": "success"},
                           auth=runner_auth, extra_headers={"X-Job-Token": claimed["token"]}, expected=204)

            assert deliveries.get(timeout=45) == (delivery_id, payload)

            def delivered():
                history = second.request("GET", f"{webhooks}/{hook['id']}/deliveries", auth=bearer)
                return any(str(item["id"]) == delivery_id and item["status"] == "success"
                           and item["last_status"] == 204 for item in history)

            until(delivered)
            print(f"Forge process failover: private Git read {read_elapsed:.2f}s, Runner claim {claim_elapsed:.2f}s, "
                  f"webhook retry verified {time.monotonic() - unavailable_since:.2f}s after process loss.")
        finally:
            release.set()
            receiver.shutdown()
            listening.join()


def verify_shared_backup_takeover(binary, root, a, b, env, password, basic, registry_auth, usage_sample,
                                  *, repo_id, expected_head, payloads):
    backups = root / "backups"
    backups.mkdir()
    for data in (a, b):
        destination = data / "backups"
        if destination.is_dir():
            destination.rmdir()
        destination.symlink_to(backups, target_is_directory=True)

    wrappers = root / "backup-test-bin"
    wrappers.mkdir()
    marker = root / "dump-started"
    pg_dump = wrappers / "pg_dump"
    pg_dump.write_text('''#!/bin/sh
parent=$PPID
: > "$FORGED_TEST_DUMP_STARTED"
while kill -0 "$parent" 2>/dev/null; do sleep 0.1; done
exit 1
''')
    pg_dump.chmod(0o700)
    scheduled = dict(env, FORGED_BACKUP_SCHEDULE_HOURS="24", FORGED_BACKUP_PASSPHRASE=secrets.token_hex(16))
    stalled = dict(scheduled, PATH=str(wrappers) + os.pathsep + os.environ["PATH"], FORGED_TEST_DUMP_STARTED=str(marker))
    with server(binary, a, stalled) as first:
        until(marker.is_file)
        with server(binary, b, scheduled) as second:
            second.request("POST", "/api/auth/login", {"username": "admin", "password": password})
            second.request("POST", "/api/admin/system/backups", expected=409)
            assert not list(backups.glob("forged-*.tar.gz.enc"))
            assert len(list(backups.glob(".forged-snapshot-work-*"))) == 1

            first.process.kill()
            assert first.process.wait(timeout=10) == -signal.SIGKILL

            def published():
                files = list(backups.glob("forged-*.tar.gz.enc"))
                if files and not list(backups.glob(".forged-snapshot-work-*")):
                    assert len(files) == 1
                    return files[0]
                return None

            archive = until(published)
            verified, = second.request("GET", "/api/admin/system/backups?verify=1")
            assert verified["healthy"] and verified["encrypted"] and verified["name"] == archive.name

    restored = root / "backup-restore"
    subprocess.run([binary, "restore", "--data-dir", str(restored), str(archive)], env=scheduled, check=True)
    assert (repository_git_dir(restored, repo_id) / "HEAD").is_file()
    assert (restored / "registry" / "blobs" / "sha256").is_dir()
    if restore_url := os.environ.get("FORGED_TEST_OBJECTS_BACKUP_RESTORE_URL"):
        target = dict(scheduled, FORGED_DATABASE_URL=restore_url, FORGED_BACKUP_SCHEDULE_HOURS="0")
        subprocess.run([binary, "restore", "--pg-dump", str(archive)], env=target, check=True)
        with server(binary, restored, target) as recovered:
            recovered.request("POST", "/api/auth/login", {"username": "admin", "password": password})
            git(root, basic, "clone", "-q", "--single-branch", "--branch", "main",
                recovered.base + "/admin/shared.git", "backup-checkout")
            assert git(root / "backup-checkout", basic, "rev-parse", "HEAD").stdout.strip() == expected_head
            digest = "sha256:" + hashlib.sha256(b"abcdef").hexdigest()
            assert recovered.request("GET", "/v2/admin/shared-package/blobs/" + digest, auth=registry_auth) == b"abcdef"
            for path, authorization, content in payloads:
                assert recovered.request("GET", path, auth=authorization) == content, path
            cache = recovered.request("POST", "/api/repos/admin/shared/ci/cache/lookup", {"key": "second"})
            assert cache == {"hit": False}, cache
            usage_history = recovered.request("GET", "/api/orgs/packages-team/usage")
            assert usage_sample in usage_history["days"], usage_history
            print("Encrypted failover backup verified: PostgreSQL metadata, private Git and registry content restored.")


def migrate(binary, data, env, target, files, artifacts, release_assets):
    result = subprocess.run(
        [binary, "migrate-objects", "--data-dir", str(data), "--to", target], env=env,
        check=True, text=True, stdout=subprocess.PIPE,
    )
    assert f"Moved {files} LFS objects and {artifacts} CI artifacts and {release_assets} release assets" in result.stdout, result.stdout


def claim_shared_job(client, runner_auth, repo_id, commit, branch):
    def claim():
        return client.request("POST", "/api/runners/claim", auth=runner_auth, expected=(200, 204))

    assignment = until(claim)
    job = assignment["job"]
    assert (job["repo_id"], job["commit_sha"], job["ref"]) == (repo_id, commit, branch), job
    return assignment


def finish_shared_job(client, runner_auth, assignment):
    client.request("POST", f"/api/runners/jobs/{assignment['job']['id']}/status",
                   {"status": "success", "exit_code": 0}, auth=runner_auth,
                   extra_headers={"X-Job-Token": assignment["token"]}, expected=204)


def main():
    binary = SERVER_BINARY
    options = {name: os.environ[name] for name in ("FORGED_S3_BUCKET", "FORGED_S3_ENDPOINT")}
    options["FORGED_S3_PREFIX"] = "forged-test-" + secrets.token_hex(8)
    env = {name: value for name, value in os.environ.items() if not name.startswith("FORGED_")}
    env.update(FORGED_DB_DRIVER="postgres", FORGED_DATABASE_URL=os.environ["FORGED_TEST_OBJECTS_DATABASE_URL"],
               FORGED_CI_REQUIRE_EXTERNAL_RUNNER="1", FORGED_BACKUP_SCHEDULE_HOURS="0")
    shared_env = dict(env, **options)
    password = secrets.token_hex(16)
    lfs_payload = b"legacy LFS bytes"
    lfs_large = b"multipart LFS" * (70 * 1024 * 1024 // 13)
    upload_artifact = "/api/ci/artifacts/"
    release_api = "/api/repos/admin/shared/releases"
    release_download = "/admin/shared/releases/download/v1/"
    workflow_cache = "/api/ci/workflow-cache"
    workflow_key = workflow_cache + "?key=runner-dependencies&version=cache-v1"

    with tempfile.TemporaryDirectory(prefix="forged-shared-storage-") as scratch:
        root = Path(scratch)
        a, b = root / "node-a", root / "node-b"
        checkout = root / "checkout"
        initialize(binary, a, env, password)
        with server(binary, a, env) as local:
            local.request("POST", "/api/auth/login", {"username": "admin", "password": password})
            repo = local.request("POST", "/api/repos", {"name": "shared", "is_private": True}, expected=201)
            pat = local.request("POST", "/api/user/tokens", {"name": "shared-storage", "scopes": ["repo"]}, expected=201)["plain"]
            basic = "Basic " + base64.b64encode(f"admin:{pat}".encode()).decode()
            bearer = "Bearer " + pat
            registry_token = local.request("POST", "/api/registry/tokens", {"name": "shared-oci"}, expected=201)["token"]
            registry_auth = "Basic " + base64.b64encode(f"admin:{registry_token}".encode()).decode()
            runner = local.request("POST", "/api/runners", {
                "name": "shared-storage-runner", "scope": "repo", "repo_id": repo["id"], "labels": ["self-hosted"],
            }, expected=201)
            runner_auth = "Bearer " + runner["token"]
            seed_git_repo(checkout, local.base, basic)
            legacy_commit = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
            legacy_job = claim_shared_job(local, runner_auth, repo["id"], legacy_commit, "main")
            lfs_path = upload_lfs(local, basic, lfs_payload)
            legacy_artifact = local.request(
                "PUT", upload_artifact + "legacy.txt", b"legacy artifact",
                auth="Bearer " + legacy_job["token"], expected=201,
            )
            finish_shared_job(local, runner_auth, legacy_job)
            local.request("POST", release_api, {"tag": "v1"}, auth=bearer, expected=201)
            local.request("PUT", release_api + "/v1/assets/legacy.txt", b"legacy release", auth=bearer, expected=201)
            unused_blob, kept_blobs = seed_registry_gc(local, registry_auth, env["FORGED_DATABASE_URL"])

        migrate(binary, a, shared_env, "s3", 1, 1, 1)
        migrate(binary, a, shared_env, "s3", 0, 0, 0)
        b.mkdir()
        # Model two replicas with shared POSIX volumes and identity files.
        for name in ("repos", "registry"):
            (b / name).symlink_to(a / name, target_is_directory=True)
        for name in (".internal_token", "ssh_host_ed25519"):
            os.link(a / name, b / name)
        with ExitStack() as servers:
            first = servers.enter_context(server(binary, a, shared_env))
            second = servers.enter_context(server(binary, b, shared_env))
            # Use fresh leases in shared-storage mode. Write the workflow
            # cache under the default branch, then read it from a feature job.
            git(checkout, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
                "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "Exercise shared Runner storage")
            shared_commit = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
            git(checkout, basic, "push", "-q", first.base + "/admin/shared.git", "HEAD:refs/heads/main")
            writing_job = claim_shared_job(second, runner_auth, repo["id"], shared_commit, "main")
            job = "Bearer " + writing_job["token"]
            artifact = first.request("PUT", upload_artifact + "current.txt", b"shared artifact", auth=job, expected=201)
            assert second.request("GET", upload_artifact + "download/by-name/current.txt", auth=job) == b"shared artifact"
            finish_shared_job(second, runner_auth, writing_job)
            cached = second.request("PUT", workflow_key, b"runner cache", auth=job, expected=201)
            second.request("PUT", workflow_key, b"duplicate", auth=job, expected=409)
            verify_shared_git(first, second, checkout, basic, bearer)
            feature_commit = git(root / "peer-checkout", basic, "rev-parse", "HEAD").stdout.strip()
            reading_job = claim_shared_job(second, runner_auth, repo["id"], feature_commit, "shared-storage-test")
            reading_auth = "Bearer " + reading_job["token"]
            lookup = first.request("POST", workflow_cache + "/lookup",
                                   {"key": "runner-dependencies", "version": "cache-v1"}, auth=reading_auth)
            assert lookup["hit"] and lookup["id"] == cached["id"], lookup
            assert first.request("GET", workflow_cache + f"/{cached['id']}", auth=reading_auth) == b"runner cache"
            finish_shared_job(first, runner_auth, reading_job)

            verify_registry_gc(second, registry_auth, unused_blob, kept_blobs, b / "registry")
            verify_shared_registry(first, second, registry_auth)
            verify_organization_registry(first, second, password, root / "membership-audit.ndjson")
            verify_protected_tags(root, a, first, second, basic)
            assert second.request("GET", lfs_path, auth=basic) == lfs_payload
            assert second.request("GET", upload_artifact + f"download/{legacy_artifact['id']}", auth=bearer) == b"legacy artifact"
            second.request("GET", lfs_path, expected=401)
            assert second.request("GET", release_download + "legacy.txt", auth=bearer) == b"legacy release"
            second.request("GET", release_download + "legacy.txt", expected=403)
            second.request("PUT", release_api + "/v1/assets/current.txt", b"shared release", auth=bearer, expected=201)
            assert first.request("GET", release_download + "current.txt", auth=bearer) == b"shared release"
            large_path = upload_lfs(first, basic, lfs_large)
            assert hashlib.sha256(second.request("GET", large_path, auth=basic)).digest() == hashlib.sha256(lfs_large).digest()
            for cache_key in ("first", "second"):
                first.request("POST", f"/api/repos/admin/shared/ci/cache/upload?key={cache_key}", cache_key.encode(), auth=bearer, expected=201)
            anonymous = Client(second.base, second.process)
            for cache_key in ("first", "second"):
                cache = second.request("POST", "/api/repos/admin/shared/ci/cache/lookup", {"key": cache_key}, auth=bearer)
                assert cache["hit"], cache
                assert second.request("GET", cache["download_url"], auth=bearer) == cache_key.encode()
                anonymous.request("GET", cache["download_url"], expected=401)
            verify_process_failover(first, second, root / "failover", password, basic, bearer)
            assert second.request("GET", lfs_path, auth=basic) == lfs_payload
            assert second.request("GET", upload_artifact + f"download/{artifact['id']}", auth=bearer) == b"shared artifact"
            assert second.request("GET", release_download + "current.txt", auth=bearer) == b"shared release"
        migrate(binary, b, shared_env, "local", 2, 2, 2)
        migrate(binary, b, shared_env, "local", 0, 0, 0)
        with server(binary, b, env) as restored:
            assert restored.request("GET", lfs_path, auth=basic) == lfs_payload
            assert hashlib.sha256(restored.request("GET", large_path, auth=basic)).digest() == hashlib.sha256(lfs_large).digest()
            assert restored.request("GET", upload_artifact + f"download/{legacy_artifact['id']}", auth=bearer) == b"legacy artifact"
            assert restored.request("GET", upload_artifact + f"download/{artifact['id']}", auth=bearer) == b"shared artifact"
            assert restored.request("GET", release_download + "legacy.txt", auth=bearer) == b"legacy release"
            assert restored.request("GET", release_download + "current.txt", auth=bearer) == b"shared release"
            restored.request("POST", "/api/auth/login", {"username": "admin", "password": password})

            def latest_sample():
                history = restored.request("GET", "/api/orgs/packages-team/usage")
                return next((day for day in reversed(history["days"]) if day["storage"]), None)

            usage_sample = until(latest_sample)
            assert usage_sample["storage"]["package_bytes"] == 9, usage_sample
            assert usage_sample["storage"]["observed_at"], usage_sample
        verify_shared_backup_takeover(
            binary, root, a, b, env, password, basic, registry_auth, usage_sample,
            repo_id=repo["id"], expected_head=shared_commit,
            payloads=(
                (lfs_path, basic, lfs_payload),
                (upload_artifact + f"download/{artifact['id']}", bearer, b"shared artifact"),
                (release_download + "current.txt", bearer, b"shared release"),
            ),
        )
    print("Shared storage verified: Git, SSH identity, OCI, npm, Maven, PyPI, private LFS, CI artifacts, CI cache, release assets and local cutover.")
    print("Registry collection verified: orphan removed, untagged OCI children and recently retried upload still readable.")
    print("Process failover verified: peer served Git and stored objects, accepted a queued CI job, and retried an in-flight webhook.")
    print("Backup failover verified: the peer cleared a stopped owner's workspace and published one verified encrypted archive.")


def configure_receive_recovery_gate(gate, repository_root, env):
    gate.mkdir()
    git_binary = which("git", path=env["PATH"])
    if git_binary is None:
        raise RuntimeError("git is required for the receive recovery drill")
    wrapper = gate / "git"
    hook = gate / "forge-hook"
    wrapper.write_text(f"""#!/bin/sh
if [ -f {quote(str(gate / "armed"))} ] && [ -n "${{FORGED_REF_EXECUTABLE:-}}" ]; then
  case "${{FORGED_REPO_PATH:-}}" in
    {quote(str(repository_root.resolve()))}/*)
      for arg do
        if [ "$arg" = receive-pack ]; then
          export RECOVERY_REAL_FORGE_HOOK="$FORGED_REF_EXECUTABLE"
          export FORGED_REF_EXECUTABLE={quote(str(hook))}
          break
        fi
      done
      ;;
  esac
fi
exec {quote(git_binary)} "$@"
""")
    hook.write_text(f"""#!/bin/sh
case "$1" in
  git-check-receive)
    test -S "$FORGED_RECEIVE_SOCKET" || exit 1
    test -z "${{FORGED_DATABASE_URL+x}}${{PGPASSWORD+x}}${{PGPASSFILE+x}}" || exit 1
    if [ -f {quote(str(gate / "disconnect"))} ]; then
      unset FORGED_RECEIVE_SOCKET
      exec "$RECOVERY_REAL_FORGE_HOOK" "$@"
    fi
    "$RECOVERY_REAL_FORGE_HOOK" "$@" || exit $?
    : > {quote(str(gate / "push-authorized"))}
    while [ ! -f {quote(str(gate / "finish-push"))} ]; do sleep 0.1; done
    ;;
  git-record-ref-transaction)
    if [ "$2" = committed ]; then
      # Git has changed the ref. Hold the callback before it records the
      # commit so the restarted server has to reconcile the prepared entry.
      printf '%s\n' "$PPID" > {quote(str(gate / "receive-pack.pid"))}
      while [ ! -f {quote(str(gate / "release-committed-hook"))} ]; do sleep 0.1; done
      exit 0
    fi
    exec "$RECOVERY_REAL_FORGE_HOOK" "$@"
    ;;
  *) exec "$RECOVERY_REAL_FORGE_HOOK" "$@" ;;
esac
""")
    wrapper.chmod(0o700)
    hook.chmod(0o700)
    return dict(env, PATH=str(gate) + os.pathsep + env["PATH"])


def stage_push_during_failure(stack, gate, git_dir, journal, repo_id, client, checkout, basic):
    authorized, release = gate / "push-authorized", gate / "finish-push"
    committed, release_commit = gate / "receive-pack.pid", gate / "release-committed-hook"
    (gate / "armed").touch()
    stack.callback((gate / "armed").unlink, missing_ok=True)

    executor = stack.enter_context(ThreadPoolExecutor(max_workers=1))
    stack.callback(release.touch)
    stack.callback(release_commit.touch)
    ref = "refs/heads/during-switch"
    expected = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()
    disconnect = gate / "disconnect"
    disconnect.touch()
    denied = git(checkout, basic, "push", "-q", client.base + "/admin/switch.git", "HEAD:" + ref, check=False)
    disconnect.unlink()
    assert denied.returncode and "push policy unavailable" in denied.stderr, denied.stderr
    assert git(checkout, basic, "--git-dir", str(git_dir), "show-ref", "--verify", "--quiet", ref, check=False).returncode == 1
    running = executor.submit(
        git, checkout, basic, "push", "-q", client.base + "/admin/switch.git", "HEAD:" + ref, check=False,
    )
    until(authorized.is_file)
    (gate / "armed").unlink(missing_ok=True)

    def finish():
        release.touch()
        pid = int(until(lambda: committed.read_text().strip() if committed.is_file() else ""))
        actual = git(checkout, basic, "--git-dir", str(git_dir), "show-ref", "--hash", "--verify", ref)
        assert actual.stdout.strip() == expected, actual.stdout
        # Bind the signal to this process on Linux, even if its numeric PID
        # is reused between inspection and delivery.
        pidfd = os.pidfd_open(pid) if hasattr(os, "pidfd_open") and hasattr(signal, "pidfd_send_signal") else None
        try:
            process = subprocess.check_output(["ps", "-p", str(pid), "-o", "ppid=", "-o", "comm="], text=True)
            parent, executable = process.strip().split(maxsplit=1)
            assert int(parent) == client.process.pid and Path(executable).name in ("git", "git-receive-pack"), process
            if pidfd is None:
                os.kill(pid, signal.SIGKILL)
            else:
                signal.pidfd_send_signal(pidfd, signal.SIGKILL)
        finally:
            if pidfd is not None:
                os.close(pidfd)
        release_commit.touch()
        assert running.result(timeout=20).returncode, "the killed receive-pack acknowledged the push"

        # The worker may have moved the intent to a ready record while the database was down.
        def recorded():
            for file in [*journal.glob("*.txn"), *journal.glob("*.json")]:
                try:
                    contents = file.read_bytes()
                except FileNotFoundError:
                    continue
                event = json.loads(contents)
                if event["RepoID"] == repo_id and any(
                    update["Name"] == ref and update["After"] == expected for update in event["Updates"]
                ):
                    return file, journal / (event["ID"] + ".json"), contents
            return None

        return until(recorded)

    return finish


def verify_push_replay(client, hook, captured_file, journal_file, record):
    deliveries = f"/api/repos/admin/switch/webhooks/{hook['id']}/deliveries"
    commit, = (update["After"] for update in json.loads(record)["Updates"]
               if update["Name"] == "refs/heads/during-switch")

    def gone():
        return not (captured_file.exists() or journal_file.exists())

    def check_effects():
        assert gone()
        runs = client.request("GET", "/api/repos/admin/switch/pipelines")
        push_runs = [run for run in runs if run["ref"] == "during-switch" and run["trigger"] == "push"]
        assert len(push_runs) == 1
        assert push_runs[0]["commit_sha"] == commit
        delivery, = client.request("GET", deliveries)
        assert (delivery["event"], delivery["status"], delivery["attempts"], delivery["last_status"]) == (
            "push", "success", 1, 204,
        )
        activity = client.request("GET", "/api/repos/admin/switch/activity")
        assert sum(item["kind"] == "push" and item["payload"]["ref"] == "refs/heads/during-switch" for item in activity) == 1
        return push_runs[0]["id"]

    def recovered():
        runs = client.request("GET", "/api/repos/admin/switch/pipelines")
        return (gone() and any(run["ref"] == "during-switch" for run in runs)
                and any(delivery["status"] == "success" for delivery in client.request("GET", deliveries)))

    until(recovered)
    original_run = check_effects()
    replay = journal_file.with_suffix(".replay")
    replay.write_bytes(record)
    replay.replace(journal_file)
    until(gone)
    assert check_effects() == original_run


def verify_atomic_push_and_packed_deletion(git_dir, client, checkout, basic):
    url = client.base + "/admin/switch.git"
    first, second = "refs/heads/atomic-one", "refs/heads/atomic-two"
    git(checkout, basic, "push", "--atomic", url, "HEAD:" + first, "HEAD:" + second)
    git(checkout, basic, "--git-dir", str(git_dir), "pack-refs", "--all", "--prune")
    assert not (git_dir / first).exists() and first in (git_dir / "packed-refs").read_text()
    git(checkout, basic, "push", "--atomic", url, ":" + first, ":" + second)
    assert not git(checkout, basic, "ls-remote", url, first, second).stdout

    def activity_recorded():
        activity = client.request("GET", "/api/repos/admin/switch/activity")
        changes = [item["payload"] for item in activity if item["kind"] == "push" and item["payload"]["ref"] in (first, second)]
        return changes if len(changes) >= 4 else None

    changes = until(activity_recorded)
    assert len(changes) == 4
    for ref in (first, second):
        assert sorted(bool(change.get("deleted")) for change in changes if change["ref"] == ref) == [False, True]


def verify_ssh_push_journal(root, data, client, checkout):
    key = root / "push-ssh-key"
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True, timeout=10)
    client.request("POST", "/api/user/keys", {
        "title": "push-journal-ssh-key", "public_key": key.with_suffix(".pub").read_text(),
    }, expected=201)
    host_key = subprocess.check_output(["ssh-keygen", "-y", "-f", data / "ssh_host_ed25519"], text=True, timeout=10).strip()
    host, ssh_port = client.ssh_addr.split(":")
    known_hosts = root / "push-known-hosts"
    known_hosts.write_text(f"[{host}]:{ssh_port} {host_key}\n")
    ssh = f"ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile={quote(str(known_hosts))} -i {quote(str(key))}"
    git(checkout, "", "-c", "core.sshCommand=" + ssh, "push", "-q", f"ssh://git@{client.ssh_addr}/admin/switch.git",
        "HEAD:refs/heads/ssh-journal-check")

    def queued():
        pipelines = client.request("GET", "/api/repos/admin/switch/pipelines")
        return any(run["ref"] == "ssh-journal-check" and run["trigger"] == "push" for run in pipelines)

    until(queued)


def verify_blocked_push(data, client, checkout, basic):
    journal = data / "repos" / ".forged-push-outbox"
    saved = journal.with_name("saved-push-outbox")
    journal.rename(saved)
    journal.write_text("File intentionally blocks the journal directory")
    url = client.base + "/admin/switch.git"
    ref = "refs/heads/no-outbox"
    try:
        ready = client.request("GET", "/readyz", expected=(200, 503))
        assert ready["status"] == "not ready" and ready["checks"]["git_push_journal"] != "ok"
        assert client.request("GET", "/healthz") == b"ok\n"
        rejected = git(checkout, basic, "push", url, "HEAD:" + ref, check=False)
        advertised = git(checkout, basic, "ls-remote", url, ref)
        assert rejected.returncode and not advertised.stdout, "push succeeded while the journal was unavailable"
    finally:
        journal.unlink()
        saved.replace(journal)


def verify_blocked_web_write(data, client, checkout, basic, expected_sha):
    journal = data / "repos" / ".forged-push-outbox"
    saved = journal.with_name("saved-push-outbox")
    journal.rename(saved)
    journal.write_text("File intentionally blocks the journal directory")
    try:
        client.request("PUT", "/api/repos/admin/switch/files", {
            "branch": "main", "path": "web.txt", "content": "browser update", "message": "web update",
        }, expected=503)
        head = git(checkout, basic, "ls-remote", client.base + "/admin/switch.git", "refs/heads/main")
        assert head.stdout.split()[0] == expected_sha, "browser edit changed the branch without a durable journal"
    finally:
        journal.unlink()
        saved.replace(journal)


def start_webhook_receiver(stack):
    class Receiver(BaseHTTPRequestHandler):
        def do_POST(self):
            self.rfile.read(int(self.headers["Content-Length"]))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *_):
            pass

    receiver = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Receiver))
    serving = Thread(target=receiver.serve_forever, daemon=True)
    serving.start()
    stack.callback(serving.join)
    stack.callback(receiver.shutdown)
    return f"http://127.0.0.1:{receiver.server_port}/events"


def verify_web_merge_recovery(stack, binary, root, data, env, client, password, checkout, basic, git_dir):
    base = "/api/repos/admin/switch"
    outbox = data / "repos" / ".forged-push-outbox"
    published = client.request("PUT", base + "/files", {
        "branch": "main", "path": "web.txt", "content": "browser edit", "message": "add a file from the browser",
    })["sha"]
    deleted = client.request("DELETE", base + "/files", {
        "branch": "main", "path": "web.txt", "message": "remove the browser file",
    })["sha"]
    assert published != deleted

    (checkout / "review.txt").write_text("feature from a separate branch")
    git(checkout, basic, "add", "review.txt")
    git(checkout, basic, "-c", "user.name=Forge test", "-c", "user.email=forge@example.test",
        "-c", "commit.gpgsign=false", "commit", "-qm", "review feature")
    git(checkout, basic, "push", "-q", client.base + "/admin/switch.git", "HEAD:refs/heads/review")
    pr = client.request("POST", base + "/prs", {
        "title": "Merge recovery", "source_branch": "review", "target_branch": "main",
    }, expected=201)
    pr_path = base + f"/prs/{pr['number']}"
    hook = client.request("POST", base + "/webhooks", {
        "url": start_webhook_receiver(stack), "events": ["pr.merged"],
    }, expected=201)

    wrappers = root / "web-git-bin"
    wrappers.mkdir()
    ref_committed, release = root / "merge-ref-committed", root / "release-git-wrapper"
    wrapper = wrappers / "git"
    git_bin = quote(which("git"))
    wrapper.write_text(f"""#!/bin/sh
case " $* " in
  *' update-ref --no-deref --stdin '*)
    {git_bin} "$@" || exit $?
    : > {quote(str(ref_committed))}
    while [ ! -f {quote(str(release))} ]; do sleep 0.1; done
    ;;
  *) exec {git_bin} "$@" ;;
esac
""")
    wrapper.chmod(0o700)
    gated_env = dict(env, PATH=str(wrappers) + os.pathsep + env["PATH"])
    peer = stack.enter_context(server(binary, data, gated_env))
    peer.request("POST", "/api/auth/login", {"username": "admin", "password": password})
    executor = stack.enter_context(ThreadPoolExecutor(max_workers=1))
    stack.callback(release.touch)
    merging = executor.submit(peer.request, "POST", pr_path + "/action", {"action": "merge", "style": "squash"})

    def merge_ref_committed():
        if ref_committed.is_file():
            return True
        if merging.done():
            merging.result()
            raise RuntimeError("merge completed without reaching the Git transaction gate")
        return False

    until(merge_ref_committed)

    assert client.request("GET", pr_path)["state"] == "open"
    advertised = git(checkout, basic, "ls-remote", client.base + "/admin/switch.git").stdout
    assert "refs/forged/outbox/" not in advertised
    merged_sha, = (line.split()[0] for line in advertised.splitlines() if line.endswith("\trefs/heads/main"))
    assert merged_sha not in (published, deleted)

    def durable_merge():
        records = []
        for candidate in outbox.iterdir():
            if candidate.suffix not in (".json", ".txn"):
                continue
            try:
                record = json.loads(candidate.read_bytes())
            except FileNotFoundError:
                continue
            if (record.get("Merge") or {}).get("PRID") == pr["id"] and any(
                update["Name"] == "refs/heads/main" and update["After"] == merged_sha
                for update in record["Updates"]
            ):
                records.append(candidate)
        live = [entry for entry in records if entry.exists()]
        assert len(live) <= 1, "a second journal record exists for the same merge"
        return live[0] if live else None

    merge_journal = until(durable_merge)
    assert client.request("GET", pr_path)["state"] == "open"
    peer.process.kill()
    assert peer.process.wait(timeout=10) == -signal.SIGKILL
    release.touch()
    try:
        merging.result(timeout=15)
    except OSError:
        pass
    else:
        raise AssertionError("the killed merge request returned success")

    def completed():
        status = client.request("GET", pr_path)
        deliveries = client.request("GET", base + f"/webhooks/{hook['id']}/deliveries")
        pipelines = client.request("GET", base + "/pipelines")
        revisions = [p["commit_sha"] for p in pipelines if p["trigger"] == "push"]
        if status["state"] != "merged" or status["merge_commit"] != merged_sha or not deliveries:
            return False
        if not all(revision in revisions for revision in (published, deleted, merged_sha)):
            return False
        assert len(deliveries) == 1
        assert all(revisions.count(revision) == 1 for revision in (published, deleted, merged_sha))
        delivery = deliveries[0]
        assert delivery["event"] == "pr.merged"
        return delivery["status"] == "success" and delivery["last_status"] == 204

    until(completed)

    def cleaned():
        return not any(item.suffix in (".ref", ".txn", ".json") for item in outbox.iterdir())

    until(cleaned)
    assert not merge_journal.exists()
    assert completed(), "the replayed merge did not stay complete after journal cleanup"
    assert not git(checkout, basic, "--git-dir", str(git_dir), "for-each-ref", "refs/forged/outbox/").stdout
    print("Web journal recovery verified: one merge, one delivered webhook and one pipeline per published revision.")


@contextmanager
def ci_drain(binary, data, env, expected):
    with subprocess.Popen([binary, "ci-drain", "--data-dir", str(data)], env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as guard:
        try:
            assert guard.stdout.readline().strip() == expected
            yield
        finally:
            guard.stdin.close()
            assert guard.wait(timeout=10) == 0


def verify_postgres_failover(crash_forge=False, web_journal=False):
    binary = SERVER_BINARY
    clean_env = {k: v for k, v in os.environ.items() if not k.startswith(("FORGED_", "PG"))}
    pg_bin, pg = postgres_commands(clean_env)
    clean_env["PATH"] = str(pg_bin) + os.pathsep + clean_env.get("PATH", os.defpath)
    primary_port, standby_port = port(), port()
    while standby_port == primary_port:
        standby_port = port()

    def sql(port_number, query, database="postgres"):
        return pg("psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1", "-p", port_number,
                  "-U", "postgres", "-d", database, "-c", query, capture=True)

    def stop(directory):
        if (directory / "postmaster.pid").exists():
            pg("pg_ctl", "-D", directory, "-w", "-t", 15, "-m", "immediate", "stop")

    with tempfile.TemporaryDirectory(prefix="forged-postgres-failover-") as scratch, ExitStack() as stack:
        root = Path(scratch)
        primary, standby, data = root / "primary", root / "standby", root / "node"

        def start(directory, port_number):
            stack.callback(stop, directory)
            pg("pg_ctl", "-D", directory, "-l", directory.parent / (directory.name + ".log"),
               "-o", f"-h 127.0.0.1 -p {port_number} -c unix_socket_directories=''", "-w", "-t", 20, "start")

        pg("initdb", "-D", primary, "--username=postgres", "--auth=trust", "--no-locale")
        start(primary, primary_port)
        sql(primary_port, "CREATE ROLE forged LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE")
        sql(primary_port, "CREATE DATABASE forged OWNER forged")
        pg("pg_basebackup", "-h", "127.0.0.1", "-p", primary_port, "-U", "postgres", "-D", standby,
           "-R", "-X", "stream", "--checkpoint=fast")
        start(standby, standby_port)
        assert sql(standby_port, "SELECT pg_is_in_recovery()") == "t"

        # Put the standby first so the driver must select by role from startup.
        dsn = f"postgres://forged@127.0.0.1:{standby_port},127.0.0.1:{primary_port}/forged"
        env = dict(clean_env, FORGED_DB_DRIVER="postgres",
                   FORGED_DATABASE_URL=dsn + "?sslmode=disable&connect_timeout=2",
                   FORGED_CI_REQUIRE_EXTERNAL_RUNNER="1", FORGED_BACKUP_SCHEDULE_HOURS="0")
        password = secrets.token_hex(16)
        initialize(binary, data, env, password)
        receive_gate = root / "receive-recovery-gate"
        server_env = env
        if crash_forge:
            server_env = configure_receive_recovery_gate(receive_gate, data / "repos", env)
        with server(binary, data, server_env) as client:
            original_pid = client.process.pid
            client.request("POST", "/api/auth/login", {"username": "admin", "password": password})
            repo = client.request("POST", "/api/repos", {"name": "switch", "is_private": True}, expected=201)
            git_dir = repository_git_dir(data, repo["id"])
            assert (git_dir / "HEAD").is_file(), git_dir
            token = client.request("POST", "/api/user/tokens", {"name": "pg-failover", "scopes": ["repo"]}, expected=201)["plain"]
            basic = "Basic " + base64.b64encode(f"admin:{token}".encode()).decode()
            runner = client.request("POST", "/api/runners", {
                "name": "pg-failover-runner", "scope": "repo", "repo_id": repo["id"], "labels": ["self-hosted"],
            }, expected=201)
            checkout = root / "checkout"
            seed_git_repo(checkout, client.base, basic, "switch")
            sha = git(checkout, basic, "rev-parse", "HEAD").stdout.strip()

            def pipeline_queued():
                return client.request("GET", "/api/repos/admin/switch/pipelines")

            until(pipeline_queued)
            if web_journal:
                verify_blocked_web_write(data, client, checkout, basic, sha)
            if crash_forge:
                journal = data / "repos" / ".forged-push-outbox"

                def journal_empty():
                    return not any(item.suffix in (".ref", ".txn", ".json") for item in journal.iterdir())

                until(journal_empty)
                verify_blocked_push(data, client, checkout, basic)

                hook = client.request("POST", "/api/repos/admin/switch/webhooks", {
                    "url": start_webhook_receiver(stack), "events": ["push"],
                }, expected=201)
                finish_push = stage_push_during_failure(
                    stack, receive_gate, git_dir, journal, repo["id"], client, checkout, basic,
                )
            lsn = sql(primary_port, "SELECT pg_current_wal_flush_lsn()")

            def replayed():
                return sql(standby_port, f"SELECT pg_last_wal_replay_lsn() >= '{lsn}'::pg_lsn") == "t"

            until(replayed)

            sql(primary_port, "ALTER SYSTEM SET default_transaction_read_only = 'on'")
            sql(primary_port, "SELECT pg_reload_conf()")

            def read_only():
                return sql(primary_port, "SHOW transaction_read_only") == "on"

            until(read_only)

            def forge_not_ready():
                readiness = client.request("GET", "/readyz", expected=(200, 503))
                return readiness["status"] == "not ready"

            until(forge_not_ready)
            assert client.request("GET", "/healthz") == b"ok\n"

            unavailable_since = time.monotonic()
            stop(primary)
            unpromoted = client.request("GET", "/readyz", expected=503)
            assert unpromoted["status"] == "not ready"
            assert client.request("GET", "/healthz") == b"ok\n"
            if crash_forge:
                captured_file, journal_file, record = finish_push()
                client.process.kill()
                assert client.process.wait(timeout=10) == -signal.SIGKILL
            began = time.monotonic()
            pg("pg_ctl", "-D", standby, "-w", "-t", 20, "promote")
            if crash_forge:
                client = stack.enter_context(server(binary, data, env))
                client.request("POST", "/api/auth/login", {"username": "admin", "password": password})
                verify_push_replay(client, hook, captured_file, journal_file, record)
                verify_ssh_push_journal(root, data, client, checkout)
                verify_atomic_push_and_packed_deletion(git_dir, client, checkout, basic)
            until(client.ready)
            elapsed = time.monotonic() - began
            assert client.process.poll() is None
            if not crash_forge:
                assert client.process.pid == original_pid
            assert sql(standby_port, "SELECT pg_is_in_recovery()") == "f"
            assert client.request("GET", "/api/repos/admin/switch")["id"] == repo["id"]
            new_repo = client.request("POST", "/api/repos", {"name": "after-promotion", "is_private": True}, expected=201)
            assert new_repo["id"] > repo["id"]
            assert sql(standby_port, "SELECT id FROM repos WHERE name = 'after-promotion'", "forged") == str(new_repo["id"])
            remote = git(checkout, basic, "ls-remote", client.base + "/admin/switch.git", "refs/heads/main")
            assert remote.stdout.split() == [sha, "refs/heads/main"]

            def claim():
                return client.request("POST", "/api/runners/claim", auth="Bearer " + runner["token"], expected=(200, 204))

            with ci_drain(binary, data, env, "idle"):
                with ci_drain(binary, data, env, "busy"):
                    assert claim() is None
            job = until(claim)["job"]
            with ci_drain(binary, data, env, "busy"):
                assert b"forged_ci_active_jobs 1" in client.request("GET", "/metrics")
            assert job["repo_id"] == repo["id"] and job["commit_sha"] == sha
            operations_elapsed = time.monotonic() - unavailable_since
            archive = client.request("POST", "/api/admin/system/backups", expected=201)
            verified, = client.request("GET", "/api/admin/system/backups?verify=1")
            assert verified["name"] == archive["name"] and verified["healthy"]
            sql(standby_port, "CREATE DATABASE failover_backup OWNER forged")
            restore_env = dict(
                env,
                FORGED_DATABASE_URL=f"postgres://forged@127.0.0.1:{standby_port}/failover_backup?sslmode=disable",
            )
            subprocess.run(
                [binary, "restore", "--pg-dump", "--data-dir", str(root / "restored"),
                 str(data / "backups" / archive["name"])],
                env=restore_env, check=True, timeout=90,
            )
            assert sql(standby_port, "SELECT id FROM repos WHERE name = 'after-promotion'",
                       "failover_backup") == str(new_repo["id"])
            if web_journal:
                verify_web_merge_recovery(stack, binary, root, data, env, client, password, checkout, basic, git_dir)
            print(f"PostgreSQL promotion and Forge readiness recovered in {elapsed:.1f}s in the recovery drill.")
            if not crash_forge and not web_journal:
                print(f"Private Git, new writes, and Runner claim verified {operations_elapsed:.2f}s after primary stop began.")
    if crash_forge:
        print("Push recovery verified: an unavailable journal rejected a push; killing receive-pack and Forge after the Git commit left exactly one pipeline, webhook delivery and activity on replay. SSH, atomic pushes and packed-ref deletion also passed.")
    else:
        print("PostgreSQL failover verified: same Forge process, replicated metadata, private Git, Runner claim, new writes and backup.")


if __name__ == "__main__":
    if sys.argv[1:2] in (["--lfs-concurrency"], ["--lfs-batch"], ["--push-protection"]):
        if len(sys.argv) != 3 or sys.argv[2] not in ("sqlite", "postgres"):
            sys.exit("usage: test-shared-storage.py {--lfs-concurrency|--lfs-batch|--push-protection} {sqlite|postgres}")
        with tempfile.TemporaryDirectory(prefix="forged-repository-") as scratch:
            root = Path(scratch)
            password = secrets.token_hex(16)
            with restore_environments(root, sys.argv[2]) as (env, _):
                initialize(SERVER_BINARY, root / "node", env, password)
                with ExitStack() as servers:
                    admin = servers.enter_context(server(SERVER_BINARY, root / "node", env))
                    peer = servers.enter_context(server(SERVER_BINARY, root / "node", env)) if sys.argv[2] == "postgres" else admin
                    admin.request("POST", "/api/auth/login", {"username": "admin", "password": password})
                    if sys.argv[1] == "--push-protection":
                        token = admin.request("POST", "/api/user/tokens", {"name": "push-protection"}, expected=201)["plain"]
                        auth = "Basic " + base64.b64encode(f"admin:{token}".encode()).decode()
                        verify_protected_tags(root, root / "node", admin, peer, auth)
                    elif sys.argv[1] == "--lfs-batch":
                        records = verify_lfs_batch(admin, peer, root)
                    else:
                        verify_lfs_concurrency(admin, peer, root)
                if sys.argv[1] == "--lfs-batch":
                    verify_download_records(root, env, *records)
    elif sys.argv[1:2] == ["--restore-drill"]:
        if len(sys.argv) != 3 or sys.argv[2] not in ("sqlite", "postgres"):
            sys.exit("usage: test-shared-storage.py --restore-drill {sqlite|postgres}")
        verify_restore_drill(sys.argv[2])
    elif sys.argv[1:] == ["--agent"]:
        verify_agent(os.environ["FORGED_TEST_CONTAINER_IMAGE"], os.environ["FORGED_AGENT_TEST_BIN"],
                     os.environ["FORGED_TEST_HOMEPAGE"])
    elif image := os.environ.get("FORGED_TEST_CONTAINER_IMAGE"):
        for driver in ("sqlite", "postgres"):
            verify_compose(image, driver)
    elif sys.argv[1:] == ["--process-failover"]:
        verify_postgres_replicas()
    elif sys.argv[1:] == ["--postgres-failover"]:
        verify_postgres_failover()
    elif sys.argv[1:] == ["--push-recovery"]:
        verify_postgres_failover(crash_forge=True)
    elif sys.argv[1:] == ["--web-journal"]:
        verify_postgres_failover(web_journal=True)
    elif sys.argv[1:] == ["--organization-storage"]:
        verify_organization_git_quota()
    else:
        main()
