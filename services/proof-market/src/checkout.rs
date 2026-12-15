use crate::{
    anvil_binary_path, certificate_secret, env_u64, is_executable_file, ledger::Ledger,
    mock_payment_enabled, valid_stripe_session_id, validate_stripe_session_details, ProveRequest,
    StripeSessionResponse, DEFAULT_STRIPE_TIMEOUT_SECS, MAX_SOURCE_BYTES,
};
use axum::{extract::State, http::StatusCode, Json};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    env,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const STRIPE_SESSIONS: &str = "https://api.stripe.com/v1/checkout/sessions";
const PRODUCT: &str = "anvil-proof-v1";
const STRIPE_VERSION: &str = "2026-11-18.endive";

#[derive(Clone)]
pub(crate) enum Market {
    Mock,
    Unavailable,
    Stripe(Arc<Stripe>),
}

pub(crate) struct Stripe {
    pub ledger: Ledger,
    client: Client,
    api_key: String,
    endpoint: String,
    origin: String,
    amount: i64,
    currency: String,
    live: bool,
    checkouts: Mutex<VecDeque<Instant>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Purchase {
    client_id: String,
    source_code: String,
    request_id: String,
}

#[derive(Deserialize)]
struct Created {
    id: String,
    url: String,
    livemode: bool,
}

#[derive(Deserialize)]
struct Retrieved {
    id: String,
    mode: String,
    status: String,
    livemode: bool,
    #[serde(flatten)]
    details: StripeSessionResponse,
}

fn trusted_origin(value: &str) -> Result<String, &'static str> {
    let invalid = "ANVIL_MARKET_ORIGIN must be the canonical HTTPS origin";
    let url = Url::parse(value).map_err(|_| invalid)?;
    let origin = url.origin().ascii_serialization();
    if url.scheme() != "https" || value.strip_suffix('/').unwrap_or(value) != origin {
        return Err(invalid);
    }
    Ok(origin)
}

fn key_matches_mode(key: &str, live: bool) -> bool {
    let mode = if live { "live" } else { "test" };
    ["sk", "rk"].iter().any(|prefix| {
        key.strip_prefix(&format!("{prefix}_{mode}_"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    })
}

impl Market {
    pub fn from_env(loopback: bool) -> Result<Self, String> {
        if mock_payment_enabled() {
            if !loopback || env::var_os("STRIPE_API_KEY").is_some() {
                return Err("Mock payments require a loopback address and no Stripe key".into());
            }
            return Ok(Self::Mock);
        }
        if env::var("ANVIL_CHECKOUT_DISABLED").as_deref() == Ok("1") {
            if let Ok(path) = env::var("ANVIL_MARKET_DB") {
                Ledger::open(Path::new(&path)).map_err(|_| "Cannot open the payment ledger")?;
            }
            return Ok(Self::Unavailable);
        }
        let Ok(api_key) = env::var("STRIPE_API_KEY") else {
            if loopback {
                return Ok(Self::Unavailable);
            }
            return Err("STRIPE_API_KEY is required on a public bind".into());
        };
        let live = match env::var("ANVIL_STRIPE_LIVE").as_deref() {
            Ok("1") => true,
            Ok("0") | Err(env::VarError::NotPresent) => false,
            _ => return Err("ANVIL_STRIPE_LIVE must be 0 or 1".into()),
        };
        if !key_matches_mode(&api_key, live) {
            return Err("Stripe secret key must match ANVIL_STRIPE_LIVE (default 0)".into());
        }
        let (amount, currency) = super::pricing()?;
        if !(50..=99_999_999).contains(&amount)
            || !matches!(currency.as_str(), "eur" | "usd" | "gbp")
        {
            return Err(
                "Use EUR, USD or GBP and an amount between 50 and 99999999 minor units".into(),
            );
        }
        if certificate_secret()?.trim().len() < 32 || !is_executable_file(&anvil_binary_path()) {
            return Err("Stripe requires a certificate secret of at least 32 bytes and an executable ANVIL_BIN".into());
        }
        let origin = env::var("ANVIL_MARKET_ORIGIN")
            .or_else(|_| env::var("RENDER_EXTERNAL_URL"))
            .map_err(|_| "ANVIL_MARKET_ORIGIN is required")?;
        let origin = trusted_origin(&origin)?;
        let path = env::var("ANVIL_MARKET_DB").map_err(|_| "ANVIL_MARKET_DB is required")?;
        let ledger =
            Ledger::open(Path::new(&path)).map_err(|_| "Cannot open the payment ledger")?;
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(
                env_u64("ANVIL_STRIPE_TIMEOUT_SECS", DEFAULT_STRIPE_TIMEOUT_SECS).max(1),
            ))
            .build()
            .map_err(|_| "Cannot start the Stripe HTTP client")?;
        Ok(Self::Stripe(Arc::new(Stripe {
            ledger,
            client,
            api_key,
            endpoint: STRIPE_SESSIONS.into(),
            origin,
            amount,
            currency,
            live,
            checkouts: Mutex::default(),
        })))
    }
}

pub(crate) async fn config(State(market): State<Market>) -> Json<Value> {
    let (mode, amount, currency, live) = match &market {
        Market::Mock => ("mock", None, None, false),
        Market::Unavailable => ("unavailable", None, None, false),
        Market::Stripe(s) => ("stripe", Some(s.amount), Some(&s.currency), s.live),
    };
    Json(json!({"mode":mode, "amount_cents":amount, "currency":currency, "livemode": live}))
}

fn fingerprint(source: &str) -> String {
    hex::encode(Sha256::digest(source.as_bytes()))
}

fn valid_reference(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl Stripe {
    fn accepts_id(&self, id: &str) -> bool {
        valid_stripe_session_id(id)
            && id.starts_with(if self.live { "cs_live_" } else { "cs_test_" })
    }

    fn admit_checkout(&self) -> bool {
        let mut recent = self.checkouts.lock().expect("Checkout limiter poisoned");
        let now = Instant::now();
        while recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            recent.pop_front();
        }
        if recent.len() >= 30 {
            return false;
        }
        recent.push_back(now);
        true
    }

    async fn create(&self, purchase: &Purchase) -> Result<Created, ()> {
        let success = format!(
            "{}/?checkout=success&session_id={{CHECKOUT_SESSION_ID}}",
            self.origin
        );
        let cancel = format!("{}/?checkout=cancel", self.origin);
        let digest = fingerprint(&purchase.source_code);
        let amount = self.amount.to_string();
        let data = [
            ("mode", "payment"),
            ("payment_method_types[0]", "card"),
            ("client_reference_id", &purchase.client_id),
            ("metadata[product]", PRODUCT),
            ("metadata[source_sha256]", &digest),
            ("success_url", &success),
            ("cancel_url", &cancel),
            (
                "line_items[0][price_data][product_data][name]",
                "ANVIL · One verification attempt",
            ),
            ("line_items[0][price_data][currency]", &self.currency),
            ("line_items[0][price_data][unit_amount]", &amount),
            ("line_items[0][quantity]", "1"),
        ];
        let response = self
            .client
            .post(&self.endpoint)
            .basic_auth(&self.api_key, Some(""))
            .header("Stripe-Version", STRIPE_VERSION)
            .header(
                "Idempotency-Key",
                format!("anvil-proof:{}", purchase.request_id),
            )
            .form(&data)
            .send()
            .await
            .map_err(|_| ())?;
        if !response.status().is_success() {
            return Err(());
        }
        let created: Created = response.json().await.map_err(|_| ())?;
        if !self.accepts_id(&created.id)
            || created.livemode != self.live
            || !created.url.starts_with("https://checkout.stripe.com/")
        {
            return Err(());
        }
        Ok(created)
    }

    pub async fn paid(&self, id: &str, payload: &ProveRequest) -> Result<bool, ()> {
        if !self.accepts_id(id) || !valid_reference(&payload.client_id) {
            return Ok(false);
        }
        let response = self
            .client
            .get(format!("{}/{id}", self.endpoint))
            .basic_auth(&self.api_key, Some(""))
            .header("Stripe-Version", STRIPE_VERSION)
            .send()
            .await
            .map_err(|_| ())?;
        match response.status().as_u16() {
            400 | 404 => return Ok(false),
            200 => (),
            _ => return Err(()),
        }
        let result: Retrieved = response.json().await.map_err(|_| ())?;
        let Some(metadata) = &result.details.metadata else {
            return Ok(false);
        };
        Ok(result.id == id
            && result.livemode == self.live
            && result.mode == "payment"
            && result.status == "complete"
            && metadata.get("product").map(String::as_str) == Some(PRODUCT)
            && metadata.get("source_sha256") == Some(&fingerprint(&payload.source_code))
            && validate_stripe_session_details(&result.details, &payload.client_id).is_ok())
    }
}

pub(crate) async fn create_checkout(
    State(market): State<Market>,
    Json(purchase): Json<Purchase>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let error = |status, message: &str| (status, Json(json!({"error":message})));
    let Market::Stripe(stripe) = market else {
        return Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Checkout is unavailable.",
        ));
    };
    if !valid_reference(&purchase.client_id)
        || !valid_reference(&purchase.request_id)
        || purchase.request_id.len() < 16
        || purchase.source_code.trim().is_empty()
        || purchase.source_code.len() > MAX_SOURCE_BYTES
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "Invalid client, request ID or source.",
        ));
    }
    if !stripe.admit_checkout() {
        return Err(error(
            StatusCode::TOO_MANY_REQUESTS,
            "Please wait a minute and retry.",
        ));
    }
    let session = stripe.create(&purchase).await.map_err(|_| {
        error(
            StatusCode::BAD_GATEWAY,
            "Stripe Checkout is unavailable. Retry this order.",
        )
    })?;
    Ok(Json(json!({"url":session.url, "session_id":session.id})))
}

#[cfg(test)]
#[path = "checkout_tests.rs"]
mod tests;
