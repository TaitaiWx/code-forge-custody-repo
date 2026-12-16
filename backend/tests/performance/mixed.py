#!/usr/bin/env python3
"""Run concurrent Git, PR, and CI work on an authorized Forge test instance."""

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor, wait
from contextlib import ExitStack
from dataclasses import dataclass
from datetime import datetime
import hashlib
import http.cookiejar
import json
import math
import os
from pathlib import Path
import random
import secrets
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPCookieProcessor, Request, build_opener, urlopen


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = """name: Mixed workload
on:
  push:
    branches: ['change-*']
jobs:
  build:
    runs-on: [self-hosted, __LABEL__]
    image: python:3.13-alpine
    steps:
      - run: |
          python - <<'PY'
          import os
          from pathlib import Path
          from urllib.request import Request, urlopen

          request = Request(
              os.environ['FORGED_API_URL'] + '/api/ci/artifacts/sample.bin',
              method='PUT', data=Path('sample.bin').read_bytes(),
              headers={'Authorization': 'Bearer ' + os.environ['FORGED_JOB_TOKEN']},
          )
          with urlopen(request, timeout=45) as response:
              if response.status != 201:
                  raise RuntimeError('artifact upload did not return 201')
          PY
"""
TERMINAL = {"success", "failure", "canceled", "skipped"}


@dataclass(frozen=True)
class Repository:
    id: int
    api_path: str
    remote: str


def positive_int(value):
    if (number := int(value)) <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return number


def server_url(value):
    url = urlsplit(value)
    if (url.scheme not in ("http", "https") or not url.hostname or url.username is not None
            or url.path not in ("", "/") or url.query or url.fragment):
        raise argparse.ArgumentTypeError("expected a Forge HTTP(S) origin")
    return value.rstrip("/")


class Forge:
    def __init__(self, base, username, token):
        self.base = base
        self.token = token
        self.namespace = quote(username, safe="")
        basic = base64.b64encode(f"{username}:{token}".encode()).decode()
        # Send Git credentials only to this origin and keep them out of args and URLs.
        child_env = {key: value for key, value in os.environ.items() if key != "FORGED_PERF_PAT"}
        self.git_env = dict(child_env, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                            GIT_TERMINAL_PROMPT="0", GIT_CONFIG_COUNT="1",
                            GIT_CONFIG_KEY_0=f"http.{base}/.extraHeader",
                            GIT_CONFIG_VALUE_0=f"Authorization: Basic {basic}")

    def api(self, method, path, body=None, expected=200, digest=False):
        payload = None if body is None else json.dumps(body).encode()
        request = Request(self.base + path, data=payload, method=method)
        request.add_unredirected_header("Authorization", "Bearer " + self.token)
        if payload is not None:
            request.add_header("Content-Type", "application/json")
        try:
            with urlopen(request, timeout=45) as response:
                if response.status != expected:
                    raise RuntimeError(f"{method} {path}: HTTP {response.status}, expected {expected}")
                if digest:
                    checksum = hashlib.sha256()
                    while chunk := response.read(128 * 1024):
                        checksum.update(chunk)
                    return checksum.digest()
                return None if expected == 204 else json.load(response)
        except HTTPError as err:
            detail = ""
            with err:
                if err.headers.get_content_type() == "application/json":
                    try:
                        message = json.loads(err.read(2048)).get("error")
                        if isinstance(message, str):
                            detail = " ".join(message.replace(self.token, "[redacted]").split())[:200]
                    except (ValueError, AttributeError, OSError):
                        pass
            suffix = f" ({detail})" if detail else ""
            raise RuntimeError(f"{method} {path}: HTTP {err.code}, expected {expected}{suffix}") from None

    def git(self, directory, *args):
        result = subprocess.run(["git", *args], cwd=directory, env=self.git_env, capture_output=True,
                                text=True, timeout=180)
        if result.returncode != 0:
            raise RuntimeError(f"git {args[0]}: {result.stderr.strip()}")
        return result.stdout.strip()

    def repository(self, name):
        return f"/api/repos/{self.namespace}/{name}", f"{self.base}/{self.namespace}/{name}.git"


def stop_runner(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def register_runners(stack, forge, root, label, repos, args):
    processes = []
    registered_ids = set()
    worker_env = {key: value for key, value in os.environ.items() if key != "FORGED_PERF_PAT"}
    for index in range(args.runners):
        repo = repos[index % len(repos)]
        registration = forge.api("POST", "/api/runners", {
            "name": f"{label}-{index + 1}", "scope": "repo", "repo_id": repo.id,
            "labels": ["self-hosted", label],
        }, expected=201)
        runner_id = registration["runner"]["id"]
        registered_ids.add(runner_id)
        stack.callback(forge.api, "DELETE", f"/api/runners/{runner_id}", expected=204)
        token_path = root / f"runner-{index + 1}.token"
        descriptor = os.open(token_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "w") as token:
            token.write(registration["token"])
        log = stack.enter_context((root / f"runner-{index + 1}.log").open("w"))
        command = [args.runner_binary, "--server", forge.base, "--token-file", str(token_path),
                   "--work-dir", str(root / f"runner-{index + 1}")]
        if args.runner_concurrency > 1:
            command.extend(["--concurrency", str(args.runner_concurrency)])
        if args.job_api_url:
            command.extend(["--job-api-url", args.job_api_url])
        process = subprocess.Popen(command, env=worker_env, stdout=log, stderr=subprocess.STDOUT)
        stack.callback(stop_runner, process)
        processes.append(process)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if any(worker.poll() is not None for worker in processes):
            raise RuntimeError("a Runner exited before polling Forge")
        online = {runner["id"] for runner in forge.api("GET", "/api/runners") if runner["online"]}
        if registered_ids <= online:
            return processes
        time.sleep(0.5)
    raise RuntimeError("timed out waiting for all Runners to poll Forge")


def commit(forge, directory, message):
    forge.git(directory, "add", ".")
    forge.git(directory, "-c", "user.name=Forge benchmark", "-c", "user.email=forge-benchmark@example.test",
              "-c", "commit.gpgSign=false", "commit", "-qm", message)


def seed_repositories(stack, forge, root, label, args):
    seed = root / "seed"
    seed.mkdir()
    if args.source:
        forge.git(root, "clone", "--quiet", "--no-local", "--single-branch", "--no-tags", "--", str(args.source.resolve(strict=True)), str(seed))
        forge.git(seed, "switch", "-qC", "main")
        forge.git(seed, "remote", "remove", "origin")
        if (seed / ".forge").exists() or (seed / ".forge").is_symlink():
            raise RuntimeError("use a source without existing Forge workflows")
    else:
        forge.git(seed, "init", "-qb", "main")
    workflow = seed / ".forge" / "workflow.yaml"
    workflow.parent.mkdir()
    workflow.write_text(WORKFLOW.replace("__LABEL__", label))
    if not args.source:
        (seed / "README.md").write_text("Forge mixed workload source data\n")
    payload_source = random.Random(743882)
    for index in range(args.repo_mib):
        with (seed / f"workload-{index:03}.bin").open("xb") as out:
            out.write(payload_source.randbytes(1024 * 1024))
    artifact = payload_source.randbytes(args.artifact_kib * 1024)
    with (seed / "sample.bin").open("xb") as out:
        out.write(artifact)
    forge.git(seed, "add", "-f", ".forge/workflow.yaml", "sample.bin")
    commit(forge, seed, "Seed benchmark repository")

    targets = []
    for index in range(args.repositories):
        name = f"{label}-{index + 1}"
        path, remote = forge.repository(name)
        repo = forge.api("POST", "/api/repos", {"name": name, "is_private": True}, expected=201)
        stack.callback(forge.api, "DELETE", path, expected=204)
        if args.secret_protection:
            forge.api("PUT", path + "/secret-protection", {"mode": "block"})
        forge.git(seed, "push", "-q", remote, "main")
        targets.append(Repository(repo["id"], path, remote))
    return targets, hashlib.sha256(artifact).digest()


def developer_token(base, username, password, *, scopes=("repo",)):
    cookies = http.cookiejar.CookieJar()
    client = build_opener(HTTPCookieProcessor(cookies))
    login = Request(base + "/api/auth/login", data=json.dumps({"username": username, "password": password}).encode(),
                    headers={"Content-Type": "application/json"})
    with client.open(login, timeout=15):
        csrf = next(cookie.value for cookie in cookies if cookie.name == "forged_csrf")
    request = Request(base + "/api/user/tokens", data=json.dumps({"name": "Mixed workload", "scopes": scopes}).encode(),
                      headers={"Content-Type": "application/json", "X-CSRF-Token": csrf})
    with client.open(request, timeout=15) as response:
        return json.load(response)["plain"]


def create_developers(stack, forge, label, repos, count):
    developers = []
    for index in range(count):
        username, password = f"{label}-dev-{index + 1}", secrets.token_hex(16)
        forge.api("POST", "/api/admin/users", {
            "username": username, "email": f"{username}@example.test", "password": password,
        }, expected=201)
        stack.callback(forge.api, "DELETE", f"/api/admin/users/{username}", expected=204)
        for repo in repos:
            forge.api("POST", repo.api_path + "/collaborators", {"username": username, "perm": "write"}, expected=201)
        developers.append(Forge(forge.base, username, developer_token(forge.base, username, password)))
    return developers


def wait_for_pipeline(forge, repo, commit_sha, runners, timeout):
    deadline = time.monotonic() + timeout
    pipeline_id = None
    while time.monotonic() < deadline:
        if all(runner.poll() is not None for runner in runners):
            raise RuntimeError("all Runner processes exited")
        if pipeline_id is None:
            pipelines = forge.api("GET", f"{repo}/pipelines?limit=200")
            pipeline_id = next((item["id"] for item in pipelines if item["commit_sha"] == commit_sha), None)
        if pipeline_id is not None:
            detail = forge.api("GET", f"{repo}/pipelines/{pipeline_id}")
            status = detail["pipeline"]["status"]
            if status == "success":
                return detail
            if status in TERMINAL:
                raise RuntimeError(f"CI pipeline {pipeline_id} ended with {status}")
        time.sleep(1)
    raise RuntimeError(f"timed out waiting for commit {commit_sha[:12]} and pipeline {pipeline_id}")


def measure_journey(forge, root, target, trial, expected_digest, runners, timeout):
    repo, remote = target.api_path, target.remote
    branch = f"change-{trial}"
    target_ref = f"target-{trial}"
    with tempfile.TemporaryDirectory(dir=root, prefix=f"session-{trial}-") as temp:
        directory = Path(temp)
        metrics = {}

        def timed(name, action, *args, **kwargs):
            start = time.monotonic()
            result = action(*args, **kwargs)
            metrics[name] = time.monotonic() - start
            return result

        timed("repo_read", forge.api, "GET", repo)
        timed("git_clone", forge.git, directory, "clone", "--quiet", "--branch", "main", remote, ".")
        forge.git(directory, "switch", "-qc", branch)
        with (directory / f"change-{trial}.txt").open("x") as out:
            out.write(f"Independent change {trial}\n")
        commit(forge, directory, f"Benchmark change {trial}")
        commit_sha = forge.git(directory, "rev-parse", "HEAD")
        pushed_at = time.monotonic()
        timed("git_push", forge.git, directory, "push", "--quiet", "--atomic", "origin",
              f"HEAD:refs/heads/{branch}", f"main:refs/heads/{target_ref}")
        pr = timed("pr_open", forge.api, "POST", f"{repo}/prs", {
            "title": f"Change {trial}", "source_branch": branch, "target_branch": target_ref,
        }, expected=201)
        detail = wait_for_pipeline(forge, repo, commit_sha, runners, timeout)
        metrics["push_to_ci_success"] = time.monotonic() - pushed_at
        pipeline = detail["pipeline"]["id"]
        job, = detail["jobs"]
        created, claimed, finished = (datetime.fromisoformat(value.replace("Z", "+00:00")) for value in
                                      (detail["pipeline"]["created_at"], job["claimed_at"], job["finished_at"]))
        metrics["created_to_claim"] = (claimed - created).total_seconds()
        metrics["claim_to_finish"] = (finished - claimed).total_seconds()
        artifacts = forge.api("GET", f"{repo}/pipelines/{pipeline}/artifacts")
        artifact = next((item for item in artifacts if item["name"] == "sample.bin"), None)
        if artifact is None:
            raise RuntimeError(f"pipeline {pipeline} is missing its artifact")
        digest = timed("artifact_download", forge.api, "GET", f"/api/ci/artifacts/download/{artifact['id']}", digest=True)
        if digest != expected_digest:
            raise RuntimeError(f"pipeline {pipeline} returned incorrect artifact bytes")
        timed("pr_merge", forge.api, "POST", f"{repo}/prs/{pr['number']}/action", {"action": "merge"})
        result = forge.api("GET", f"{repo}/prs/{pr['number']}")
        if result["state"] != "merged" or result["merge_commit"] != commit_sha:
            raise RuntimeError(f"pull request {pr['number']} did not merge the built commit")
        return metrics


def measure_developer(forge, root, targets, trials, digest, runners, timeout):
    complete, errors = [], []
    for trial in trials:
        try:
            complete.append(measure_journey(forge, root, targets[(trial - 1) % len(targets)],
                                            trial, digest, runners, timeout))
        except (RuntimeError, OSError, subprocess.SubprocessError) as err:
            errors.append(f"Trial {trial}: {err}")
    return complete, errors


def monitor_memory(cgroup, futures):
    def anonymous_bytes():
        with (cgroup / "memory.stat").open() as stats:
            for row in stats:
                if row.startswith("anon "):
                    return int(row.split()[1])
        raise RuntimeError("expected a cgroup v2 memory.stat with anon bytes")

    start = peak = anonymous_bytes()
    pending = futures
    while pending:
        _, pending = wait(pending, timeout=0.2)
        end = anonymous_bytes()
        peak = max(peak, end)
    print(f"Server cgroup anon bytes (200 ms samples): start={start} peak={peak} end={end}")


def report_profile(args, total_time, runs, errors):
    complete = len(runs)
    print(f"{complete}/{args.trials} complete in {total_time:.2f}s, {len(errors)} failed")
    print("Metric                   Samples       P50 ms       P95 ms")
    if runs:
        for metric in runs[0]:
            values = sorted(run[metric] * 1000 for run in runs)
            p50 = values[math.ceil(0.50 * complete) - 1]
            p95 = values[math.ceil(0.95 * complete) - 1]
            print(f"{metric:24} {complete:7} {p50:12.1f} {p95:12.1f}")
    for error in errors:
        print(error)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True, type=server_url)
    parser.add_argument("--job-api-url", type=server_url, help="Forge origin reachable from job containers")
    parser.add_argument("--user", default="admin", help="Forge admin account owning the benchmark repositories")
    parser.add_argument("--runner-binary", default=str(ROOT / "forged-runner"))
    parser.add_argument("--server-cgroup", type=Path, help="local Linux cgroup v2 directory of the Forge server")
    parser.add_argument("--users", type=positive_int, default=8, help="concurrent developer sessions")
    parser.add_argument("--trials", type=positive_int, default=32, help="total number of complete developer sessions")
    parser.add_argument("--runners", type=positive_int, default=4)
    parser.add_argument("--runner-concurrency", type=positive_int, default=1)
    parser.add_argument("--repositories", type=positive_int, default=4)
    parser.add_argument("--source", type=Path, help="trusted local Git repository to clone into isolated private benchmark repositories")
    parser.add_argument("--repo-mib", type=positive_int, default=8, help="incompressible data per repository")
    parser.add_argument("--artifact-kib", type=positive_int, default=512)
    parser.add_argument("--timeout", type=positive_int, default=180, help="seconds to wait for CI after opening a PR")
    parser.add_argument("--secret-protection", action="store_true", help="enable secret push protection for the benchmark repositories")
    args = parser.parse_args()
    if args.users > args.trials or math.ceil(args.users / args.repositories) > 200:
        parser.error("users must be within trials and at most 200 concurrent sessions per repository")
    if args.runner_concurrency > 64:
        parser.error("runner concurrency cannot exceed 64")
    if args.runners < args.repositories:
        parser.error("each benchmark repository requires at least one Runner")
    token = os.environ.get("FORGED_PERF_PAT")
    if not token:
        parser.error("set FORGED_PERF_PAT to a repo,admin PAT for the benchmark administrator")

    label = f"mixed-{secrets.token_hex(5)}"
    print(f"Benchmark {label} · {args.users} concurrent users · {args.runners} Docker Runners × {args.runner_concurrency} slots · "
          f"{args.repositories} repos × {args.repo_mib} MiB · {args.artifact_kib} KiB artifact", flush=True)
    forge = Forge(args.base_url, args.user, token)
    try:
        with tempfile.TemporaryDirectory(prefix="forged-mixed-load-") as temp, ExitStack() as cleanup:
            root = Path(temp)
            targets, expected_digest = seed_repositories(cleanup, forge, root, label, args)
            developers = create_developers(cleanup, forge, label, targets, args.users)
            workers = register_runners(cleanup, forge, root, label, targets, args)
            start = time.monotonic()
            with ThreadPoolExecutor(max_workers=args.users) as pool:
                futures = [pool.submit(measure_developer, developer, root, targets,
                                       range(index + 1, args.trials + 1, args.users),
                                       expected_digest, workers, args.timeout)
                           for index, developer in enumerate(developers)]
                if args.server_cgroup:
                    monitor_memory(args.server_cgroup, futures)
                complete, errors = [], []
                for future in futures:
                    completed_runs, failed_runs = future.result()
                    complete.extend(completed_runs)
                    errors.extend(failed_runs)
            report_profile(args, time.monotonic() - start, complete, errors)
            return int(bool(errors))
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Benchmark {label}: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
