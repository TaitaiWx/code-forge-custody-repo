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
WEB_WORKFLOW = ".forge/workflows/web.yaml"
WEB_MOUNT = "/srv/forged-web"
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


def latest_pushes(token):
    runs = {}
    query = {"owner": OWNER, "repository": REPOSITORY, "limit": 10}
    while len(runs) < 2:
        page = api("/api/pipelines?" + urlencode(query), token)
        for run in page["items"]:
            if (run["workflow"] in (WORKFLOW, WEB_WORKFLOW) and run["ref"] == "main"
                    and run["trigger"] == "push"):
                runs.setdefault(run["workflow"], run)
        if not page["next"]:
            break
        query.update(before=page["next"], limit=100)
    return runs


def build_inputs(token, revision, workflow):
    def tree(directory):
        return {entry["Name"]: entry["Hash"] for entry in api(
            f"{REPO_API}/tree/{revision}/{directory}", token)}
    directory, filename = workflow.rsplit("/", 1)
    source = tree(directory)[filename]
    if workflow == WEB_WORKFLOW:
        files = tree("web")
        files.pop("e2e", None)
        return source, files
    backend = tree("backend")
    backend.pop("tests", None)
    resources = tree("resources")
    return source, backend, resources["api"], resources["systemd"]


def approved_artifact(token, head, latest):
    if latest is None or latest["status"] != "success":
        return None
    workflow, revision = latest["workflow"], latest["commit_sha"]
    if not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", revision):
        raise RuntimeError("Invalid deployment revision")
    if revision != head and build_inputs(token, head, workflow) != build_inputs(token, revision, workflow):
        return None
    web = workflow == WEB_WORKFLOW
    required = ("web",) if web else ("binaries", "verify")
    artifact = "forge-web" if web else ARTIFACT
    pipeline_id = latest["id"]
    detail = api(f"{REPO_API}/pipelines/{pipeline_id}", token)
    jobs = {job["name"]: job for job in detail["jobs"]}
    if detail["pipeline"] != {key: latest[key] for key in detail["pipeline"]} or any(
        jobs.get(name, {}).get("status") != "success" for name in required
    ):
        return None

    artifacts = [item for item in api(f"{REPO_API}/pipelines/{pipeline_id}/artifacts", token)
                 if item["name"] == artifact and item["job_id"] == jobs[required[0]]["id"]]
    if len(artifacts) != 1:
        raise RuntimeError("Expected one verified Forge deployment artifact")
    return pipeline_id, artifacts[0]


def unpack_artifact(archive, directory, revision, *, web=False):
    expected = {"COMMIT", "SHA256SUMS"}
    if not web:
        expected.update(BINARIES)
    found = set()
    total = 0
    with tarfile.open(archive, mode="r|gz") as bundle:
        for count, entry in enumerate(bundle, 1):
            if count > 10000:
                raise RuntimeError("Too many artifact entries")
            name = entry.name.removeprefix("./")
            site = web and re.fullmatch(r"site(?:/[A-Za-z0-9_][A-Za-z0-9._-]*)+", name)
            if entry.isdir() and (name in ("", ".") or (web and name == "site") or site):
                continue
            total += entry.size
            if (not (name in expected or site) or name in found or not entry.isfile()
                    or entry.size < 0 or (not site and entry.size == 0) or total > MAX_ARTIFACT_SIZE
                    or (name == "COMMIT" and entry.size > 1024)
                    or (name == "SHA256SUMS" and entry.size > 2 << 20)
                    or (name == "site/index.html" and entry.size >= 2 << 20)):
                raise RuntimeError("Invalid Forge deployment archive")
            output = directory / name
            output.parent.mkdir(parents=True, exist_ok=True)
            with bundle.extractfile(entry) as source, output.open("xb") as target:
                shutil.copyfileobj(source, target)
            found.add(name)
    if not expected <= found or (directory / "COMMIT").read_text().strip() != revision:
        raise RuntimeError("The artifact does not match the approved Forge revision")

    pending = found - {"SHA256SUMS"}
    if web:
        pending.remove("COMMIT")
    for line in (directory / "SHA256SUMS").read_text().splitlines():
        digest, _, name = line.partition("  ")
        if name not in pending or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise RuntimeError("Invalid Forge artifact checksum manifest")
        pending.remove(name)
        with (directory / name).open("rb") as payload:
            if hashlib.file_digest(payload, "sha256").hexdigest() != digest:
                raise RuntimeError(f"Forge artifact checksum mismatch: {name}")
        if name in BINARIES:
            (directory / name).chmod(0o755)
    if pending:
        raise RuntimeError("Incomplete Forge artifact checksum manifest")
    if web:
        site = directory / "site"
        for name in ("index.html", "api-docs/init.js", "api-docs/swagger-ui-bundle.js", "api-docs/swagger-ui.css"):
            if not (site / name).is_file() or not (site / name).stat().st_size:
                raise RuntimeError(f"Missing Web asset: {name}")
        assets = re.findall(r'(?:src|href)="/(assets/[^"]+)"', (site / "index.html").read_text())
        if not any(name.endswith(".js") for name in assets) or any("site/" + name not in found for name in assets):
            raise RuntimeError("Web entry point references missing assets")
        for path in [site, *site.rglob("*")]:
            path.chmod(0o755 if path.is_dir() else 0o644)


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


def download(work, artifact, token):
    size = artifact["size"]
    if not 0 < size <= MAX_ARTIFACT_SIZE:
        raise RuntimeError("Invalid Forge artifact download size")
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
    return archive


def build(revision, image, artifact, token):
    run("docker", "image", "inspect", RUNTIME_IMAGE, stdout=subprocess.DEVNULL)
    with tempfile.TemporaryDirectory() as work:
        context = Path(work) / "image"
        context.mkdir()
        archive = download(work, artifact, token)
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


def create_candidate(current, candidate, image, web):
    host = current["HostConfig"]
    network = SERVICE + "-net"
    volume = SERVICE + "-data:/data"
    mount = f"{web}:{WEB_MOUNT}:ro"
    ports = {"2222/tcp": SSH_PORT, "8080/tcp": HTTP_PORT}
    if (current["Name"] != "/" + SERVICE or host["NetworkMode"] != network
            or sorted(host["Binds"] or []) not in ([volume], sorted([volume, mount]))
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
    env["FORGED_WEB_DIR"] = WEB_MOUNT + "/current"
    options = [part for key in env for part in ("--env", key)]
    return capture(
        "docker", "create", "--name", candidate, "--restart", "no",
        "--network", network, *publish,
        "--volume", volume, "--volume", mount, *options, image, "serve",
        env={**os.environ, **env},
    )


def replace(current, image, revision, web, web_release=None):
    previous = current["Id"]
    previous_name = SERVICE + "-previous-" + previous[:12]
    candidate = create_candidate(current, SERVICE + "-candidate-" + revision[:12], image, web)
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
        with activate_web(web, web_release):
            run("docker", "start", candidate)
            wait_ready(candidate)
            check_web(web)
    except BaseException:
        run("docker", "rm", "--force", candidate)
        if renamed:
            run("docker", "rename", previous, SERVICE)
        if stopped:
            run("docker", "start", previous)
            wait_ready(previous)
        raise
    return True


def check_web(web):
    with open_request("/") as response:
        if response.read(2 << 20) != (web / "current/index.html").read_bytes():
            raise RuntimeError("Forge did not serve the expected Web release")


def switch_web(web, target):
    link = web / "next"
    link.unlink(missing_ok=True)
    link.symlink_to(target)
    link.replace(web / "current")


def retain_web_assets(current, site):
    # Pages opened before the switch may still lazy-load chunks from the last build.
    assets = site / "assets"
    names = sorted(path.name for path in assets.iterdir() if path.is_file())
    (site / ".assets").write_text("\n".join(names))
    old = current / "assets"
    if not old.is_dir():
        return
    manifest = current / ".assets"
    previous = set(manifest.read_text().splitlines()) if manifest.exists() else None
    for path in old.iterdir():
        if previous is not None and path.name not in previous:
            continue
        target = assets / path.name
        if not path.is_symlink() and path.is_file() and not target.exists():
            try:
                target.hardlink_to(path)
            except PermissionError:
                shutil.copyfile(path, target)
                target.chmod(0o644)


def stage_web(web, token, head, latest):
    failed = web.parent / "failed-web-pipeline"
    if failed.exists() and failed.read_text().strip() == str(latest["id"]):
        return None
    release = approved_artifact(token, head, latest)
    if release is None:
        return None
    pipeline_id, artifact = release
    revision = latest["commit_sha"]
    web.mkdir(exist_ok=True)
    web.chmod(0o755)
    with tempfile.TemporaryDirectory(dir=web) as work:
        unpack_artifact(download(work, artifact, token), Path(work), revision, web=True)
        site = Path(work) / "site"
        retain_web_assets(web / "current", site)
        destination = web / revision
        if destination.exists():
            if (web / "current").exists() and destination.samefile(web / "current"):
                return None
            shutil.rmtree(destination)
        site.rename(destination)
    return pipeline_id, revision


@contextmanager
def activate_web(web, release):
    if release is None:
        yield
        return
    pipeline_id, revision = release
    current = web / "current"
    previous = current.readlink() if current.is_symlink() else None
    failed = web.parent / "failed-web-pipeline"
    switch_web(web, revision)
    try:
        yield
    except BaseException:
        if previous is None:
            current.unlink()
        else:
            switch_web(web, previous)
        failed.write_text(f"{pipeline_id}\n")
        raise
    failed.unlink(missing_ok=True)
    print(f"Forge Web activated {revision} from pipeline {pipeline_id}.")
    for old in web.iterdir():
        if (re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", old.name)
                and old.name not in (revision, str(previous))):
            shutil.rmtree(old)


def main():
    token = (Path(os.environ["CREDENTIALS_DIRECTORY"]) / "forge-token").read_text().strip()
    head = main_revision(token)
    if head is None:
        return
    state = Path(os.environ["STATE_DIRECTORY"])
    web = state / "web"
    current, = json.loads(capture("docker", "inspect", SERVICE))
    if not current["State"]["Running"]:
        return
    runs = latest_pushes(token)
    latest = runs.get(WORKFLOW)
    frontend = runs.get(WEB_WORKFLOW)
    deployed = (current["Config"]["Labels"] or {}).get("org.opencontainers.image.revision")
    link = web / "current"
    if frontend and link.is_symlink() and str(link.readlink()) == frontend["commit_sha"]:
        frontend = None
    if latest and latest["commit_sha"] == deployed:
        latest = None
    paired = frontend and latest and frontend["commit_sha"] == latest["commit_sha"]
    if frontend and not paired and f"{web}:{WEB_MOUNT}:ro" in (current["HostConfig"]["Binds"] or []):
        with container_lock(state) as locked:
            if not locked:
                return
            staged = stage_web(web, token, head, frontend)
            if staged and main_revision(token) == head and latest_pushes(token).get(WEB_WORKFLOW) == frontend:
                with activate_web(web, staged):
                    check_web(web)
    if not latest or (not paired and not (link / "index.html").is_file()):
        return
    if paired and frontend["status"] != "success":
        return
    revision = latest["commit_sha"]
    release = approved_artifact(token, head, latest)
    if release is None:
        return
    pipeline_id, artifact = release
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
        staged = stage_web(web, token, head, frontend) if paired else None
        if paired and not staged:
            return
        if main_revision(token) != head or latest_pushes(token) != runs:
            return
        try:
            if replace(current, image, revision, web, staged):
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
