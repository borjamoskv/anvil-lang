# Anvil Proof Market — SaaS Guide

The Anvil Proof Market is an HTTP API that accepts Anvil source code, verifies it with Z3, and issues cryptographic certificates for proven code.

## Quick Start

```bash
# Start the server
# On first startup SQLite and the key table are created automatically.
# Save the generated key when prompted and use it for ANVIL_EXERGY_KEY.
anvil keys add --owner local-dev
anvil saas --port 3000

# In another terminal, submit code for verification
curl -X POST http://localhost:3000/v1/verify \
  -H "Content-Type: application/json" \
  -H "x-exergy-key: $ANVIL_EXERGY_KEY" \
  -d '{
    "source_code": "fn add(mut a: u64, b: u64) -> u64 where { a > 0, b > 0, a'\'' == a + b } { a += b; return a; }"
  }'
```

## Local Proof Market Page

The standalone Proof Market oracle serves the local page at `http://127.0.0.1:8000/` and posts to the real `/v1/prove` endpoint.

```bash
scripts/proof-market-local.sh
```

The script builds the local Anvil CLI, points `ANVIL_BIN` at Cargo's target directory, sets `ANVIL_CERTIFICATE_SECRET=local-dev-secret`, and enables mock payment explicitly with `ANVIL_ALLOW_MOCK_PAYMENT=1`.

Manual equivalent:

```bash
# Build the Anvil CLI used by the oracle subprocess
cargo build --bin anvil
ANVIL_BIN="$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"] + "/debug/anvil")')"

# Local demo mode: real verifier, mock payment enabled explicitly
cd services/proof-market
ANVIL_BIN="$ANVIL_BIN" \
ANVIL_CERTIFICATE_SECRET=local-dev-secret \
ANVIL_ALLOW_MOCK_PAYMENT=1 \
cargo run
```

## Proof Market and Stripe Checkout

Both [Render Blueprints](#deploy-both-services-to-render) start with checkout disabled. In this state the portal and health endpoint work, `GET /v1/config` reports `mode: "unavailable"` with no amount or currency, and `POST /v1/checkout` returns 503. Mock proof requests are rejected. There is no default price.

To test Stripe, first choose a price and currency. Configure the market service only. Keep `ANVIL_STRIPE_LIVE=0`, provide a Stripe test secret in the hosting provider's secret settings, and set the variables in the table below. Set `ANVIL_CHECKOUT_DISABLED=0` in the Blueprint only when the service is ready to accept test orders. Restart and check that the portal shows **Stripe test**, the exact price and the correct currency before submitting anything. Never set `ANVIL_ALLOW_MOCK_PAYMENT` in a hosted service.

### Purchase and redemption

1. Read `GET /v1/config` for `mode`, `livemode`, `amount_cents` and `currency`. The two-decimal currencies currently supported are EUR, USD and GBP.
2. Send JSON to `POST /v1/checkout` with `client_id`, `request_id` and `source_code`. Generate random UUIDs for the first two fields. Reuse the same request ID only for retries of that purchase. The server sets the price and return URLs, limits creation to 30 sessions per minute per process and sends a SHA-256 digest of the source to Stripe. It returns `url` and `session_id`.
3. Open the hosted Checkout URL in the same tab. After the customer returns, the portal calls `POST /v1/prove` with the original client ID, exact source and `stripe_session_id`. The server retrieves the session directly from Stripe. It checks the mode, completed payment, product, amount, currency, customer reference and source digest. A redirect alone cannot authorize a proof. Sessions created outside this flow do not include the required product and source metadata.
4. One confirmed payment buys one verification attempt, including a rejected proof. The result is recorded in SQLite before delivery. Identical retries return the saved result, even after restart. An in-progress reservation returns 409. On transient errors retry the same paid request. Expired worker reservations can be reclaimed after at least 60 seconds.

The browser keeps the pending source and payment references in session storage until a final result or explicit discard. Keep the tab open. Fulfillment is on demand. No webhook runs the proof when a buyer leaves Checkout without returning. A buyer who loses that tab needs help recovering the session and must supply the original source. Resolve outstanding sessions before changing the price or rotating the market origin. The ledger contains hashed identifiers and the final response, whose diagnostics may include source excerpts. Protect the disk and backups accordingly.

### Local tests

The existing local demo still accepts this body at `POST /v1/prove`:

```json
{
  "client_id": "local-demo",
  "payment_mode": "mock",
  "source_code": "fn add(mut a: u64, b: u64) -> u64 where { a > 0, b > 0, a' == a + b } { a += b; return a; }"
}
```

Test the payment protocol against an isolated HTTP fixture and run the real Anvil CLI. This does not contact Stripe.

```bash
cargo build --locked --bin anvil
export ANVIL_BIN="$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"] + "/debug/anvil")')"
cargo test --locked --manifest-path services/proof-market/Cargo.toml -- --include-ignored
python3 tests/test_proof_market.py
python3 tests/test_proof_market_ui.py  # Playwright and Chromium
```

## API Reference

### `GET /health`

Health check endpoint.

**Response:**
```json
{
  "status": "online",
  "engine": "Anvil+Z3 Formal Verification",
  "version": "0.6.0"
}
```

### `POST /v1/verify`

Submit Anvil source code for formal verification.

Requires a valid `x-exergy-key` header.
Requests must use `Content-Type: application/json`.

**Request:**
```json
{
  "source_code": "fn add(mut a: u64, b: u64) -> u64 where { a > 0, b > 0, a' == a + b } { a += b; return a; }"
}
```

**Success Response (VERIFIED):**
```json
{
  "status": "VERIFIED",
  "message": "Code mathematically proven. Cryptographic certificate issued.",
  "certificate_hash": "0xabcdef0123456789...",
  "timestamp": "2026-05-09T10:00:00Z"
}
```

**Failure Response (REJECTED):**
```json
{
  "status": "REJECTED",
  "message": "Verification Failed: Invariants could not be proven mathematically.",
  "certificate_hash": null,
  "timestamp": "2026-05-09T10:00:00Z"
}
```

**Error Responses:**
- Missing or invalid auth: HTTP `401`, status `"AUTHORIZATION_REQUIRED"`
- Parse errors: `"Parse Error: ..."`
- Type errors: `"Type Check Error: ..."`
- Payload too large: HTTP `413`, `"source_code exceeds the 50KB strict limit"`
- Z3 exhausted: HTTP `504`, status `"Z3_RESOURCE_EXHAUSTED"`, no certificate issued

### `GET /`

Serves the compiler portal. The independent market process serves its own Checkout page at the same path on its own host.

### `GET /metrics`

Prometheus metrics endpoint for monitoring. Requires a valid `x-exergy-key` header.

## `anvil check --json` Schema v1

The SaaS services and any custom API workers should call the CLI with `--json` when they need a stable machine-readable contract:

```bash
anvil check --json --timeout 5000 path/to/file.anv
```

The command writes one JSON object to stdout and keeps stderr quiet by default. The stable discriminator is:

```json
{
  "schema_version": "anvil.check.v1",
  "kind": "check",
  "status": "VERIFIED",
  "ok": true
}
```

### Statuses and Exit Codes

| Status | `ok` | Exit code | Meaning |
|---|---:|---:|---|
| `VERIFIED` | `true` | `0` | Every function result verified |
| `REJECTED` | `false` | `1` | Z3 found a failed proof or counterexample |
| `PARSE_ERROR` | `false` | `1` | Parser rejected the source |
| `TYPE_ERROR` | `false` | `1` | Type checker rejected the source |
| `IO_ERROR` | `false` | `1` | Input file could not be read |
| `Z3_RESOURCE_EXHAUSTED` | `false` | `1` | Solver returned unknown or exhausted resources |

### Schema Shape

Fields in schema v1 are designed to be safe for CI, API sidecars, and browser frontends:

```json
{
  "schema_version": "anvil.check.v1",
  "anvil_version": "0.6.0",
  "kind": "check",
  "status": "VERIFIED",
  "ok": true,
  "message": "All postconditions proven.",
  "error": null,
  "file": "examples/transfer.anv",
  "timeout_ms": 5000,
  "functions": 1,
  "invariants": 4,
  "all_verified": true,
  "proof_hash": "64_hex_chars_or_null",
  "duration_ms": 12.34,
  "durations": {
    "parse_ms": 1.0,
    "typecheck_ms": 2.0,
    "verification_ms": 9.0,
    "total_ms": 12.0
  },
  "summary": {
    "functions_total": 1,
    "functions_verified": 1,
    "functions_failed": 0,
    "invariants_total": 4,
    "preconditions_total": 2,
    "postconditions_total": 2,
    "type_constraints_total": 2,
    "errors_total": 0,
    "warnings_total": 0,
    "counterexamples_total": 0
  },
  "proof": {
    "hash_algorithm": "sha3-256",
    "aggregate_hash": "64_hex_chars_or_null",
    "function_hashes": [
      {
        "fn_name": "transfer",
        "status": "VERIFIED",
        "proof_hash": "64_hex_chars"
      }
    ]
  },
  "errors": [],
  "warnings": [],
  "counterexamples": [],
  "results": [
    {
      "fn_name": "transfer",
      "status": "VERIFIED",
      "verified": true,
      "invariants": 4,
      "invariants_checked": 4,
      "preconditions": 2,
      "preconditions_count": 2,
      "postconditions": 2,
      "postconditions_count": 2,
      "proof_hash": "64_hex_chars",
      "duration_ms": 9.0,
      "counterexample": null,
      "counterexamples": [],
      "warnings": []
    }
  ]
}
```

### Recommended Consumer Fields

| Consumer | Use these fields |
|---|---|
| CI | `ok`, `status`, process exit code, `summary.errors_total`, `summary.counterexamples_total`, `duration_ms` |
| API sidecar | `schema_version`, `anvil_version`, `timeout_ms`, `proof_hash`, `proof.hash_algorithm`, `errors`, `warnings` |
| Frontend | `message`, `results[].fn_name`, `results[].status`, `results[].duration_ms`, `counterexamples[].lines`, `warnings` |

Treat unknown future fields as additive. Pin behavior on `schema_version`, `status`, and `ok`, not on the human-readable `message`.

## Prometheus Metrics

The SaaS server exports the following metrics at `/metrics`:

| Metric | Type | Description |
|---|---|---|
| `anvil_verify_requests_total` | Counter | Total verification requests received |
| `anvil_verify_duration_seconds` | Histogram | Duration of verification requests |
| `anvil_verify_result` | Counter | Results by status (`verified`, `rejected`) |

### Prometheus Configuration

Add to your `prometheus.yml`. Because `/metrics` requires `x-exergy-key`, scrape it through a small internal reverse proxy that injects the header, or use your Prometheus version's custom HTTP header support.

```yaml
scrape_configs:
  - job_name: 'anvil-proof-market'
    static_configs:
      - targets: ['localhost:3000']
    metrics_path: '/metrics'
    scrape_interval: 15s
```

### Grafana Dashboard

Example PromQL queries:

```promql
# Request rate (per second)
rate(anvil_verify_requests_total[5m])

# Verification success rate
rate(anvil_verify_result{status="verified"}[5m]) /
rate(anvil_verify_requests_total[5m])

# P99 verification latency
histogram_quantile(0.99, rate(anvil_verify_duration_seconds_bucket[5m]))
```

## Structured Logging

The SaaS server uses `tracing` for structured JSON-compatible logging:

```bash
# Default (info level)
anvil saas --port 3000

# Debug level (includes per-request traces)
RUST_LOG=debug anvil saas --port 3000

# JSON output (for log aggregators)
RUST_LOG=info anvil saas --port 3000
```

## Deploy both services to Render

Both Blueprints use the same [Dockerfile](../Dockerfile). Check the Blueprint path before approving the first sync. Render defaults to the paid `render.yaml` path.

### Free demos

Select [`render.free.yaml`](../render.free.yaml) for the SaaS compiler and Proof Market demos in Frankfurt. Confirm that both services use the **Free** plan with no disks. Leave Blueprint auto-sync off. Both services disable automatic code deploys. Keep Stripe disabled.

Each service spins down after 15 minutes without inbound traffic. The next request can take about a minute. **Spin-down, restart and redeploy erase that service's SQLite data**, including any local history and key revocations. The compiler seeds an empty database from `ANVIL_BOOTSTRAP_KEY` on startup. To retire the demo key, replace it in the compiler's Render environment settings and redeploy.

The [free plan](https://render.com/docs/free) shares 750 instance hours per month across the workspace. Running both demos for an hour uses two hours. Render suspends free web services when the hours run out. Without a payment method, exhausting bandwidth also suspends services, and exhausting build minutes blocks new builds until the next month. Adding a payment method can incur bandwidth and build overage charges.

#### Check a deployed pair

Sign in with the [Render CLI](https://render.com/docs/cli) and select the workspace containing the demos. Run this command from the repository root with the exact service names shown in the dashboard, including any suffixes.

```sh
python3 scripts/check_render_demo.py anvil-saas-example anvil-proof-market-example
```

The check confirms that each service has one free instance, no disk and automatic code deploys disabled. It compares the live Git revisions, reads both health endpoints and portals, and checks that the market reports checkout unavailable with no price or currency. Success prints JSON. A failed check exits with a nonzero status. Check billing and the Blueprint auto-sync setting separately in Render.

Run this on demand. HTTP requests wake sleeping services and consume free hours. The health checks run in parallel and allow up to 90 seconds for startup. No application key is required. The quick and full test suites use offline fixtures and never wake the demos.

### Paid services with persistent disks

[`render.yaml`](../render.yaml) creates **two paid web services** with separate 1 GB persistent disks in Frankfurt. Each has one 0.5 CPU, 512 MB instance and a Render-managed HTTPS hostname. Review [Render pricing](https://render.com/pricing), bandwidth, build usage and the workspace plan before applying.

1. In Render, create a Blueprint from the branch containing these changes. Confirm the two requested services, disks, region and monthly total. Automatic code deploys are off.
2. Confirm `/health` on both HTTPS URLs. Retrieve the generated SaaS `ANVIL_BOOTSTRAP_KEY` in the private Render environment settings. Validate it in the compiler and test verification and compilation. Never copy a key into Git, logs or support tickets.
3. Check that the market shows checkout unavailable. Its generated certificate secret belongs only to that service. Keep the market closed until a price is selected. When enabling test Checkout, the default origin comes from Render's `RENDER_EXTERNAL_URL`.
4. Restart each service and check the same key and the market configuration again. A new Render disk starts empty. Existing Mac data is not synchronized. Use SQLite's online backup API for consistent copies of live databases and test recovery separately.

The compiler seeds its bootstrap key only on an empty key table. Use `anvil keys add --owner NAME` in the SaaS service shell for a new key, save it once, then revoke the old fingerprint with `anvil keys revoke FINGERPRINT`. Changing the bootstrap variable cannot reactivate a revoked key. Existing plaintext records remain compatible until rotated.

Use a single replica per SQLite disk. Expect a short interruption during deploys. For rollback, retain the disks and restore the previous image and matching configuration. Back up the ledgers before any schema change. Do not reuse an old payment ledger snapshot without reconciling intervening orders against Stripe. Larger workloads need separate capacity testing.

### Local container check

```bash
docker build -t anvil .
docker run --rm -p 127.0.0.1:4242:4242 -v anvil-saas-data:/data -e ANVIL_BOOTSTRAP_KEY anvil
# In another terminal
docker run --rm -p 127.0.0.1:8000:8000 -v anvil-market-data:/data -e ANVIL_CHECKOUT_DISABLED=1 -e ANVIL_CERTIFICATE_SECRET anvil proof-market
```

Both commands use the same image. Supply the two independent random secrets through the calling environment. The containers run as UID 10001, which must be able to write to `/data`.

## Production Configuration

### Environment Variables

| Variable | Default | Description |
|---|---|---|
| `RUST_LOG` | `info` | Log level (`trace`, `debug`, `info`, `warn`, `error`) |
| `ANVIL_BOOTSTRAP_KEY` | unset | First SaaS key for an empty database. Use at least 32 random visible ASCII characters |
| `ANVIL_DEMO_INSTRUMENTATION` | unset | Set to 1 only for local synthetic events and demo provenance on loopback |
| `ANVIL_CHECKOUT_DISABLED` | unset | Set to 1 to run the portal without accepting purchases. Both Render Blueprints set this to 1 |
| `ANVIL_STRIPE_LIVE` | 0 | Test keys only unless explicitly set to 1 with matching live credentials |
| `ANVIL_MARKET_ORIGIN` | `RENDER_EXTERNAL_URL` | Canonical HTTPS return origin without a path |
| `ANVIL_MARKET_DB` | none | Persistent local path for the market ledger, required with Stripe |
| `ANVIL_SOLVER_TIMEOUT_MS` | 5000 | Timeout per Z3 check, bounded overall by the process timeout |
| `DATABASE_URL` | `sqlite:anvil.db` | SQLite database used to validate active `x-exergy-key` values |
| `--port` | `3000` | SaaS server port flag |
| `ANVIL_BIN` | auto-detected | Explicit `anvil` binary path used by `/v1/prove` sidecars |
| `CARGO_TARGET_DIR` | Cargo default | Fallback target directory for sidecar binary discovery |
| `PROOF_MARKET_ADDR` | `127.0.0.1:8000` | Bind address for the standalone Rust Proof Market sidecar |
| `ANVIL_PROCESS_TIMEOUT_SECS` | `10` | Proof Market subprocess timeout for `anvil check` |
| `ANVIL_PROCESS_MEMORY_MB` | `512` | Proof Market subprocess memory cap on Linux/Android (`0` disables; macOS runs without this cap) |
| `ANVIL_MAX_CONCURRENT_PROOFS` | `2` | Maximum concurrent `/v1/prove` subprocesses |
| `ANVIL_QUEUE_TIMEOUT_SECS` | `5` | Maximum time a `/v1/prove` request waits for proof execution capacity before returning `PROOF_QUEUE_FULL` |
| `ANVIL_STRIPE_TIMEOUT_SECS` | `10` | Stripe API timeout for `/v1/prove` sidecars |
| `STRIPE_API_KEY` | none | Server-side Stripe key with permission to create and retrieve Checkout sessions |
| `ANVIL_STRIPE_EXPECTED_AMOUNT_CENTS` | none | Required exact Checkout Session amount guard in Stripe mode |
| `ANVIL_STRIPE_EXPECTED_CURRENCY` | none | Required exact Checkout Session currency guard in Stripe mode |
| `ANVIL_CERTIFICATE_SECRET` | none | Required for certificates. Use at least 32 random bytes with Stripe |
| `ANVIL_ALLOW_MOCK_PAYMENT` | unset | Enables local-only mock payment mode for the standalone `services/proof-market` page |
| `ANVIL_ALLOW_LEGACY_ANVIL_OUTPUT` | unset | Allows old non-JSON `anvil check` output; leave unset in production so certificates require structured JSON |

### Reverse Proxy (Nginx)

```nginx
server {
    listen 443 ssl;
    server_name proofmarket.yourdomain.com;

    location / {
        proxy_pass http://127.0.0.1:3000;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
    }

    location /metrics {
        # Restrict metrics to internal network and inject a dedicated active key.
        allow 10.0.0.0/8;
        deny all;
        proxy_set_header x-exergy-key "REPLACE_WITH_INTERNAL_METRICS_KEY";
        proxy_pass http://127.0.0.1:3000/metrics;
    }
}
```
