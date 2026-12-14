import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "update_ci_host", Path(__file__).parents[1] / "update-ci-host.py",
)
updater = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(updater)


class SupervisorTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        directory = Path(temporary.name)
        self.state = directory / "state"
        self.runtime = directory / "runtime"
        self.state.mkdir()
        self.runtime.mkdir()
        self.container = {
            "Running": True,
            "Paused": False,
            "Restarting": False,
            "StartedAt": "2020-01-01T00:00:00Z",
            "RestartPolicy": "no",
        }

    def supervise(self):
        updater.supervise_once(self.state, self.runtime, "forged", "http://127.0.0.1:18080")

    def test_starts_exited_container_once_and_shares_the_recovery_budget(self):
        self.container["Running"] = False
        with (
            patch.object(updater, "watched_container", return_value=("container", self.container)),
            patch.object(updater, "livez", return_value=False) as probe,
            patch.object(updater, "run") as run,
        ):
            self.supervise()
            self.supervise()
            probe.assert_not_called()
            run.assert_called_once_with("docker", "start", "container", timeout=20)
            self.container["Running"] = True
            for _ in range(3):
                self.supervise()
            run.assert_called_once()

    def test_restarts_only_after_consecutive_liveness_failures_and_limits_retries(self):
        with (
            patch.object(updater, "watched_container", return_value=("container", self.container)),
            patch.object(updater, "livez", side_effect=[False, True, False, False, False] + [False] * 3),
            patch.object(updater, "run") as run,
        ):
            for _ in range(4):
                self.supervise()
            run.assert_not_called()
            self.supervise()
            run.assert_called_once_with("docker", "restart", "--timeout", "10", "container", timeout=20)
            for _ in range(3):
                self.supervise()
            run.assert_called_once()

    def test_does_not_probe_while_swapping_or_restart_a_paused_container(self):
        with (
            patch.object(updater, "watched_container", return_value=("container", self.container)) as inspect,
            patch.object(updater, "livez") as probe,
            patch.object(updater, "run") as run,
        ):
            with updater.container_lock(self.state) as locked:
                self.assertTrue(locked)
                self.supervise()
            inspect.assert_not_called()

            self.container["Paused"] = True
            self.supervise()
            probe.assert_not_called()
            run.assert_not_called()

    def test_recheck_skips_a_container_replaced_after_the_probe(self):
        old = ("old-container", self.container)
        new = ("new-container", self.container)
        with (
            patch.object(updater, "watched_container", side_effect=[old, old, old, new]),
            patch.object(updater, "livez", return_value=False),
            patch.object(updater, "run") as run,
        ):
            for _ in range(3):
                self.supervise()
            run.assert_not_called()

    def test_failed_readiness_restores_previous_service_before_retry(self):
        current = {"Id": "current"}
        with (
            patch.object(updater, "create_candidate", return_value="new"),
            patch.object(updater, "drain_ci") as drain,
            patch.object(updater, "run") as run,
            patch.object(updater, "wait_ready", side_effect=[RuntimeError("unready"), None]) as ready,
        ):
            drain.return_value.__enter__.return_value = True
            with self.assertRaisesRegex(RuntimeError, "unready"):
                updater.replace(current, "image", "revision", self.state / "web")
            self.assertEqual([call.args for call in ready.call_args_list], [("new",), ("current",)])
            self.assertEqual([call.args for call in run.call_args_list[-3:]], [
                ("docker", "rm", "--force", "new"),
                ("docker", "rename", "current", updater.SERVICE),
                ("docker", "start", "current"),
            ])

    def test_web_switch_preserves_only_the_last_builds_lazy_chunks(self):
        web = self.state / "web"
        for release in ("first", "second", "third"):
            site = web / release
            (site / "assets").mkdir(parents=True)
            (site / "assets" / f"{release}.js").write_text(release)
            updater.retain_web_assets(web / "current", site)
            updater.switch_web(web, release)
        self.assertEqual({file.name for file in (web / "current/assets").iterdir()},
                         {"second.js", "third.js"})
        updater.switch_web(web, "second")
        self.assertEqual((web / "current/assets/first.js").read_text(), "first")

    def test_failed_joint_release_restores_web_before_restarting_server(self):
        web = self.state / "web"
        web.mkdir()
        updater.switch_web(web, "previous")
        with self.assertRaisesRegex(RuntimeError, "unready"):
            with updater.activate_web(web, (42, "candidate")):
                self.assertEqual((web / "current").readlink(), Path("candidate"))
                raise RuntimeError("unready")
        self.assertEqual((web / "current").readlink(), Path("previous"))
        self.assertEqual((self.state / "failed-web-pipeline").read_text().strip(), "42")

    def test_recently_started_container_gets_a_grace_period(self):
        self.container["StartedAt"] = updater.datetime.now(updater.timezone.utc).isoformat()
        with (
            patch.object(updater, "watched_container", return_value=("container", self.container)),
            patch.object(updater, "livez") as probe,
        ):
            self.supervise()
            probe.assert_not_called()
