#!/usr/bin/env python3
"""Run concurrent Git, PR, and CI work on an authorized Forge test instance."""

import argparse
import asyncio
import base64
from bisect import bisect_left
from collections import Counter, deque
from concurrent.futures import Future, ProcessPoolExecutor
from contextlib import AsyncExitStack, ExitStack
from dataclasses import dataclass
from datetime import datetime
import hashlib
import json
import math
import multiprocessing
import os
from pathlib import Path
import random
import secrets
import subprocess
import tempfile
from threading import Thread
import time
from urllib.parse import quote, urlsplit

import aiohttp


ROOT = Path(__file__).resolve().parents[3]
PR_PHASES = {"access", "access_pool", "access_query", "body", "open_repo", "tips", "workflow", "auth", "admission", "plan", "writer", "verify_start", "db_commit", "refs", "db_begin", "db_write", "db",
             "counter_queue", "verify_queue", "db_allocate", "prepare", "db_hold",
             "merge_policy", "merge_plan", "merge_load", "merge_review", "merge_candidate", "merge_checks", "merge_scan",
             "merge_storage", "merge_prepare", "merge_writer", "merge_reserve", "merge_publish", "merge_finish"}
WORKFLOW = """name: Mixed workload
on:
  push:
    branches: ['change-*']
jobs:
  build:
    runs-on: [self-hosted, __LABEL__]
    image: __IMAGE__
    steps:
      - run: |
__ARCHIVE__          python - <<'PY'
          import time
          def run_delay():
              try:
                  with open("/proc/thread-self/schedstat", "rb") as f:
                      return int(f.read().split()[1])
              except (OSError, IndexError, ValueError):
                  return None

          delay = run_delay()
          cpu = time.thread_time_ns()
          began = time.monotonic_ns()
          import os
          from pathlib import Path
          from urllib.request import Request, urlopen

          artifact = Path("sample.bin")
          request = Request(
              os.environ['FORGED_API_URL'] + '/api/ci/artifacts/sample.bin',
              method='PUT', data=artifact.open("rb"),
              headers={'Authorization': 'Bearer ' + os.environ['FORGED_JOB_TOKEN'], 'Content-Length': str(artifact.stat().st_size)},
          )
          cpu = time.thread_time_ns() - cpu
          after = run_delay()
          waited = after - delay if after is not None and delay is not None else -1
          sending = time.monotonic_ns()
          with request.data, urlopen(request, timeout=45) as response:
              if response.status != 201:
                  raise RuntimeError('artifact upload did not return 201')
          print("job-clock", began, sending, time.monotonic_ns(), cpu, waited)
          PY
"""
ARCHIVE = """          sha256sum workload-*.bin sample.bin > /tmp/source.sha
          tar -czf /tmp/source.tar.gz workload-*.bin sample.bin
          mkdir /tmp/verify
          tar -xzf /tmp/source.tar.gz -C /tmp/verify
          (cd /tmp/verify && sha256sum -c /tmp/source.sha)
"""
TERMINAL = {"success", "failure", "canceled", "skipped"}
REQUESTS = ("repo_read", "pr_open", "pr_merge")
QUEUE_PHASES = ("all_busy", "repo_busy", "repo_has_free_slot")
PUSH_EVENTS = ("push_discovery", "push_advertised", "push_request", "push_authorized",
               "push_admitted", "push_prepared", "push_response")
PUSH_PHASES = ("push_startup", "push_advertisement", "push_negotiation", "push_auth",
               "push_admission", "push_policy", "push_receive", "push_finish")
PROGRAM_PHASES = ("claim_to_program", "program_setup", "program_upload", "program_to_finish")
PROGRAM_METRICS = PROGRAM_PHASES + ("program_setup_cpu", "program_setup_run_delay")
CLONE_EVENTS = ("clone_discovery", "clone_advertised", "clone_request", "clone_authorized", "clone_response")
CLONE_PHASES = ("clone_startup", "clone_advertisement", "clone_negotiation", "clone_auth",
                "clone_prepare", "clone_stream_wait", "clone_transfer_to_exit")
CLONE_COMMANDS = {"remote-curl": "clone_http", "fetch-pack": "clone_fetch_pack",
                  "index-pack": "clone_ingest", "unpack-objects": "clone_ingest"}


@dataclass(frozen=True)
class Repository:
    id: int
    api_path: str
    remote: str
    history: str


def positive_int(value):
    if (number := int(value)) <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return number


def cpu_list(value):
    try:
        return sorted(set(map(int, value.split(","))))
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected comma-separated CPU IDs") from error


def server_url(value):
    url = urlsplit(value)
    if (url.scheme not in ("http", "https") or not url.hostname or url.username is not None
            or url.path not in ("", "/") or url.query or url.fragment):
        raise argparse.ArgumentTypeError("expected a Forge HTTP(S) origin")
    return value.rstrip("/")


def clone_timings(trace):
    commands = {}
    durations = {}
    for line in trace.splitlines():
        if not line.startswith('{"event"'):
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        sid = record.get("sid")
        event = record.get("event")
        if event == "cmd_name":
            commands[sid] = record.get("name")
        elif event == "exit" and commands.get(sid) in CLONE_COMMANDS:
            durations[CLONE_COMMANDS[commands[sid]]] = record["t_abs"]
        elif event == "region_leave" and commands.get(sid) == "clone" and record.get("label") == "unpack_trees":
            durations["clone_checkout"] = record["t_rel"]
    return durations


class Forge:
    def __init__(self, base, username, token, actor_id=None):
        self.base = base
        self.actor_id = actor_id
        self.token = token
        self.namespace = quote(username, safe="")
        self.git_loop = None
        self.git_command = ["git"]
        basic = base64.b64encode(f"{username}:{token}".encode()).decode()
        child_env = {key: value for key, value in os.environ.items() if key != "FORGED_PERF_PAT"}
        self.git_env = dict(child_env, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                            GIT_TERMINAL_PROMPT="0", GIT_CONFIG_COUNT="1",
                            GIT_CONFIG_KEY_0=f"http.{base}/.extraHeader",
                            GIT_CONFIG_VALUE_0=f"Authorization: Basic {basic}")

    def client(self):
        trace = aiohttp.TraceConfig()

        async def connected(session, context, params):
            if context.trace_request_ctx is not None:
                context.trace_request_ctx["connected_at"] = time.monotonic()

        async def sent(session, context, params):
            if context.trace_request_ctx is not None:
                context.trace_request_ctx["sent_at"] = time.monotonic()

        trace.on_connection_create_end.append(connected)
        trace.on_request_headers_sent.append(sent)
        trace.on_request_chunk_sent.append(sent)
        self.session = aiohttp.ClientSession(
            self.base, headers={"Authorization": "Bearer " + self.token},
            timeout=aiohttp.ClientTimeout(total=45), cookie_jar=aiohttp.DummyCookieJar(),
            trace_configs=[trace],
        )
        return self.session

    async def api(self, method, path, body=None, expected=200, digest=False, timings=None):
        if timings is not None:
            timings["connecting_at"] = timings["connected_at"] = time.monotonic()
        async with self.session.request(method, path, json=body, allow_redirects=False,
                                        trace_request_ctx=timings) as response:
            if timings is not None:
                timings["headers_at"] = time.monotonic()
            if response.status != expected:
                detail = ""
                if response.content_type == "application/json":
                    try:
                        message = json.loads(await response.content.read(2048)).get("error")
                        if isinstance(message, str):
                            detail = " ".join(message.replace(self.token, "[redacted]").split())[:200]
                    except (ValueError, AttributeError):
                        pass
                suffix = f" ({detail})" if detail else ""
                raise RuntimeError(f"{method} {path}: HTTP {response.status}, expected {expected}{suffix}")
            if timings is not None:
                for line in response.headers.getall("Server-Timing", []):
                    for phase in line.split(","):
                        key, _, value = phase.strip().partition(";dur=")
                        if key == "application":
                            timings["application"] = float(value) / 1000
                        elif key in PR_PHASES:
                            timings["pr_" + key] = float(value) / 1000
            if digest:
                checksum = hashlib.sha256()
                async for chunk in response.content.iter_chunked(128 * 1024):
                    checksum.update(chunk)
                return checksum.digest()
            return None if expected == 204 else await response.json()

    async def git(self, directory, *args, timings=None):
        if self.git_loop is None:
            return await self.run_git(directory, args, timings)
        command = asyncio.run_coroutine_threadsafe(self.run_git(directory, args, timings), self.git_loop)
        return await asyncio.wrap_future(command)

    async def run_git(self, directory, args, timings):
        env = self.git_env
        if timings is not None:
            timings["clone_launch_at"] = time.monotonic()
            env = dict(env, GIT_TRACE2_EVENT="2", GIT_TRACE2_EVENT_NESTING="2")
        process = await asyncio.create_subprocess_exec(
            *self.git_command, *args, cwd=directory, env=env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        if timings is not None:
            timings["clone_spawned_at"] = time.monotonic()
        try:
            async with asyncio.timeout(180):
                output, errors = await process.communicate()
        finally:
            if process.returncode is None:
                process.kill()
                await process.wait()
        if process.returncode:
            raise RuntimeError(f"git {args[0]}: exit {process.returncode}")
        if timings is not None:
            timings.update(clone_timings(errors.decode(errors="replace")))
        return output.decode(errors="replace").strip()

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


def isolated_command(command, cpu_percent):
    return ["systemd-run", "--user", "--scope", "--quiet", "-p", f"CPUQuota={cpu_percent}%",
            "-p", "MemoryMax=1G", "-p", "TasksMax=256", *command]


async def register_runners(stack, forge, root, label, repos, args):
    processes = []
    registered_ids = set()
    worker_env = {key: value for key, value in os.environ.items() if key != "FORGED_PERF_PAT"}
    worker_env["FORGED_CI_TRACE_TIMINGS"] = "1"
    for index in range(args.runners):
        scope = {"scope": "instance"} if args.shared_runners else {"scope": "repo", "repo_id": repos[index % len(repos)].id}
        registration = await forge.api("POST", "/api/runners", {
            "name": f"{label}-{index + 1}", **scope,
            "labels": ["self-hosted", label],
        }, expected=201)
        runner_id = registration["runner"]["id"]
        registered_ids.add(runner_id)
        stack.push_async_callback(forge.api, "DELETE", f"/api/runners/{runner_id}", expected=204)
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
        if args.runner_cpu_percent:
            command = isolated_command(command, args.runner_cpu_percent)
        process = subprocess.Popen(command, env=worker_env, stdout=log, stderr=subprocess.STDOUT)
        stack.callback(stop_runner, process)
        processes.append(process)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if any(worker.poll() is not None for worker in processes):
            raise RuntimeError("a Runner exited before polling Forge")
        online = {runner["id"] for runner in await forge.api("GET", "/api/runners") if runner["online"]}
        if registered_ids <= online:
            return processes
        await asyncio.sleep(0.5)
    raise RuntimeError("timed out waiting for all Runners to poll Forge")


async def commit(forge, directory, message):
    await forge.git(directory, "add", ".")
    await forge.git(directory, "-c", "user.name=Forge benchmark", "-c", "user.email=forge-benchmark@example.test",
              "-c", "commit.gpgSign=false", "commit", "-qm", message)


async def seed_repositories(stack, forge, root, label, args):
    seed = root / "seed"
    seed.mkdir()
    if args.source:
        await forge.git(root, "clone", "--quiet", "--no-local", "--single-branch", "--no-tags", "--", str(args.source.resolve(strict=True)), str(seed))
        await forge.git(seed, "switch", "-qC", "main")
        await forge.git(seed, "remote", "remove", "origin")
        if (seed / ".forge").exists() or (seed / ".forge").is_symlink():
            raise RuntimeError("use a source without existing Forge workflows")
    else:
        await forge.git(seed, "init", "-qb", "main")
    workflow = seed / ".forge" / "workflow.yaml"
    workflow.parent.mkdir()
    workflow.write_text(WORKFLOW.replace("__LABEL__", label)
                        .replace("__ARCHIVE__", ARCHIVE if args.archive_source else "")
                        .replace("__IMAGE__", json.dumps(args.job_image)))
    if not args.source:
        (seed / "README.md").write_text("Forge mixed workload source data\n")
    payload_source = random.Random(743882)
    for index in range(args.repo_mib):
        with (seed / f"workload-{index:03}.bin").open("xb") as out:
            out.write(payload_source.randbytes(1024 * 1024))
    digest = hashlib.sha256()
    with (seed / "sample.bin").open("xb") as out:
        for offset in range(0, args.artifact_kib, 128):
            chunk = payload_source.randbytes(min(128, args.artifact_kib - offset) * 1024)
            digest.update(chunk)
            out.write(chunk)
    await forge.git(seed, "add", "-f", ".forge/workflow.yaml", "sample.bin", ":(top,glob)workload-*.bin")
    await commit(forge, seed, "Seed benchmark repository")

    targets = []
    for index in range(args.repositories):
        name = f"{label}-{index + 1}"
        path, remote = forge.repository(name)
        repo = await forge.api("POST", "/api/repos", {"name": name, "is_private": True}, expected=201)
        stack.push_async_callback(forge.api, "DELETE", path, expected=204)
        if args.secret_protection:
            await forge.api("PUT", path + "/secret-protection", {"mode": "block"})
        await forge.git(seed, "push", "-q", remote, "main")
        history = f"/api/pipelines?owner={forge.namespace}&repository={quote(name, safe='')}&limit=1"
        targets.append(Repository(repo["id"], path, remote, history))
    return targets, digest.digest()


async def developer_token(base, username, password):
    async with aiohttp.ClientSession(base, timeout=aiohttp.ClientTimeout(total=15),
                                     cookie_jar=aiohttp.CookieJar(unsafe=True), raise_for_status=True) as client:
        async with client.post("/api/auth/login", json={"username": username, "password": password},
                               allow_redirects=False) as login:
            csrf = login.cookies["forged_csrf"].value
        async with client.post("/api/user/tokens", headers={"X-CSRF-Token": csrf}, allow_redirects=False,
                               json={"name": "Mixed workload", "scopes": ["repo"]}) as response:
            return (await response.json())["plain"]


async def create_developers(stack, forge, label, repos, count):
    developers = []
    for index in range(count):
        username, password = f"{label}-dev-{index + 1}", secrets.token_hex(16)
        user = await forge.api("POST", "/api/admin/users", {
            "username": username, "email": f"{username}@example.test", "password": password,
        }, expected=201)
        stack.push_async_callback(forge.api, "DELETE", f"/api/admin/users/{username}", expected=204)
        for repo in repos:
            await forge.api("POST", repo.api_path + "/collaborators", {"username": username, "perm": "write"}, expected=201)
        token = await developer_token(forge.base, username, password)
        developers.append(Forge(forge.base, username, token, user["id"]))
    return developers


async def failed_jobs(forge, repo, jobs):
    details = []
    for job in jobs:
        if job["status"] == "success":
            continue
        job_id = job["id"]
        summary = f"job={job_id} runner={job.get('runner_id')} exit={job.get('exit_code')}"
        try:
            logs = await forge.api("GET", f"{repo}/jobs/{job_id}/logs")
        except (OSError, RuntimeError, ValueError):
            details.append(summary + " logs=unavailable")
            continue
        signals = ("HTTP Error", "load job source", "checkout", "index-pack", "lease",
                   "artifact", "docker", "timed out", "connection refused", "no space left")
        matches = {signal for row in logs for signal in signals if signal.lower() in row["line"].lower()}
        details.append(f"{summary} lines={len(logs)} signals={','.join(sorted(matches))}")
    return " ".join(details)


async def wait_for_pipeline(forge, target, commit_sha, runners, timeout):
    repo = target.api_path
    deadline = time.monotonic() + timeout
    pipeline_id = None
    while time.monotonic() < deadline:
        if all(not runner.exists() if isinstance(runner, Path) else runner.poll() is not None for runner in runners):
            raise RuntimeError("all Runner processes exited")
        if pipeline_id is None:
            pipelines = (await forge.api("GET", f"{target.history}&commit={commit_sha}"))["items"]
            pipeline_id = next((item["id"] for item in pipelines if item["commit_sha"] == commit_sha), None)
        if pipeline_id is not None:
            detail = await forge.api("GET", f"{repo}/pipelines/{pipeline_id}")
            if detail["pipeline"]["commit_sha"] != commit_sha:
                raise RuntimeError(f"pipeline {pipeline_id} ran a different revision")
            status = detail["pipeline"]["status"]
            if status == "success":
                return detail
            if status in TERMINAL:
                reason = await failed_jobs(forge, repo, detail["jobs"])
                raise RuntimeError(f"CI pipeline {pipeline_id} ended with {status} {reason}")
        await asyncio.sleep(1)
    raise RuntimeError(f"timed out waiting for commit {commit_sha[:12]} and pipeline {pipeline_id}")


def thread_run_delay_ns():
    try:
        fields = Path("/proc/thread-self/schedstat").read_bytes().split()
        return int(fields[1])
    except (OSError, IndexError, ValueError):
        return None


async def measure_journey(forge, root, target, trial, expected_digest, runners, timeout, clock, ready):
    repo, remote = target.api_path, target.remote
    branch = f"change-{trial}"
    target_ref = f"target-{trial}"
    with tempfile.TemporaryDirectory(dir=root, prefix=f"session-{trial}-") as temp:
        directory = Path(temp)
        metrics = {}

        async def timed(name, action, *args, **kwargs):
            delay = thread_run_delay_ns() if name in REQUESTS else None
            cpu = time.thread_time() if name in REQUESTS else None
            start = journey_start if name == "repo_read" else time.monotonic()
            result = await action(*args, **kwargs)
            end = time.monotonic()
            metrics[name] = end - start
            if cpu is not None:
                metrics[name + "_client_cpu"] = time.thread_time() - cpu
                if delay is not None:
                    after = thread_run_delay_ns()
                    if after is not None and after >= delay:
                        metrics[name + "_client_run_delay"] = (after - delay) / 1e9
                headers = metrics.pop("headers_at")
                metrics[name + "_headers"] = headers - start
                metrics[name + "_body"] = end - headers
                if "sent_at" in metrics:
                    metrics[name + "_client_queue"] = metrics["connecting_at"] - start
                    connected = metrics.pop("connected_at")
                    sent = metrics.pop("sent_at")
                    metrics[name + "_connect"] = connected - metrics.pop("connecting_at")
                    metrics[name + "_send"] = sent - connected
                    metrics[name + "_response_headers"] = headers - sent
            if "application" in metrics:
                application = metrics.pop("application")
                metrics[name + "_server"] = application
                metrics[name + "_outside"] = max(0, metrics[name] - application)
            return result

        if ready is not None:
            if ready.n_waiting + 1 == ready.parties:
                if process_gate is None:
                    ready.start = time.monotonic()
                else:
                    barrier, started = process_gate
                    barrier.wait()
                    with started.get_lock():
                        if not started.value:
                            started.value = time.monotonic()
                        ready.start = started.value
            async with asyncio.timeout(30):
                await ready.wait()
        journey_start = ready.start if ready is not None else time.monotonic()
        await timed("repo_read", forge.api, "GET", repo, timings=metrics)
        clone = clock()
        await timed("git_clone", forge.git, directory, "clone", "--quiet", "--branch", "main", remote, ".", timings=metrics)
        cloned = clock()
        launched = metrics.pop("clone_launch_at")
        spawned = metrics.pop("clone_spawned_at")
        metrics["clone_launch_queue"] = launched - journey_start - metrics["repo_read"]
        metrics["clone_spawn"] = spawned - launched
        metrics["repo_read_to_clone"] = spawned - journey_start
        metrics["repo_read_to_checkout"] = time.monotonic() - journey_start
        await forge.git(directory, "switch", "-qc", branch)
        with (directory / f"change-{trial}.txt").open("x") as out:
            out.write(f"Independent change {trial}\n")
        await commit(forge, directory, f"Benchmark change {trial}")
        commit_sha = await forge.git(directory, "rev-parse", "HEAD")
        push_epoch = clock()
        pushed_at = time.monotonic()
        await timed("git_push", forge.git, directory, "push", "--quiet", "--atomic", "origin",
                    f"HEAD:refs/heads/{branch}", f"main:refs/heads/{target_ref}")
        pushed_epoch = clock()
        pr = await timed("pr_open", forge.api, "POST", f"{repo}/prs", {
            "title": f"Change {trial}", "source_branch": branch, "target_branch": target_ref,
        }, expected=201, timings=metrics)
        if "pr_open_repo" in metrics:
            metrics["pr_plan"] += metrics["pr_open_repo"]
        detail = await wait_for_pipeline(forge, target, commit_sha, runners, timeout)
        metrics["push_to_ci_success"] = time.monotonic() - pushed_at
        observed_epoch = clock()
        pipeline = detail["pipeline"]["id"]
        job, = detail["jobs"]
        lifecycle = (detail["pipeline"]["created_at"], detail["pipeline"].get("started_at"), job["claimed_at"], job["finished_at"])
        artifacts = await forge.api("GET", f"{repo}/pipelines/{pipeline}/artifacts")
        artifact = next((item for item in artifacts if item["name"] == "sample.bin"), None)
        if artifact is None:
            raise RuntimeError(f"pipeline {pipeline} is missing its artifact")
        digest = await timed("artifact_download", forge.api, "GET", f"/api/ci/artifacts/download/{artifact['id']}", digest=True)
        if digest != expected_digest:
            raise RuntimeError(f"pipeline {pipeline} returned incorrect artifact bytes")
        await timed("pr_merge", forge.api, "POST", f"{repo}/prs/{pr['number']}/action", {"action": "merge"}, timings=metrics)
        result = await forge.api("GET", f"{repo}/prs/{pr['number']}")
        if result["state"] != "merged" or result["merge_commit"] != commit_sha:
            raise RuntimeError(f"pull request {pr['number']} did not merge the built commit")
        return metrics, job["id"], target.id, pipeline, lifecycle, (clone, cloned, push_epoch, pushed_epoch, observed_epoch, forge.actor_id)


async def measure_developer(forge, root, targets, trials, digest, runners, timeout, clock, ready):
    complete, errors = [], []
    async with forge.client():
        for index, trial in enumerate(trials):
            try:
                complete.append(await measure_journey(forge, root, targets[(trial - 1) % len(targets)],
                                                      trial, digest, runners, timeout, clock, ready if index == 0 else None))
            except (RuntimeError, aiohttp.ClientError, OSError, subprocess.SubprocessError, ValueError) as err:
                errors.append(f"Trial {trial}: {err}")
    return complete, errors


def collect_runs(futures):
    complete, errors = [], []
    for future in futures:
        completed, failed = future.result()[:2]
        complete.extend(completed)
        errors.extend(failed)
    return complete, errors


process_gate = None


def initialize_clients(gate):
    global process_gate
    process_gate = gate


async def measure_group(sessions, root, targets, digest, runners, timeout, clock, git_cpus, cgroup=None):
    ready = asyncio.Barrier(len(sessions))
    started = Future()

    def run_git_loop():
        try:
            if git_cpus:
                os.sched_setaffinity(0, git_cpus)
            with asyncio.Runner() as git:
                started.set_result(git.get_loop())
                git.get_loop().run_forever()
        except Exception as error:
            if started.done():
                raise
            started.set_exception(error)

    thread = Thread(target=run_git_loop)
    thread.start()
    loop = started.result()
    try:
        async with asyncio.TaskGroup() as group:
            futures = []
            for developer, trials in sessions:
                developer.git_loop = loop
                if git_cpus:
                    developer.git_command = ["nice", "-n", "5", "git"]
                futures.append(group.create_task(measure_developer(developer, root, targets, trials, digest,
                                                                   runners, timeout, clock, ready)))
            memory = await monitor_memory(cgroup, futures) if cgroup else None
    finally:
        loop.call_soon_threadsafe(loop.stop)
        thread.join()
    return (*collect_runs(futures), memory)


def run_group(*args):
    return asyncio.run(measure_group(*args))


def scope_path(pid):
    entry = next(line[4:] for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines()
                 if line.startswith("0::/"))
    if not entry or ".." in Path(entry).parts:
        raise RuntimeError("expected a dedicated cgroup v2 scope")
    return Path("/sys/fs/cgroup") / entry


def scope_counters(path):
    result = {}
    for filename in ("cpu.stat", "memory.events"):
        for line in (path / filename).read_text().splitlines():
            key, value = line.split()
            result[key] = int(value)
    for resource in ("cpu", "io", "memory"):
        pressure = path / f"{resource}.pressure"
        if pressure.exists():
            for line in pressure.read_text().splitlines():
                result[f"{resource}_{line.split()[0]}_usec"] = int(line.rsplit("=", 1)[1])
    return result


def tcp_counters():
    try:
        with Path("/proc/net/netstat").open() as stats:
            for row in stats:
                if row.startswith("TcpExt:"):
                    values = zip(row.split(), next(stats, "").split())
                    return {key: int(value) for key, value in values
                            if key in ("ListenOverflows", "ListenDrops", "TCPSynRetrans")}
    except OSError:
        pass
    return {}


def process_cpu(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    ticks = os.sysconf("SC_CLK_TCK")
    return {key: int(fields[index]) * 1_000_000 // ticks for index, key in enumerate(
        ("process_user_usec", "process_system_usec", "children_user_usec", "children_system_usec"), 11)}


async def monitor_memory(cgroup, futures, workers=()):
    def anonymous_bytes():
        with (cgroup / "memory.stat").open() as stats:
            for row in stats:
                if row.startswith("anon "):
                    return int(row.split()[1])
        raise RuntimeError("expected a cgroup v2 memory.stat with anon bytes")

    start = peak = end = anonymous_bytes()
    pending = futures
    while pending:
        _, pending = await asyncio.wait(pending, timeout=0.2)
        for worker in workers:
            worker.poll()
        end = anonymous_bytes()
        peak = max(peak, end)
    print(f"Server cgroup anon bytes (200 ms samples): start={start} peak={peak} end={end}")
    return {"start": start, "peak": peak, "end": end}


def latency_budget(value):
    name, sep, limit = value.partition("=")
    if not sep or name not in {"repo_read", "repo_read_to_clone", "repo_read_to_checkout",
                                "git_clone", "clone_launch_queue", "clone_spawn", "git_push", "pr_open", "created_to_claim",
                                "push_to_created", "post_receive_wait", "runner_checkout", "runner_network", "runner_setup", "runner_execute", "runner_refill_wait", "created_to_dispatch", "dispatch_to_claim", "claim_to_finish",
                                "finish_to_observed", "push_to_ci_success", "artifact_download", "pr_merge",
                                *(key + suffix for key in REQUESTS for suffix in
                                  ("_server", "_outside", "_headers", "_body", "_client_cpu", "_client_run_delay",
                                   "_client_queue", "_connect", "_send", "_response_headers")),
                                *CLONE_COMMANDS.values(), "clone_checkout", *CLONE_PHASES, *PUSH_PHASES, *PROGRAM_METRICS,
                                *("queue_" + key for key in QUEUE_PHASES),
                                *("pr_" + key for key in PR_PHASES)}:
        raise argparse.ArgumentTypeError("expected a known metric and milliseconds, e.g. pr_open=500")
    return name, positive_int(limit)


def slow_requests(runs, metrics):
    count = math.ceil(len(runs) / 20)
    groups = {}
    for name in (*REQUESTS, "git_clone", "git_push", "dispatch_to_claim", "runner_execute", "push_to_ci_success"):
        if name not in metrics:
            continue
        tail = sorted(runs, key=lambda run: run[name], reverse=True)[:count]
        groups[name] = {
            "samples": count,
            "mean_ms": {key: round(sum(run[key] for run in tail) * 1000 / count, 2)
                        for key in metrics},
        }
    return groups


def record_phases(metrics, keys, clock, operation, errors):
    if len(clock) != len(keys) + 1 or clock != sorted(clock):
        errors.append(f"{operation}: missing or inconsistent timestamps")
    else:
        metrics.update((key, b - a) for key, a, b in zip(keys, clock, clock[1:]))


async def stage_profile(completed, args, errors, forge, targets):
    stages = {}
    transfers = {}
    events = {*PUSH_EVENTS, *CLONE_EVENTS, "clone_shared"}
    repos = {target.id: target.api_path for target in targets}
    if args.server_timings:
        with args.server_timings.open(errors="replace") as lines:
            for line in lines:
                if line.startswith("ci timing "):
                    _, _, stage, key, micros = line.split()
                    if stage in events:
                        transfers.setdefault((stage, int(key)), []).append(int(micros) / 1e6)
                    else:
                        stages[stage, int(key)] = int(micros) / 1e6
    for samples in transfers.values():
        samples.sort()
    intervals = []
    for metrics, job, repo, pipeline, lifecycle, (clone, cloned, push, pushed, observed, actor) in completed:
        if args.server_timings:
            times = (stages.get(("created", pipeline)), *(stages.get((step, job)) for step in ("dispatched", "claimed", "finished")))
        else:
            times = tuple(datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp() if value else None for value in lifecycle)
        if None in times or not all(a <= b for a, b in zip(times, times[1:])):
            errors.append(f"pipeline {pipeline}: missing or inconsistent lifecycle timestamps {times}")
            continue
        created, dispatched, claimed, finished = times
        if args.server_timings:
            for operation, begin, end, markers, phases in (
                ("clone", clone, cloned, CLONE_EVENTS, CLONE_PHASES),
                ("push", push, pushed, PUSH_EVENTS, PUSH_PHASES),
            ):
                points = [begin]
                for event in markers:
                    samples = transfers.get((event, actor), ())
                    pos = bisect_left(samples, begin)
                    if pos < len(samples) and samples[pos] <= end:
                        points.append(samples[pos])
                if operation == "clone":
                    samples = transfers.get(("clone_shared", actor), ())
                    pos = bisect_left(samples, begin)
                    shared = samples[pos] if pos < len(samples) and samples[pos] <= end else points[-1]
                    points.insert(-1, shared)
                record_phases(metrics, phases, [*points, end], f"{operation} for pipeline {pipeline}", errors)
            if args.isolated_load:
                logs = await forge.api("GET", f"{repos[repo]}/jobs/{job}/logs")
                record = next((row["line"] for row in logs if row["line"].startswith("job-clock ")), "")
                values = [int(value) / 1e9 for value in record.split()[1:]]
                if len(values) != 5:
                    errors.append(f"job {job}: missing program timing data")
                    continue
                began, sending, sent, cpu, delay = values
                record_phases(metrics, PROGRAM_PHASES, [claimed, began, sending, sent, finished], f"job {job}", errors)
                metrics["program_setup_cpu"] = cpu
                if delay >= 0:
                    metrics["program_setup_run_delay"] = delay
        if args.server_timings or args.isolated_load:
            if created < push or observed < finished:
                errors.append(f"pipeline {pipeline}: server and client clocks disagree")
                continue
            metrics["push_to_created"] = created - push
            metrics["post_receive_wait"] = max(0, created - pushed)
            metrics["finish_to_observed"] = observed - finished
        metrics["created_to_dispatch"] = dispatched - created
        metrics["dispatch_to_claim"] = claimed - dispatched
        metrics["created_to_claim"] = claimed - created
        metrics["claim_to_finish"] = finished - claimed
        intervals.append((repo, job, dispatched, claimed, finished, metrics))
    return intervals


async def runner_profile(root, completed, errors, workers, args):
    timings = {}
    capacity = {}
    owners = {}
    with ExitStack() as stack:
        logs = {log.stem: stack.enter_context(log.open(errors="replace")) for log in root.glob("runner-*.log")}
        deadline = time.monotonic() + 10 + args.runner_concurrency * 2
        while True:
            for name, lines in logs.items():
                for line in lines:
                    if line.startswith("ci timing "):
                        _, _, reason, limit, micros = line.split()
                        capacity.setdefault(name, []).append((int(micros) / 1e6, int(limit), reason))
                    if line.startswith("runner timing "):
                        record = json.loads(line.removeprefix("runner timing "))
                        if record["job_id"] in owners:
                            errors.append(f"duplicate execution for job {record['job_id']}")
                        timings[record["job_id"]] = record
                        owners[record["job_id"]] = name
            if not args.verify_runner_pressure or errors:
                break
            if not any(reason == "pool_pressure" and limit < args.runner_concurrency
                       for events in capacity.values() for _, limit, reason in events):
                errors.append("no capacity reduction attributed to the job slice")
                break
            if any(worker.poll() is not None for worker in workers):
                errors.append("Runner exited during pressure verification")
                break
            if all(events[-1][1:] == (args.runner_concurrency, "recovery") for events in capacity.values()):
                break
            if time.monotonic() >= deadline:
                errors.append("Runner capacity failed to recover after load subsided")
                break
            await asyncio.sleep(0.5)
    for metrics, job, *_ in completed:
        if job not in timings:
            errors.append(f"missing execution times for job {job}")
        else:
            for key in ("checkout", "network", "setup", "execute"):
                metrics["runner_" + key] = timings[job][key + "_us"] / 1e6
    return capacity, owners, Counter(record["source"] for record in timings.values())


def queue_pressure(intervals, targets, args, capacity, owners):
    if capacity and not args.server_timings:
        return None, None
    free = {0: 0} if args.shared_runners else {target.id: 0 for target in targets}
    limits = {}
    scope = {}
    events = []
    for index in range(args.runners):
        runner = f"runner-{index + 1}"
        repo = 0 if args.shared_runners else targets[index % len(targets)].id
        scope[runner] = repo
        limits[runner] = args.runner_concurrency
        free[repo] += args.runner_concurrency
        events.extend((at, repo, runner, 0, 0, limit, None) for at, limit, _ in capacity.get(runner, ()))
    for repo, job, dispatch, claim, finish, metrics in intervals:
        if args.shared_runners:
            repo = 0
        runner = owners.get(job)
        if runner not in limits:
            return None, None
        if scope[runner] != repo:
            raise RuntimeError("job claimed outside Runner repository scope")
        events.extend([(dispatch, repo, runner, 1, 0, 0, metrics), (claim, repo, runner, -1, 1, 0, metrics),
                       (finish, repo, runner, 0, -1, 0, None)])
    running = dict.fromkeys(limits, 0)
    depth = dict.fromkeys(free, 0)
    demand = dict.fromkeys(free, 0.0)
    idle = {runner: deque([0.0] * count) for runner, count in limits.items()}
    busy_time = dict.fromkeys(free, 0.0)
    updated = dict.fromkeys(free, 0.0)
    all_busy = 0.0
    slots = dict(busy=0.0, backlog_busy=0.0, backlog_idle=0.0, backlog_elapsed=0.0,
                 idle_with_demand=0.0, retired_idle=0.0)
    last = waiting = occupied = 0
    available = maximum = sum(limits.values())
    for at, repo, runner, arrivals, active, limit, metrics in sorted(events, key=lambda event: event[0]):
        elapsed = at - last
        slots["busy"] += occupied * elapsed
        if waiting >= maximum:
            slots["backlog_elapsed"] += elapsed
            slots["backlog_busy"] += occupied * elapsed
            slots["backlog_idle"] += available * elapsed
        if not available:
            all_busy += elapsed
        interval = at - updated[repo]
        if depth[repo]:
            demand[repo] += interval
            slots["idle_with_demand"] += interval * free[repo]
        if not free[repo]:
            busy_time[repo] += interval
        updated[repo] = at
        if arrivals:
            for phase, value in zip(QUEUE_PHASES, (all_busy, busy_time[repo] - all_busy, at - busy_time[repo])):
                key = "queue_" + phase
                if arrivals > 0:
                    metrics[key] = value
                else:
                    metrics[key] = max(0.0, value - metrics[key])
            if arrivals < 0 and not math.isclose(sum(metrics["queue_" + phase] for phase in QUEUE_PHASES),
                                                 metrics["dispatch_to_claim"], abs_tol=1e-6):
                raise RuntimeError("job queue phases disagree with measured claim latency")
        waiting += arrivals
        depth[repo] += arrivals
        before = max(0, limits[runner] - running[runner])
        running[runner] += active
        occupied += active
        if limit:
            limits[runner] = limit
        delta = max(0, limits[runner] - running[runner]) - before
        if active > 0:
            if running[runner] > args.runner_concurrency:
                raise RuntimeError("Runner exceeded configured concurrency")
            metrics["runner_refill_wait"] = demand[repo] - idle[runner].popleft() if before else 0.0
        elif delta > 0:
            idle[runner].extend([demand[repo]] * delta)
        elif delta < 0:
            for _ in range(-delta):
                slots["retired_idle"] += demand[repo] - idle[runner].pop()
        free[repo] += delta
        available += delta
        last = at
    pressure = {phase: math.fsum(metrics["queue_" + phase] for *_, metrics in intervals) for phase in QUEUE_PHASES}
    executing = math.fsum(finish - claim for _, _, _, claim, finish, _ in intervals)
    if not math.isclose(slots["busy"], executing, abs_tol=1e-6):
        raise RuntimeError("slot occupancy disagrees with measured job durations")
    slots["unclaimed_idle"] = math.fsum(demand[scope[name]] - at for name, times in idle.items() for at in times)
    refilled = math.fsum(metrics["runner_refill_wait"] for *_, metrics in intervals)
    if not math.isclose(slots["idle_with_demand"], refilled + slots["retired_idle"] + slots["unclaimed_idle"], abs_tol=1e-6):
        raise RuntimeError("slot refill times disagree with queue demand")
    return pressure, slots


def report_profile(args, total_time, runs, errors, memory, scopes, tcp, pressure, slots, capacity, sources):
    violations = []
    metrics = {}
    complete = len(runs)
    print(f"{complete}/{args.trials} complete in {total_time:.2f}s, {len(errors)} failed")
    print("Metric                   Samples       P50 ms       P95 ms")
    if runs:
        for metric in runs[0]:
            if not all(metric in run for run in runs):
                continue
            values = sorted(run[metric] * 1000 for run in runs)
            p50 = values[math.ceil(0.50 * complete) - 1]
            p95 = values[math.ceil(0.95 * complete) - 1]
            print(f"{metric:24} {complete:7} {p50:12.1f} {p95:12.1f}")
            metrics[metric] = {"p50_ms": p50, "p95_ms": p95}
    for name, limit in args.max_p95:
        if name not in metrics or metrics[name]["p95_ms"] > limit:
            violations.append(f"{name} P95 unavailable or exceeds {limit} ms")
    if args.max_anon_mib and (not memory or memory["peak"] > args.max_anon_mib * 1024 ** 2):
        violations.append(f"server anonymous memory unavailable or exceeds {args.max_anon_mib} MiB")
    for error in errors + violations:
        print(error)
    passed = complete == args.trials and not errors and not violations
    rss = None
    if args.server_pid:
        with Path(f"/proc/{args.server_pid}/status").open() as status:
            rss = next(int(line.split()[1]) * 1024 for line in status if line.startswith("VmHWM:"))
        print(f"Server process peak RSS: {rss} bytes")
    if args.report:
        args.report.write_text(json.dumps({
            "passed": passed, "users": args.users, "repositories": args.repositories,
            "runners": args.runners, "runner_concurrency": args.runner_concurrency,
            "shared_runners": args.shared_runners, "packed_clone": args.packed_clone, "job_image": args.job_image,
            "archive_source": args.archive_source, "verify_runner_pressure": args.verify_runner_pressure,
            "job_slice": os.environ.get("FORGED_RUNNER_DOCKER_SLICE"),
            "load_cpus": args.load_cpus, "git_client_cpus": args.git_client_cpus, "server_cpus": args.server_cpus,
            "load_processes": args.load_processes, "http_client": f"aiohttp/{aiohttp.__version__}",
            "container_cpus": os.environ.get("FORGED_RUNNER_DOCKER_CPUSET_CPUS"),
            "runner_container_limits": {key: int(os.environ[key]) for key in
                ("FORGED_RUNNER_DOCKER_CPU_MILLIS", "FORGED_RUNNER_DOCKER_MEMORY_MIB",
                 "FORGED_RUNNER_DOCKER_CPU_SHARES") if os.environ.get(key)},
            "repo_mib": args.repo_mib, "artifact_kib": args.artifact_kib,
            "seconds": total_time, "trials": args.trials, "completed": complete, "failed": len(errors),
            "metrics": metrics, "anon_bytes": memory, "peak_rss_bytes": rss, "violations": violations,
            "ci_clock": "monotonic" if args.server_timings else "wall",
            "scopes": scopes, "network_namespace": tcp, "queue_job_seconds": pressure, "runner_slot_seconds": slots,
            "runner_capacity_changes": capacity, "slowest_5_percent": slow_requests(runs, metrics),
            "runner_sources": sources,
            "server_concurrency_overrides": {key: int(os.environ[key]) for key in
                ("FORGED_HTTP_BACKLOG", "FORGED_GIT_PACK_CONCURRENCY", "FORGED_GIT_PACK_MIN_CONCURRENCY", "FORGED_GIT_PACK_STREAMS", "FORGED_GIT_PACK_MIN_STREAMS", "FORGED_GIT_SPOOL_MIB", "FORGED_GIT_RECEIVE_CONCURRENCY", "FORGED_GIT_RECEIVE_MIN_CONCURRENCY", "FORGED_PR_PLAN_CONCURRENCY", "FORGED_POSTGRES_POOL_LIMIT") if args.server_pid and key in os.environ},
            "max_p95_ms": dict(args.max_p95), "max_anon_mib": args.max_anon_mib
        }, indent=2) + "\n")
    return passed


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True, type=server_url)
    parser.add_argument("--job-api-url", type=server_url, help="Forge origin reachable from job containers")
    parser.add_argument("--user", default="admin", help="Forge admin account owning the benchmark repositories")
    parser.add_argument("--runner-binary", default=str(ROOT / "forged-runner"))
    parser.add_argument("--server-timings", type=Path, help="same-host Forge CI timing log, measured with CLOCK_MONOTONIC")
    parser.add_argument("--server-pid", type=positive_int, help="record the Linux server process peak RSS")
    parser.add_argument("--server-cgroup", type=Path, help="local Linux cgroup v2 directory of the Forge server")
    parser.add_argument("--isolated-load", action="store_true", help="require independent cgroup v2 scopes for server and load")
    parser.add_argument("--users", type=positive_int, default=8, help="concurrent developer sessions")
    parser.add_argument("--trials", type=positive_int, default=32, help="total number of complete developer sessions")
    parser.add_argument("--runners", type=positive_int, default=4)
    parser.add_argument("--job-image", default="python:3.13-alpine", help="trusted Python 3 job image on each Runner")
    parser.add_argument("--runner-cpu-percent", type=positive_int, help="separate CPU quota per external Runner process")
    parser.add_argument("--load-cpus", type=cpu_list, help="pin load generation to these comma-separated Linux CPU IDs, with lower priority for Git")
    parser.add_argument("--git-client-cpus", type=cpu_list, help="subset of load CPUs for client Git commands")
    parser.add_argument("--load-processes", type=positive_int, default=1, help="partition sessions across isolated client processes")
    parser.add_argument("--shared-runners", action="store_true", help="register instance Runners only on a disposable isolated server")
    parser.add_argument("--packed-clone", action="store_true", help="use the Forge CLI fetch.unpackLimit setting for developer clones")
    parser.add_argument("--archive-source", action="store_true", help="compress and verify the generated binary files in every CI job")
    parser.add_argument("--verify-runner-pressure", action="store_true", help="require pool-induced throttling and recovery of Runner capacity")
    parser.add_argument("--runner-concurrency", type=positive_int, default=1)
    parser.add_argument("--repositories", type=positive_int, default=4)
    parser.add_argument("--source", type=Path, help="trusted local Git repository to clone into isolated private benchmark repositories")
    parser.add_argument("--repo-mib", type=positive_int, default=8, help="incompressible data per repository")
    parser.add_argument("--artifact-kib", type=positive_int, default=512)
    parser.add_argument("--timeout", type=positive_int, default=180, help="seconds to wait for CI after opening a PR")
    parser.add_argument("--secret-protection", action="store_true", help="enable secret push protection for the benchmark repositories")
    parser.add_argument("--max-p95", type=latency_budget, action="append", default=[], metavar="METRIC=MS")
    parser.add_argument("--max-anon-mib", type=positive_int)
    parser.add_argument("--report", type=Path, help="write the summary and budget violations as JSON")
    args = parser.parse_args()
    if args.load_processes > min(32, args.users) or args.load_processes > 1 and not args.isolated_load:
        parser.error("multiple load processes require --isolated-load and at most 32 processes up to the user count")
    if not args.job_image or args.job_image.startswith("-") or any(
            not (char.isascii() and char.isalnum() or char in "./_:@-") for char in args.job_image):
        parser.error("--job-image requires a Docker image reference")
    args.server_cpus = sorted(os.sched_getaffinity(args.server_pid)) if args.isolated_load and args.server_pid else None
    if args.verify_runner_pressure and (not args.isolated_load or args.runner_concurrency < 2
                                        or not os.environ.get("FORGED_RUNNER_DOCKER_SLICE")):
        parser.error("--verify-runner-pressure requires isolated load, concurrent Runners and a dedicated Docker slice")
    paths = {}
    if args.runner_cpu_percent and not args.isolated_load:
        parser.error("--runner-cpu-percent requires --isolated-load")
    if args.git_client_cpus is not None and args.load_cpus is None:
        parser.error("--git-client-cpus requires --load-cpus")
    if args.load_cpus is not None:
        if not args.isolated_load or not args.runner_cpu_percent:
            parser.error("--load-cpus requires isolated load and separate Runner scopes")
        if not set(args.load_cpus).issubset(os.sched_getaffinity(0)):
            parser.error("requested load CPUs are unavailable")
        if args.git_client_cpus and not set(args.git_client_cpus).issubset(args.load_cpus):
            parser.error("--git-client-cpus must be within --load-cpus")
    budgets = {name for name, _ in args.max_p95}
    if not args.server_timings and budgets.intersection(CLONE_PHASES + PUSH_PHASES + PROGRAM_METRICS):
        parser.error("clone, push and program phase budgets require --server-timings")
    if not args.isolated_load and budgets.intersection(PROGRAM_METRICS):
        parser.error("program phase budgets require --isolated-load on the same host")
    if not args.server_timings and not args.isolated_load and budgets.intersection({"push_to_created", "post_receive_wait", "finish_to_observed"}):
        parser.error("metrics comparing client and server timestamps require --isolated-load on the same host")
    if args.isolated_load:
        if not args.server_pid or args.server_cgroup:
            parser.error("--isolated-load requires --server-pid and discovers its cgroup")
        args.server_cgroup = scope_path(args.server_pid)
        clients = scope_path(os.getpid())
        if clients.is_relative_to(args.server_cgroup) or args.server_cgroup.is_relative_to(clients):
            parser.error("server and load must be in separate cgroup subtrees")
        paths = {"server": args.server_cgroup, "load": clients}
    if args.max_anon_mib and not args.server_cgroup:
        parser.error("--max-anon-mib requires --server-cgroup")
    if len(budgets) != len(args.max_p95):
        parser.error("provide only one budget per metric")
    if args.users > args.trials or math.ceil(args.users / args.repositories) > 200:
        parser.error("users must be within trials and at most 200 concurrent sessions per repository")
    if args.runner_concurrency > 64:
        parser.error("runner concurrency cannot exceed 64")
    if args.shared_runners and (not args.isolated_load or urlsplit(args.base_url).hostname != "127.0.0.1"):
        parser.error("--shared-runners requires a disposable isolated loopback server")
    if not args.shared_runners and args.runners < args.repositories:
        parser.error("each benchmark repository requires at least one Runner")
    token = os.environ.pop("FORGED_PERF_PAT", None)
    if not token:
        parser.error("set FORGED_PERF_PAT to a repo,admin PAT for the benchmark administrator")

    label = f"mixed-{secrets.token_hex(5)}"
    print(f"Benchmark {label} · {args.users} concurrent users · {args.runners} Docker Runners × {args.runner_concurrency} slots · "
          f"{args.repositories} repos × {args.repo_mib} MiB · {args.artifact_kib} KiB artifact", flush=True)
    forge = Forge(args.base_url, args.user, token)
    try:
        async with AsyncExitStack() as cleanup:
            temp = cleanup.enter_context(tempfile.TemporaryDirectory(prefix="forged-mixed-load-"))
            await cleanup.enter_async_context(forge.client())
            root = Path(temp)
            targets, expected_digest = await seed_repositories(cleanup, forge, root, label, args)
            developers = await create_developers(cleanup, forge, label, targets, args.users)
            if args.packed_clone:
                for developer in developers:
                    developer.git_env.update(GIT_CONFIG_COUNT="2", GIT_CONFIG_KEY_1="fetch.unpackLimit", GIT_CONFIG_VALUE_1="1")
            workers = await register_runners(cleanup, forge, root, label, targets, args)
            if args.runner_cpu_percent:
                for index, worker in enumerate(workers, 1):
                    group = scope_path(worker.pid)
                    if any(group.is_relative_to(path) or path.is_relative_to(group) for path in paths.values()):
                        raise RuntimeError("Runner CPU isolation failed")
                    paths[f"runner_{index}"] = group
            if args.load_cpus:
                os.sched_setaffinity(0, args.load_cpus)
                if sorted(os.sched_getaffinity(0)) != args.load_cpus:
                    raise RuntimeError("load generator CPU affinity mismatch")
            git_cpus = args.git_client_cpus or args.load_cpus
            counters = {name: scope_counters(path) for name, path in paths.items()}
            tcp = {}
            if args.isolated_load:
                before = process_cpu(args.server_pid)
                tcp_start = tcp_counters()
            clock = time.monotonic if args.server_timings else time.time
            start = time.monotonic()
            sessions = [(developer, range(i + 1, args.trials + 1, args.users)) for i, developer in enumerate(developers)]
            if args.load_processes == 1:
                complete, errors, memory = await measure_group(
                    sessions, root, targets, expected_digest, workers, args.timeout, clock, git_cpus, args.server_cgroup,
                )
            else:
                context = multiprocessing.get_context("spawn")
                count = args.load_processes
                gate = (context.Barrier(count, timeout=30), context.Value("d", 0.0))
                runners = [Path(f"/proc/{worker.pid}") for worker in workers]
                with ProcessPoolExecutor(count, mp_context=context, initializer=initialize_clients, initargs=(gate,)) as pool:
                    futures = [pool.submit(run_group, sessions[i * args.users // count:(i + 1) * args.users // count],
                                           root, targets, expected_digest, runners, args.timeout, clock, git_cpus) for i in range(count)]
                    pending = [asyncio.wrap_future(f) for f in futures]
                    memory = await monitor_memory(args.server_cgroup, pending, workers)
                    complete, errors = collect_runs(pending)
            elapsed = time.monotonic() - start
            scopes = {}
            for name, path in paths.items():
                delta = {key: value - counters[name][key] for key, value in scope_counters(path).items()}
                scopes[name] = dict(delta, cpu_max=(path / "cpu.max").read_text().strip(),
                                    mean_cores=delta["usage_usec"] / 1e6 / elapsed)
            if args.isolated_load:
                tcp = {key: value - tcp_start[key] for key, value in tcp_counters().items()
                       if key in tcp_start and value >= tcp_start[key]}
                scopes["server"].update({key: value - before[key] for key, value in process_cpu(args.server_pid).items()})
            capacity, owners, sources = await runner_profile(root, complete, errors, workers, args)
            intervals = await stage_profile(complete, args, errors, forge, targets)
            pressure, slots = queue_pressure(intervals, targets, args, capacity, owners) if len(intervals) == args.trials else (None, None)
            runs = [metrics for metrics, *_ in complete]
            return int(not report_profile(args, elapsed, runs, errors, memory, scopes, tcp, pressure, slots, capacity, sources))
    except (RuntimeError, OSError, aiohttp.ClientError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Benchmark {label}: {error}\n")


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))
