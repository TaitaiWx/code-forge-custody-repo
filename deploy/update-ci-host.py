#!/usr/bin/env python3
"""Deploy and supervise Forge on the internal CI host."""

import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import fcntl
import hashlib
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import subprocess
import tarfile
import tempfile
import time
from urllib.error import URLError
from urllib.parse import urlencode
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


SERVICE = os.environ.get("FORGED_UPDATE_SERVICE", "forged")
HTTP_PORT = int(os.environ.get("FORGED_UPDATE_HTTP_PORT", "18080"))
SSH_PORT = int(os.environ.get("FORGED_UPDATE_SSH_PORT", "12222"))
if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,47}", SERVICE) or not (
    0 < HTTP_PORT <= 65535 and 0 < SSH_PORT <= 65535 and HTTP_PORT != SSH_PORT
):
    raise ValueError("Invalid Forge service name or ports")
BASE_URL = f"http://127.0.0.1:{HTTP_PORT}"
OWNER = "admin"
REPOSITORY = "code-forge-custody-repo"
REPO_API = f"/api/repos/{OWNER}/{REPOSITORY}"
WORKFLOW = ".forge/workflow.yaml"
ARTIFACT = "forge-linux-amd64"
BINARIES = ("forged", "forged-runner", "forge")
MAX_ARTIFACT_SIZE = 512 << 20
RUNTIME_IMAGE = "forged-runtime:24.04"
RUNNER_LABEL = "dev.forged.ci.runner"
FAILED_LIVENESS_LIMIT = 3
STARTUP_GRACE = 60
RECOVERY_INTERVAL = 60
SUPERVISOR_INTERVAL = 5


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


CLIENT = build_opener(ProxyHandler({}), NoRedirect())


def run(*args, stdout=None, env=None, timeout=None):
    return subprocess.run(args, check=True, text=True, stdout=stdout, env=env, timeout=timeout).stdout


def capture(*args, env=None, timeout=None):
    return run(*args, stdout=subprocess.PIPE, env=env, timeout=timeout).strip()


def open_request(path, token=None, timeout=4):
    headers = {"Authorization": "Bearer " + token} if token else {}
    return CLIENT.open(Request(BASE_URL + path, headers=headers), timeout=timeout)


def request(path, timeout=4, token=None):
    with open_request(path, token, timeout) as response:
        return response.read().decode()


@contextmanager
def container_lock(state, *, wait=False):
    with (state / "container.lock").open("ab") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX if wait else fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            yield False
        else:
            yield True


def livez(base_url):
    try:
        with CLIENT.open(Request(base_url + "/livez"), timeout=2) as response:
            return response.status == 200 and response.read(4) == b"ok\n"
    except (URLError, OSError, HTTPException):
        return False


def watched_container(name):
    container_id, policy, status = capture(
        "docker", "inspect", "--type", "container", "--format",
        "{{.Id}} {{.HostConfig.RestartPolicy.Name}} {{json .State}}", name, timeout=4,
    ).split(" ", 2)
    status = json.loads(status)
    return container_id, {
        "RestartPolicy": policy,
        **{key: status[key] for key in ("Running", "Paused", "Restarting", "StartedAt")},
    }


def supervise_once(state, runtime, name, base_url):
    with container_lock(state) as locked:
        if not locked:
            return
        container_id, status = watched_container(name)
        if status["RestartPolicy"] != "no":
            raise RuntimeError(f"{name} must use the Forge supervisor as its only restart policy")
        snapshot = [container_id, status["StartedAt"]]
        path = runtime / "supervisor.json"
        record = json.loads(path.read_text()) if path.exists() else {}
        failures = record.get("failures", 0) if record.get("container") == snapshot else 0
        recovery_at = record.get("recovery_at")

        if status["Paused"] or status["Restarting"]:
            if record.get("failures"):
                save_supervisor(path, snapshot, 0, recovery_at)
            return

        if status["Running"]:
            started = datetime.fromisoformat(status["StartedAt"])
            age = (datetime.now(timezone.utc) - started).total_seconds()
            if age < STARTUP_GRACE or livez(base_url):
                if record.get("failures"):
                    save_supervisor(path, snapshot, 0, recovery_at)
                return
            failures += 1
            if failures < FAILED_LIVENESS_LIMIT:
                save_supervisor(path, snapshot, failures, recovery_at)
                return

        now = time.monotonic()
        if recovery_at is not None and now - recovery_at < RECOVERY_INTERVAL:
            if failures == FAILED_LIVENESS_LIMIT:
                print(f"{name} remains unresponsive. Automatic recovery is rate limited.", flush=True)
                save_supervisor(path, snapshot, failures, recovery_at)
            return

        if watched_container(name) != (container_id, status):
            return
        save_supervisor(path, snapshot, 0, now)
        if status["Running"]:
            print(f"Restarting {name} after {FAILED_LIVENESS_LIMIT} failed liveness checks.", flush=True)
            run("docker", "restart", "--timeout", "10", container_id, timeout=20)
        else:
            print(f"Starting stopped container {name}.", flush=True)
            run("docker", "start", container_id, timeout=20)


def save_supervisor(path, snapshot, failures, recovery_at):
    pending = path.with_suffix(".tmp")
    pending.write_text(json.dumps({"container": snapshot, "failures": failures, "recovery_at": recovery_at}))
    pending.replace(path)


def notify_systemd():
    address = os.environ.get("NOTIFY_SOCKET")
    if not address:
        return
    if address.startswith("@"):
        address = "\0" + address[1:]
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as notifier:
        notifier.settimeout(1)
        notifier.sendto(b"WATCHDOG=1", address)


def supervise(state, runtime, name, base_url):
    stopping = False

    def request_stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, request_stop)
    while not stopping:
        notify_systemd()
        try:
            supervise_once(state, runtime, name, base_url)
        except (OSError, subprocess.SubprocessError) as error:
            print(f"Failed to check or recover {name}: {error}", flush=True)
        if not stopping:
            time.sleep(SUPERVISOR_INTERVAL)

    with container_lock(state, wait=True):
        container_id, status = watched_container(name)
        if status["Running"]:
            run("docker", "stop", "--timeout", "30", container_id, timeout=40)


def api(path, token):
    return json.loads(request(path, token=token))


def main_revision(token):
    branches = api(f"{REPO_API}/branches", token)
    revision = next((branch["commit"] for branch in branches if branch["name"] == "main"), None)
    if revision is not None and not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", revision):
        raise RuntimeError("Forge returned an invalid main revision")
    return revision


def approved_artifact(token, revision):
    query = urlencode({"owner": OWNER, "repository": REPOSITORY, "commit": revision, "limit": 100})
    runs = api(f"/api/pipelines?{query}", token)["items"]
    candidates = (run for run in runs if run["workflow"] == WORKFLOW
                  and run["commit_sha"] == revision and run["ref"] == "main"
                  and run["trigger"] == "push")
    latest = max(candidates, key=lambda run: run["id"], default=None)
    if latest is None or latest["status"] != "success":
        return None

    pipeline_id = latest["id"]
    detail = api(f"{REPO_API}/pipelines/{pipeline_id}", token)
    jobs = {job["name"]: job for job in detail["jobs"]}
    if detail["pipeline"] != {key: latest[key] for key in detail["pipeline"]} or any(
        jobs.get(name, {}).get("status") != "success" for name in ("web", "binaries", "verify")
    ):
        return None

    artifacts = [item for item in api(f"{REPO_API}/pipelines/{pipeline_id}/artifacts", token)
                 if item["name"] == ARTIFACT and item["job_id"] == jobs["binaries"]["id"]]
    if len(artifacts) != 1:
        raise RuntimeError("Expected one verified Forge deployment artifact")
    return pipeline_id, artifacts[0]


def unpack_artifact(archive, directory, revision):
    expected = {*BINARIES, "COMMIT", "SHA256SUMS"}
    found = set()
    total = 0
    with tarfile.open(archive, mode="r|gz") as bundle:
        for entry in bundle:
            name = entry.name.removeprefix("./")
            if entry.isdir() and name in ("", "."):
                continue
            total += entry.size
            limit = MAX_ARTIFACT_SIZE if name in BINARIES else 1024
            if (name not in expected or name in found or not entry.isfile()
                    or not 0 < entry.size <= limit or total > MAX_ARTIFACT_SIZE):
                raise RuntimeError("Invalid Forge deployment archive")
            with bundle.extractfile(entry) as source, (directory / name).open("xb") as output:
                shutil.copyfileobj(source, output)
            found.add(name)
    if found != expected or (directory / "COMMIT").read_text().strip() != revision:
        raise RuntimeError("The artifact does not match the approved Forge revision")

    checksums = {}
    for line in (directory / "SHA256SUMS").read_text().splitlines():
        entry = re.fullmatch(r"([0-9a-f]{64})  (COMMIT|forge|forged|forged-runner)", line)
        if not entry or entry[2] in checksums:
            raise RuntimeError("Invalid Forge artifact checksum manifest")
        checksums[entry[2]] = entry[1]
    if checksums.keys() != expected - {"SHA256SUMS"}:
        raise RuntimeError("Incomplete Forge artifact checksum manifest")
    for name, expected_hash in checksums.items():
        with (directory / name).open("rb") as payload:
            if hashlib.file_digest(payload, "sha256").hexdigest() != expected_hash:
                raise RuntimeError(f"Forge artifact checksum mismatch: {name}")
        if name in BINARIES:
            (directory / name).chmod(0o755)


@contextmanager
def drain_ci(container):
    command = ["docker", "exec", "-i", container, "forged", "ci-drain"]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as guard:
        try:
            if not select.select([guard.stdout], [], [], 15)[0]:
                raise TimeoutError("Timed out waiting for Forge CI admission")
            status = guard.stdout.readline().strip()
            if status == "busy":
                yield False
            elif status == "idle" and guard.poll() is None:
                running = capture(
                    "docker", "ps", "--filter", f"label={RUNNER_LABEL}", "--format", "{{.ID}}",
                    timeout=5,
                )
                yield not running and guard.poll() is None
            else:
                raise RuntimeError("Forge did not confirm CI drain")
        finally:
            guard.stdin.close()
            try:
                guard.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guard.kill()
                guard.wait()


def wait_ready(container):
    for _ in range(45):
        active, state = watched_container(SERVICE)
        if active != container or not state["Running"]:
            raise RuntimeError("Forge stopped or was replaced before becoming ready")
        try:
            if json.loads(request("/readyz", timeout=1))["status"] == "ready":
                return
        except (URLError, TimeoutError, OSError, HTTPException, ValueError, KeyError):
            pass
        time.sleep(1)
    raise RuntimeError("Forge did not become ready")


def container_environment(container):
    env = dict(entry.split("=", 1) for entry in container["Config"]["Env"])
    return {key: value for key, value in env.items() if key not in {"HOME", "PATH"}}


def schema_status(container):
    return json.loads(capture("docker", "exec", container, "forged", "schema", "status"))


def candidate_schema(image, current):
    env = container_environment(current)
    if env.get("FORGED_DB_DRIVER") != "postgres":
        raise RuntimeError("This updater requires the CI host's PostgreSQL installation")
    return json.loads(capture(
        "docker", "run", "--rm", "--network", current["HostConfig"]["NetworkMode"],
        "--env", "FORGED_DB_DRIVER", "--env", "FORGED_DATABASE_URL",
        image, "schema", "status", env={
            **os.environ, "FORGED_DB_DRIVER": env["FORGED_DB_DRIVER"],
            "FORGED_DATABASE_URL": env["FORGED_DATABASE_URL"],
        },
    ))


def build(revision, image, artifact, token):
    size = artifact["size"]
    if not 0 < size <= MAX_ARTIFACT_SIZE:
        raise RuntimeError("Invalid Forge artifact download size")
    run("docker", "image", "inspect", RUNTIME_IMAGE, stdout=subprocess.DEVNULL)
    with tempfile.TemporaryDirectory() as work:
        context = Path(work) / "image"
        context.mkdir()
        archive = Path(work) / "artifact.tar.gz"
        with open_request(f"/api/ci/artifacts/download/{artifact['id']}", token, 60) as response:
            with archive.open("wb") as target:
                remaining = size
                while remaining:
                    block = response.read(min(1 << 20, remaining))
                    if not block:
                        raise RuntimeError("Incomplete Forge artifact download")
                    target.write(block)
                    remaining -= len(block)
                if response.read(1):
                    raise RuntimeError("Forge artifact download exceeds its recorded size")
        unpack_artifact(archive, context, revision)
        (context / "Dockerfile").write_text(f"FROM {RUNTIME_IMAGE}\n"
            f"COPY {' '.join(BINARIES)} /usr/local/bin/\n")
        run("docker", "build", "--network", "none", "--tag", image,
            "--label", f"org.opencontainers.image.revision={revision}", str(context),
            env={**os.environ, "DOCKER_BUILDKIT": "0"})
    for name in BINARIES:
        version = capture("docker", "run", "--rm", "--network", "none", "--entrypoint",
                          f"/usr/local/bin/{name}", image, "--version")
        if version != f"{name} {revision}":
            raise RuntimeError(f"Candidate {name} has an unexpected version")
    run("docker", "run", "--rm", "--network", "none", image, "self-test")


def create_candidate(current, candidate, image):
    host = current["HostConfig"]
    network = SERVICE + "-net"
    volume = SERVICE + "-data:/data"
    ports = {"2222/tcp": SSH_PORT, "8080/tcp": HTTP_PORT}
    if (current["Name"] != "/" + SERVICE or host["NetworkMode"] != network or host["Binds"] != [volume]
            or set(host["PortBindings"]) != ports.keys() or current["Config"]["User"] != "forged"
            or host["RestartPolicy"]["Name"] != "no"):
        raise RuntimeError("The live container's network, ports or storage settings have changed")
    publish = []
    for port, external in ports.items():
        bindings = host["PortBindings"][port]
        if len(bindings) != 1 or bindings[0]["HostPort"] != str(external):
            raise RuntimeError("Unexpected published port")
        ip = bindings[0]["HostIp"]
        if ip not in ("", "127.0.0.1"):
            raise RuntimeError("Unexpected bind address")
        publish.extend(["--publish", (ip + ":" if ip else "") + f"{external}:{port}"])
    env = container_environment(current)
    options = [part for key in env for part in ("--env", key)]
    return capture(
        "docker", "create", "--name", candidate, "--restart", "no",
        "--network", network, *publish,
        "--volume", volume, *options, image, "serve",
        env={**os.environ, **env},
    )


def replace(current, image, revision):
    previous = current["Id"]
    previous_name = SERVICE + "-previous-" + previous[:12]
    candidate = create_candidate(current, SERVICE + "-candidate-" + revision[:12], image)
    renamed = False
    stopped = False
    try:
        with drain_ci(previous) as drained:
            if not drained:
                print("Forge has active CI jobs. Retrying at the next interval.")
                run("docker", "rm", candidate)
                return False
            run("docker", "stop", "--timeout", "30", previous)
            stopped = True
        run("docker", "rename", previous, previous_name)
        renamed = True
        run("docker", "rename", candidate, SERVICE)
        run("docker", "start", candidate)
        wait_ready(candidate)
    except BaseException:
        run("docker", "rm", "--force", candidate)
        if renamed:
            run("docker", "rename", previous, SERVICE)
        if stopped:
            run("docker", "start", previous)
            wait_ready(previous)
        raise
    return True


def main():
    token = (Path(os.environ["CREDENTIALS_DIRECTORY"]) / "forge-token").read_text().strip()
    revision = main_revision(token)
    if revision is None:
        return
    current, = json.loads(capture("docker", "inspect", SERVICE))
    current_labels = current["Config"]["Labels"] or {}
    if current_labels.get("org.opencontainers.image.revision") == revision:
        return
    release = approved_artifact(token, revision)
    if release is None or not current["State"]["Running"]:
        return
    pipeline_id, artifact = release
    state = Path(os.environ["STATE_DIRECTORY"])
    failed = state / "failed-pipeline"
    if failed.exists() and failed.read_text().strip() == str(pipeline_id):
        return
    with drain_ci(current["Id"]) as drained:
        if not drained:
            return
    image = "forged-ci:" + revision
    build(revision, image, artifact, token)
    status = candidate_schema(image, current)
    if status != schema_status(SERVICE) or status["pending"] or status["unknown"]:
        raise RuntimeError("Schema changes require a maintenance upgrade with a database backup")
    with container_lock(state) as locked:
        if not locked:
            return
        if capture("docker", "inspect", "--format", "{{.Id}}", SERVICE) != current["Id"]:
            raise RuntimeError("The live Forge container changed while building")
        if main_revision(token) != revision or approved_artifact(token, revision) != release:
            return
        try:
            if replace(current, image, revision):
                failed.unlink(missing_ok=True)
                print(f"Forge deployed {revision} from pipeline {pipeline_id} and passed readiness.")
        except Exception:
            failed.write_text(f"{pipeline_id}\n")
            raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command")
    supervisor = commands.add_parser("supervise", help="Manage the Forge container and recover on exit or hang")
    supervisor.add_argument("container")
    supervisor.add_argument("base_url")
    options = parser.parse_args()
    if options.command == "supervise":
        supervise(Path(os.environ["STATE_DIRECTORY"]), Path(os.environ["RUNTIME_DIRECTORY"]),
                  options.container, options.base_url)
    else:
        main()
