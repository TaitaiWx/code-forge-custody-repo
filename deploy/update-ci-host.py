#!/usr/bin/env python3
"""Deploy the GitHub CI-approved revision to the internal Forge Docker host."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.error import URLError
from urllib.request import ProxyHandler, build_opener


REPOSITORY = "git@ssh.github.com:TaitaiWx/code-forge-custody-repo.git"
TAG = "refs/tags/ci-ready"
STATE = Path.home() / ".local/share/forged-ci-update"
GIT_DIR = STATE / "source.git"
SERVICE = "forged"
BASE_URL = "http://127.0.0.1:18080"
CLIENT = build_opener(ProxyHandler({}))


def run(*args, stdout=None, env=None):
    return subprocess.run(args, check=True, text=True, stdout=stdout, env=env).stdout


def capture(*args, env=None):
    return run(*args, stdout=subprocess.PIPE, env=env).strip()


def git(*args):
    return capture("git", "--git-dir", str(GIT_DIR), *args)


def approved_revision():
    if not GIT_DIR.exists():
        git("init", "--bare")
    records = git("ls-remote", "--refs", REPOSITORY, TAG)
    if not records:
        print("Waiting for the first CI-approved revision.")
        return None
    git("fetch", "--no-tags", REPOSITORY, "refs/heads/main:refs/remotes/origin/main",
        TAG + ":refs/forged/ci-ready")
    revision = git("rev-parse", "refs/forged/ci-ready^{commit}")
    git("merge-base", "--is-ancestor", revision, "refs/remotes/origin/main")
    return revision


def request(path, timeout=4):
    with CLIENT.open(BASE_URL + path, timeout=timeout) as response:
        return response.read().decode()


def idle():
    for line in request("/metrics").splitlines():
        if line.startswith("forged_ci_active_jobs "):
            return float(line.split()[1]) == 0
    raise RuntimeError("Forge did not report its active CI job count")


def wait_ready():
    for _ in range(45):
        try:
            if json.loads(request("/readyz", timeout=1))["status"] == "ready":
                return
        except (URLError, TimeoutError, OSError):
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


def build(revision, image):
    build_args = ["--build-arg", f"VERSION={revision}", "--build-arg", "CARGO_BUILD_JOBS=4"]
    registry_base = os.environ.get("FORGED_CI_RUST_REGISTRY_BASE")
    if registry_base:
        build_args += ["--build-arg", f"RUST_REGISTRY_BASE={registry_base}"]
    with tempfile.TemporaryFile() as archive:
        run("git", "--git-dir", str(GIT_DIR), "archive", revision, stdout=archive)
        archive.seek(0)
        subprocess.run(
            ["docker", "build", "--target", "rust-runtime", "--tag", image,
             "--label", f"org.opencontainers.image.revision={revision}",
             *build_args, "-"],
            stdin=archive, check=True, env={**os.environ, "DOCKER_BUILDKIT": "0"},
        )
    run("docker", "run", "--rm", "--network", "none", image, "self-test")


def create_candidate(current, candidate, image):
    host = current["HostConfig"]
    expected = {"2222/tcp": [{"HostIp": "", "HostPort": "12222"}],
                "8080/tcp": [{"HostIp": "", "HostPort": "18080"}]}
    if (host["NetworkMode"] != "forged-net" or host["Binds"] != ["forged-data:/data"]
            or host["PortBindings"] != expected or current["Config"]["User"] != "forged"
            or host["RestartPolicy"]["Name"] != "unless-stopped"):
        raise RuntimeError("The live container's network, ports or storage settings have changed")
    env = container_environment(current)
    options = [part for key in env for part in ("--env", key)]
    return capture(
        "docker", "create", "--name", candidate, "--restart", "unless-stopped",
        "--network", "forged-net", "--publish", "18080:8080", "--publish", "12222:2222",
        "--volume", "forged-data:/data", *options, image, "serve",
        env={**os.environ, **env},
    )


def replace(current, image, revision):
    previous = current["Id"]
    previous_name = "forged-previous-" + previous[:12]
    candidate = create_candidate(current, "forged-candidate-" + revision[:12], image)
    renamed = False
    stopped = False
    try:
        if not idle():
            print("Forge has active CI jobs. Retrying at the next interval.")
            run("docker", "rm", candidate)
            return False
        run("docker", "stop", "--time", "30", previous)
        stopped = True
        run("docker", "rename", previous, previous_name)
        renamed = True
        run("docker", "rename", candidate, SERVICE)
        run("docker", "start", candidate)
        wait_ready()
    except BaseException:
        run("docker", "rm", "--force", candidate)
        if renamed:
            run("docker", "rename", previous, SERVICE)
        if stopped:
            run("docker", "start", previous)
            wait_ready()
        raise
    return True


def main():
    revision = approved_revision()
    if revision is None:
        return
    current, = json.loads(capture("docker", "inspect", SERVICE))
    current_labels = current["Config"]["Labels"] or {}
    if current_labels.get("org.opencontainers.image.revision") == revision:
        print(f"Forge is already running {revision}.")
        return
    if not current["State"]["Running"] or not idle():
        print("Forge is stopped or has active CI jobs. Retrying at the next interval.")
        return
    image = "forged-ci:" + revision
    build(revision, image)
    status = candidate_schema(image, current)
    if status != schema_status(SERVICE) or status["pending"] or status["unknown"]:
        raise RuntimeError("Schema changes require a maintenance upgrade with a database backup")
    if capture("docker", "inspect", "--format", "{{.Id}}", SERVICE) != current["Id"]:
        raise RuntimeError("The live Forge container changed while building")
    if replace(current, image, revision):
        print(f"Forge deployed {revision} and passed its readiness check.")


if __name__ == "__main__":
    main()
