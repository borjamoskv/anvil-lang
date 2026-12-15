#!/usr/bin/env python3
"""Check one pair of free ANVIL demos on demand without keys or purchases."""

import argparse
import json
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from http.client import HTTPResponse, IncompleteRead


class DirectResponse(urllib.request.HTTPErrorProcessor):
    """Require the selected service itself to respond, including during wake-up."""

    def http_response(self, request: urllib.request.Request, response: HTTPResponse) -> HTTPResponse:
        return response

    https_response = http_response


def render(*args: str) -> list[dict]:
    raw = subprocess.check_output(["render", *args, "--output", "json"], timeout=30)
    return json.loads(raw)


def service(rows: list[dict], name: str) -> tuple[str, str]:
    services = (row.get("service", row) for row in rows)
    matches = [item for item in services if item.get("name") == name]
    if len(matches) != 1:
        raise ValueError(f"{name}: expected one service in the active Render workspace")
    item = matches[0]
    details = item["serviceDetails"]
    if item["type"] != "web_service" or item["suspended"] != "not_suspended":
        raise ValueError(f"{name}: expected an active web service")
    if details["plan"] != "free" or details.get("disk") is not None or details["numInstances"] != 1:
        raise ValueError(f"{name}: expected one free instance without a disk")
    if item["autoDeployTrigger"] != "off" or details["healthCheckPath"] != "/health":
        raise ValueError(f"{name}: expected automatic deploys off and /health configured")
    url = details["url"]
    if not re.fullmatch(r"https://[a-z0-9-]+\.onrender\.com", url):
        raise ValueError(f"{name}: expected a Render HTTPS URL")
    deploys = render("deploys", "list", item["id"])
    if not deploys:
        raise ValueError(f"{name}: no deployments")
    latest = deploys[0].get("deploy", deploys[0])
    if latest["status"] != "live":
        raise ValueError(f"{name}: latest deployment is not live")
    revision = latest["commit"]["id"]
    if not re.fullmatch(r"[a-f0-9]{40}", revision):
        raise ValueError(f"{name}: missing Git revision")
    return url, revision


def get(url: str, *, waking: bool = False) -> str:
    client = urllib.request.build_opener(DirectResponse())
    request = urllib.request.Request(url, headers={"Cache-Control": "no-cache"})
    deadline = time.monotonic() + (90 if waking else 15)
    while True:
        try:
            timeout = min(20, max(1, deadline - time.monotonic()))
            with client.open(request, timeout=timeout) as response:
                status = response.status
                body = response.read(512 * 1024).decode("utf-8")
        except (urllib.error.URLError, ConnectionError, TimeoutError, IncompleteRead) as error:
            cause = error.reason if isinstance(error, urllib.error.URLError) else error
            if not waking or not isinstance(cause, (ConnectionError, TimeoutError, IncompleteRead)):
                raise
        else:
            loading = status == 200 and waking and body.lstrip().startswith("<")
            if status == 200 and not loading:
                return body
            if not waking or (status not in (502, 503, 504) and not loading):
                raise ValueError(f"{url}: unexpected HTTP {status}")
        if time.monotonic() + 5 >= deadline:
            raise TimeoutError(f"{url}: service did not wake within 90 seconds")
        time.sleep(5)


def check(saas: str, market: str) -> dict:
    if saas == market:
        raise ValueError("Provide two distinct service names")
    rows = render("services")
    compiler, revision = service(rows, saas)
    oracle, market_revision = service(rows, market)
    if revision != market_revision:
        raise ValueError("Compiler and market deployments have different Git revisions")

    # Wake both services together. Only the initial health requests can retry.
    start = time.monotonic()
    with ThreadPoolExecutor(max_workers=2) as pool:
        a = pool.submit(get, compiler + "/health", waking=True)
        b = pool.submit(get, oracle + "/health", waking=True)
        engine = json.loads(a.result())
        if engine.get("status") != "online" or engine.get("engine") != "Anvil+Z3 Formal Verification":
            raise ValueError("Unexpected compiler health response")
        if not b.result().startswith("Proof Market API is active"):
            raise ValueError("Unexpected market health response")
    elapsed = round(time.monotonic() - start, 2)

    config = json.loads(get(oracle + "/v1/config"))
    expected = {"mode": "unavailable", "livemode": False, "amount_cents": None, "currency": None}
    if config != expected or config["livemode"] is not False:
        raise ValueError("Expected checkout disabled with no price or currency")
    if 'id="exergy-key"' not in get(compiler + "/"):
        raise ValueError("Missing SaaS key form")
    if 'id="verifyBtn"' not in get(oracle + "/"):
        raise ValueError("Missing Proof Market form")
    return {
        "checked_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "revision": revision, "compiler": compiler, "market": oracle,
        "plan": "free", "instances_per_service": 1, "disks": 0, "auto_deploy": False,
        "health_seconds": elapsed, "version": engine["version"], "checkout": config,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("saas", help="Render service name of the compiler")
    parser.add_argument("market", help="Render service name of Proof Market")
    args = parser.parse_args()
    try:
        print(json.dumps(check(args.saas, args.market), indent=2))
    except (OSError, ValueError, KeyError, IncompleteRead, subprocess.SubprocessError) as error:
        sys.exit(f"Demo check failed: {error}")
