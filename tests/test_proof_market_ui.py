"""Run with python3 tests/test_proof_market_ui.py after installing Playwright and Chromium."""

from __future__ import annotations

import shutil
import unittest
from importlib.util import find_spec
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import urlsplit
from uuid import UUID

if TYPE_CHECKING:
    from playwright.sync_api import Route

PORTAL = Path(__file__).resolve().parents[1] / "services/web/index.html"
ORIGIN = "https://proof.test/"
CHECKOUT = "https://checkout.stripe.com/c/pay/cs_test_portal"
SUCCESS = ORIGIN + "?checkout=success&session_id=cs_test_portal"


@unittest.skipUnless(find_spec("playwright"), "Playwright is optional for browser tests")
class ProofMarketPortal(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        from playwright.sync_api import sync_playwright

        driver = sync_playwright().start()
        cls.addClassCleanup(driver.stop)
        chromium = driver.chromium
        installed = shutil.which("chromium")
        if not installed and not Path(chromium.executable_path).exists():
            raise unittest.SkipTest("Install Chromium with playwright install chromium")
        cls.browser = chromium.launch(executable_path=installed)
        cls.addClassCleanup(cls.browser.close)

    def setUp(self) -> None:
        self.config: dict[str, object] = dict(mode="stripe", amount_cents=500, currency="eur", livemode=False)
        self.checkout = dict(url=CHECKOUT, session_id="cs_test_portal")
        self.checkout_status = 200
        self.proof = dict(status="PROVEN_SAFE", certificate_hash="anv_cert_test")
        self.checkouts: list[dict[str, str]] = []
        self.proofs: list[dict[str, str]] = []
        self.proof_status = 200
        self.errors: list[str] = []
        self.page = self.browser.new_page()
        self.addCleanup(self.page.close)
        self.page.set_default_timeout(10000)
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.page.route("**/*", self.respond)
        self.submit = self.page.locator("#verifyBtn")

    def tearDown(self) -> None:
        self.assertEqual(self.errors, [])

    def respond(self, route: Route) -> None:
        request = route.request
        url = urlsplit(request.url)
        if request.url == CHECKOUT:
            route.fulfill(content_type="text/html", body="Hosted checkout")
        elif url.hostname != "proof.test":
            self.errors.append(request.url)
            route.abort()
        elif url.path == "/":
            route.fulfill(path=PORTAL)
        elif url.path == "/v1/config":
            route.fulfill(json=self.config)
        elif url.path == "/v1/checkout":
            self.checkouts.append(request.post_data_json)
            route.fulfill(json=self.checkout, status=self.checkout_status)
        elif url.path == "/v1/prove":
            self.proofs.append(request.post_data_json)
            route.fulfill(json=self.proof, status=self.proof_status)
        elif url.path == "/health":
            route.fulfill(body="ok")
        else:
            route.fulfill(status=404)

    def start_checkout(self) -> None:
        self.submit.click()
        self.page.wait_for_url(CHECKOUT)

    def test_paid_return_retries_the_bound_source_after_reload_without_another_checkout(self) -> None:
        self.page.goto(ORIGIN)
        self.page.wait_for_selector("#verifyBtn:enabled")
        self.assertIn("Stripe test", self.page.inner_text("#paymentHint"))
        self.assertIn("EUR 5.00", self.page.inner_text("#price").replace("\xa0", " "))
        self.page.fill("#sourceCode", "fn exact_source() {}")
        self.page.fill("#clientId", "client-123")
        self.start_checkout()
        self.proof_status = 409
        self.proof = dict(status="PAYMENT_PENDING")
        self.page.goto(SUCCESS)
        self.page.get_by_role("button", name="Retry verification").wait_for()
        self.assertEqual(self.page.url, ORIGIN)
        self.assertFalse(self.page.locator("#sourceCode").is_editable())
        self.proof_status = 200
        self.proof = dict(status="PROVEN_SAFE", certificate_hash="anv_cert_result")
        self.page.reload()
        self.page.get_by_text("anv_cert_result").wait_for()
        self.assertEqual(len(self.checkouts), 1)
        self.assertEqual(self.proofs, [dict(
            client_id="client-123", source_code="fn exact_source() {}",
            payment_mode="stripe", stripe_session_id="cs_test_portal",
        )] * 2)
        self.assertEqual(self.page.evaluate("sessionStorage.length"), 0)
        self.assertEqual(self.page.evaluate("localStorage.length"), 0)
        self.start_checkout()
        self.assertNotEqual(self.checkouts[0]["request_id"], self.checkouts[1]["request_id"])

    def test_cancel_reuses_the_request_until_the_source_changes(self) -> None:
        self.page.goto(ORIGIN)
        self.start_checkout()
        self.page.goto(ORIGIN + "?checkout=cancel")
        self.page.get_by_role("button", name="Resume checkout").wait_for()
        self.assertEqual(self.page.url, ORIGIN)
        self.assertEqual(self.proofs, [])
        self.proof_status = 402
        self.proof = dict(status="PAYMENT_REJECTED")
        self.page.click("#checkPayment")
        self.page.get_by_text("PAYMENT_REJECTED").wait_for()
        self.page.get_by_role("button", name="Resume checkout").wait_for()
        self.start_checkout()
        self.page.goto(ORIGIN + "?checkout=cancel")
        self.page.get_by_role("button", name="Resume checkout").wait_for()
        self.page.locator('[data-example="unsafe"]').click()
        self.start_checkout()
        self.assertEqual(self.checkouts[0], self.checkouts[1])
        self.assertEqual(UUID(self.checkouts[0]["request_id"]).version, 4)
        self.assertNotEqual(self.checkouts[0]["request_id"], self.checkouts[2]["request_id"])
        self.assertEqual(len(self.proofs), 1)

    def test_unmatched_return_does_not_run_a_proof_or_create_another_checkout(self) -> None:
        self.page.goto(ORIGIN)
        self.start_checkout()
        self.page.goto(SUCCESS + "_other")
        self.page.get_by_text("This return link", exact=False).wait_for()
        self.assertEqual(self.page.url, ORIGIN)
        self.assertEqual(len(self.checkouts), 1)
        self.assertEqual(self.proofs, [])
        self.page.click("#checkPayment")
        self.page.get_by_text("anv_cert_test").wait_for()
        self.assertEqual(self.proofs[0]["stripe_session_id"], "cs_test_portal")

    def test_checkout_retry_reuses_request_and_counterexample_consumes_the_attempt(self) -> None:
        self.page.goto(ORIGIN)
        self.checkout_status = 502
        self.submit.click()
        self.page.get_by_text("CHECKOUT_ERROR").wait_for()
        self.checkout_status = 200
        self.page.reload()
        self.start_checkout()
        self.assertEqual(self.checkouts[0], self.checkouts[1])
        self.proof = dict(status="VULNERABILITY_DETECTED", z3_output="Counterexample found")
        self.page.goto(SUCCESS)
        self.page.get_by_text("Counterexample found").wait_for()
        self.assertFalse(self.page.locator("#hashRow").is_visible())
        self.assertEqual(self.page.evaluate("sessionStorage.length"), 0)
        self.page.reload()
        self.page.wait_for_selector("#verifyBtn:enabled")
        self.assertEqual(len(self.checkouts), 2)
        self.assertEqual(len(self.proofs), 1)

    def test_live_price_and_rejection_warning_fit_mobile_and_only_stripe_can_open(self) -> None:
        self.config.update(livemode=True, currency="gbp", amount_cents=375)
        self.checkout.update(url="https://invalid.test/", session_id="cs_live_test")
        self.page.set_viewport_size({"width": 360, "height": 810})
        self.page.goto(ORIGIN)
        self.page.wait_for_selector("#verifyBtn:enabled")
        hint = self.page.inner_text("#paymentHint").replace("\xa0", " ")
        self.assertIn("Stripe live", hint)
        self.assertIn("GBP 3.75", hint)
        self.assertIn("even if the proof fails", hint)
        self.assertTrue(self.page.evaluate("document.documentElement.scrollWidth <= innerWidth"))
        self.submit.click()
        self.page.get_by_text("CHECKOUT_ERROR").wait_for()
        self.assertEqual(self.page.url, ORIGIN)
        self.page.once("dialog", lambda dialog: dialog.accept())
        self.page.click("#discard")
        self.assertEqual(self.page.evaluate("sessionStorage.length"), 0)

    def test_local_demo_runs_without_checkout_and_unavailable_config_blocks_payment(self) -> None:
        self.config = dict(mode="mock")
        self.page.goto(ORIGIN)
        self.submit.click()
        self.page.get_by_text("anv_cert_test").wait_for()
        self.assertEqual(self.proofs[0]["payment_mode"], "mock")
        self.assertEqual(self.checkouts, [])
        self.config = dict(mode="unavailable")
        self.page.reload()
        self.page.get_by_text("Checkout unavailable").wait_for()
        self.assertTrue(self.submit.is_disabled())


if __name__ == "__main__":
    unittest.main()
