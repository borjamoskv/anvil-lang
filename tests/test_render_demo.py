"""Offline checks for the on-demand Render demo smoke test."""

import io
import json
import ssl
import sys
import unittest
import urllib.error
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts import check_render_demo as demo


class Reply(io.BytesIO):
    def __init__(self, status: int, body: str) -> None:
        super().__init__(body.encode())
        self.status = status


class RenderDemoTests(unittest.TestCase):
    def setUp(self) -> None:
        self.rows = [
            {"service": {
                "id": name, "name": name, "type": "web_service",
                "suspended": "not_suspended", "autoDeployTrigger": "off",
                "serviceDetails": {
                    "plan": "free", "numInstances": 1, "healthCheckPath": "/health",
                    "url": f"https://{name}.onrender.com",
                },
            }} for name in ("compiler", "market")
        ]
        self.deploy = {"status": "live", "commit": {"id": "a" * 40}}
        self.market = {"deploy": {"status": "live", "commit": {"id": "a" * 40}}}
        self.config = {"mode": "unavailable", "amount_cents": None, "currency": None, "livemode": False}
        self.responses = {
            "https://compiler.onrender.com/health": json.dumps({
                "status": "online", "engine": "Anvil+Z3 Formal Verification", "version": "0.7.0",
            }),
            "https://market.onrender.com/health": "Proof Market API is active (C5-REAL)",
            "https://compiler.onrender.com/": '<input id="exergy-key">',
            "https://market.onrender.com/": '<button id="verifyBtn" disabled>',
        }

    def run_check(self) -> dict:
        self.responses["https://market.onrender.com/v1/config"] = json.dumps(self.config)
        with patch.object(demo.subprocess, "check_output", side_effect=[
            json.dumps(self.rows), json.dumps([self.deploy]), json.dumps([self.market]),
        ]), patch.object(demo, "get", side_effect=lambda url, **kw: self.responses[url]):
            return demo.check("compiler", "market")

    def test_free_pair_reports_only_public_fields(self) -> None:
        self.rows[0]["service"]["unrelated"] = "private field"
        report = self.run_check()
        self.assertEqual(report["plan"], "free")
        self.assertEqual(report["revision"], "a" * 40)
        self.assertEqual(report["checkout"], self.config)
        self.assertNotIn("private field", json.dumps(report))

    def test_paid_plans_disks_and_replicas_stop_the_check(self) -> None:
        details = self.rows[0]["service"]["serviceDetails"]
        for field, value in [("plan", "starter"), ("disk", {"sizeGB": 1}), ("numInstances", 2)]:
            with self.subTest(field=field), patch.dict(details, {field: value}):
                with self.assertRaisesRegex(ValueError, "free instance"):
                    self.run_check()

    def test_mixed_deployments_are_reported(self) -> None:
        self.deploy["commit"]["id"] = "b" * 40
        with self.assertRaisesRegex(ValueError, "different Git revisions"):
            self.run_check()

    def test_suspended_or_automatically_deploying_services_fail(self) -> None:
        for field, value in [("suspended", "suspended"), ("autoDeployTrigger", "commit")]:
            with self.subTest(field=field), patch.dict(self.rows[1]["service"], {field: value}):
                with self.assertRaises(ValueError):
                    self.run_check()

    def test_incomplete_deploy_is_not_reported_as_live(self) -> None:
        self.deploy["status"] = "build_in_progress"
        with self.assertRaisesRegex(ValueError, "not live"):
            self.run_check()

    def test_cli_must_supply_a_render_https_url(self) -> None:
        self.rows[0]["service"]["serviceDetails"]["url"] = "https://example.invalid"
        with self.assertRaisesRegex(ValueError, "Render HTTPS"):
            self.run_check()

    def test_checkout_must_be_unavailable_and_unpriced(self) -> None:
        for field, value in [("mode", "mock"), ("mode", "stripe"), ("livemode", True),
                             ("amount_cents", 100), ("currency", "eur")]:
            with self.subTest(field=field, value=value), patch.dict(self.config, {field: value}):
                with self.assertRaisesRegex(ValueError, "checkout disabled"):
                    self.run_check()

    def test_wrong_portal_and_offline_engine_are_detected(self) -> None:
        for url in self.responses:
            with self.subTest(url=url), patch.dict(self.responses, {url: "{}"}):
                with self.assertRaises(ValueError):
                    self.run_check()

    def test_health_accepts_the_app_only_after_the_loading_page(self) -> None:
        with patch.object(demo.urllib.request, "build_opener") as client, patch.object(demo.time, "sleep") as sleep:
            client.return_value.open.side_effect = [
                ConnectionResetError(), urllib.error.URLError(TimeoutError()),
                Reply(503, "starting"), Reply(200, "<html>waiting</html>"), Reply(200, "ready"),
            ]
            self.assertEqual(demo.get("https://example.invalid/health", waking=True), "ready")
            self.assertEqual(sleep.call_count, 4)

    def test_wake_timeout_is_bounded(self) -> None:
        with patch.object(demo.urllib.request, "build_opener") as client, patch.object(
            demo.time, "monotonic", side_effect=[0, 0, 89]
        ):
            client.return_value.open.return_value = Reply(503, "waiting")
            with self.assertRaises(TimeoutError):
                demo.get("https://example.invalid/health", waking=True)

    def test_tls_errors_do_not_retry(self) -> None:
        with patch.object(demo.urllib.request, "build_opener") as client:
            client.return_value.open.side_effect = urllib.error.URLError(ssl.SSLError())
            with self.assertRaises(urllib.error.URLError):
                demo.get("https://example.invalid/health", waking=True)
            client.return_value.open.assert_called_once()

    def test_quota_errors_redirects_and_unavailable_config_do_not_retry(self) -> None:
        for status, waking in [(429, True), (302, True), (503, False)]:
            with self.subTest(status=status), patch.object(demo.urllib.request, "build_opener") as client:
                client.return_value.open.return_value = Reply(status, "")
                with self.assertRaisesRegex(ValueError, str(status)):
                    demo.get("https://example.invalid/test", waking=waking)
                client.return_value.open.assert_called_once()

    def test_http_client_never_follows_a_redirect(self) -> None:
        with patch.object(demo.urllib.request.HTTPSHandler, "https_open", return_value=Reply(302, "")) as request:
            with self.assertRaisesRegex(ValueError, "HTTP 302"):
                demo.get("https://example.invalid/health", waking=True)
            request.assert_called_once()


if __name__ == "__main__":
    unittest.main()
