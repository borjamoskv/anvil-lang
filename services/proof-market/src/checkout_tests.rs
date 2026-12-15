use super::*;
use axum::{
    http::HeaderMap,
    routing::{get, post},
    Form, Router,
};
use std::collections::HashMap;
use tokio::net::TcpListener;

const SOURCE: &str =
    "fn add(mut a: u64, b: u64) -> u64 where { a > 0, b > 0, a' == a + b } { a += b; return a; }";
const ORDER: &str = "cs_test_checkout";
const REQUEST: &str = "a61ccbc0-94c7-4760-a32a-15743523a9bd";

#[test]
fn return_origin_and_secret_must_match_the_selected_environment() {
    assert_eq!(
        trusted_origin("https://market.example/").unwrap(),
        "https://market.example"
    );
    for invalid in [
        "http://market.example",
        "https://market.example/pay",
        "https://user@market.example",
        "https://market.example?u=1",
    ] {
        assert!(trusted_origin(invalid).is_err());
    }
    assert!(key_matches_mode("rk_test_fixture", false));
    assert!(key_matches_mode("sk_live_fixture", true));
    assert!(!key_matches_mode("sk_live_fixture", false));
    assert!(!key_matches_mode("sk_test_fixture", true));
    assert!(!key_matches_mode("pk_test_fixture", false));
}

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn create_fixture(
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Json<Value> {
    assert_eq!(headers["idempotency-key"], format!("anvil-proof:{REQUEST}"));
    assert_eq!(headers["stripe-version"], STRIPE_VERSION);
    assert_eq!(form["client_reference_id"], "buyer");
    assert_eq!(form["line_items[0][price_data][unit_amount]"], "500");
    assert_eq!(form["line_items[0][price_data][currency]"], "usd");
    assert_eq!(form["metadata[product]"], PRODUCT);
    assert_eq!(form["metadata[source_sha256]"], fingerprint(SOURCE));
    assert!(!form.values().any(|v| v.contains(SOURCE)));
    assert_eq!(
        form["success_url"],
        "https://market.example/?checkout=success&session_id={CHECKOUT_SESSION_ID}"
    );
    assert_eq!(
        form["cancel_url"],
        "https://market.example/?checkout=cancel"
    );
    Json(
        json!({"id":ORDER, "url":"https://checkout.stripe.com/c/pay/cs_test_checkout","livemode":false}),
    )
}

fn paid_order() -> Value {
    json!({"id":ORDER,"mode":"payment","status":"complete","payment_status":"paid",
        "livemode":false,"amount_total":500,"currency":"usd","client_reference_id":"buyer",
        "metadata":{"product":PRODUCT,"source_sha256":fingerprint(SOURCE)}})
}

fn fixture(endpoint: &str, path: &Path) -> Stripe {
    Stripe {
        ledger: Ledger::open(path).unwrap(),
        client: Client::builder().no_proxy().build().unwrap(),
        api_key: "rk_test_fixture".into(),
        endpoint: endpoint.into(),
        origin: "https://market.example".into(),
        amount: 500,
        currency: "usd".into(),
        live: false,
        checkouts: Mutex::default(),
    }
}

#[tokio::test]
async fn checkout_is_idempotent_and_uses_server_price_and_only_a_source_digest() {
    let endpoint = serve(Router::new().route("/", post(create_fixture))).await;
    let tmp = tempfile::tempdir().unwrap();
    let stripe = Arc::new(fixture(&endpoint, &tmp.path().join("orders.db")));
    let url = serve(crate::routes(Market::Stripe(stripe.clone()))).await;
    let config: Value = stripe
        .client
        .get(format!("{url}/v1/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        config,
        json!({"mode":"stripe","amount_cents":500,"currency":"usd","livemode":false})
    );
    let mut order = json!({"client_id":"buyer","source_code":SOURCE,"request_id":REQUEST});
    for _ in 0..2 {
        let response = stripe
            .client
            .post(format!("{url}/v1/checkout"))
            .json(&order)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let receipt: Value = response.json().await.unwrap();
        assert_eq!(receipt["session_id"], ORDER);
    }
    order["amount"] = json!(1);
    let response = stripe
        .client
        .post(format!("{url}/v1/checkout"))
        .json(&order)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    for _ in 2..30 {
        assert!(stripe.admit_checkout());
    }
    assert!(!stripe.admit_checkout());
}

#[test]
fn unpaid_mismatched_and_unrelated_orders_never_authorize_a_proof() {
    let _guard = crate::tests::ENV_LOCK.lock().unwrap();
    crate::tests::with_pricing_env(|| {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let current = Arc::new(Mutex::new(paid_order()));
            let received = current.clone();
            let endpoint = serve(Router::new().route(
                "/:id",
                get(move || async move { Json(received.lock().unwrap().clone()) }),
            ))
            .await;
            let tmp = tempfile::tempdir().unwrap();
            let stripe = fixture(&endpoint, &tmp.path().join("orders.db"));
            let payload = ProveRequest {
                client_id: "buyer".into(),
                source_code: SOURCE.into(),
                payment_mode: None,
                stripe_session_id: Some(ORDER.into()),
            };
            assert_eq!(stripe.paid(ORDER, &payload).await, Ok(true));
            assert_eq!(stripe.paid("cs_live_checkout", &payload).await, Ok(false));
            for (field, value) in [
                ("payment_status", json!("unpaid")),
                ("currency", json!("eur")),
                ("amount_total", json!(400)),
                ("livemode", json!(true)),
                ("client_reference_id", json!("another")),
                ("mode", json!("subscription")),
                ("id", json!("cs_test_different")),
                ("status", json!("open")),
                (
                    "metadata",
                    json!({"product":"other","source_sha256":fingerprint(SOURCE)}),
                ),
                (
                    "metadata",
                    json!({"product":PRODUCT,"source_sha256":fingerprint("fn other() {}")}),
                ),
            ] {
                let mut session = paid_order();
                session[field] = value;
                *current.lock().unwrap() = session;
                assert_eq!(stripe.paid(ORDER, &payload).await, Ok(false), "{field}");
            }
        })
    });
}

#[test]
#[ignore = "requires cargo build --bin anvil and ANVIL_BIN"]
fn paid_request_runs_anvil_once_and_reopens_the_saved_certificate_after_restart() {
    let _guard = crate::tests::ENV_LOCK.lock().unwrap();
    assert!(is_executable_file(&anvil_binary_path()));
    let old_secret = env::var("ANVIL_CERTIFICATE_SECRET").ok();
    env::set_var(
        "ANVIL_CERTIFICATE_SECRET",
        "test certificate secret for integration",
    );
    crate::tests::with_pricing_env(|| {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let endpoint =
                serve(Router::new().route("/:id", get(|| async { Json(paid_order()) }))).await;
            let tmp = tempfile::tempdir().unwrap();
            let db = tmp.path().join("orders.db");
            let body = json!({"client_id":"buyer","stripe_session_id":ORDER,"source_code":SOURCE});
            let mut saved = None;
            for _ in 0..2 {
                let stripe = fixture(&endpoint, &db);
                let client = stripe.client.clone();
                let url = serve(crate::routes(Market::Stripe(Arc::new(stripe)))).await;
                let response = client
                    .post(format!("{url}/v1/prove"))
                    .json(&body)
                    .send()
                    .await
                    .unwrap();
                let result: Value = response.json().await.unwrap();
                assert_eq!(result["status"], "PROVEN_SAFE", "{result}");
                assert!(result["certificate_hash"]
                    .as_str()
                    .unwrap()
                    .starts_with("anv_cert_"));
                if let Some(first) = saved.replace(result.clone()) {
                    assert_eq!(result, first);
                }
                let mut changed = body.clone();
                changed["source_code"] = json!("fn changed() {}");
                let rejected = client
                    .post(format!("{url}/v1/prove"))
                    .json(&changed)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(rejected.status(), StatusCode::PAYMENT_REQUIRED);
            }
        })
    });
    crate::tests::restore_env("ANVIL_CERTIFICATE_SECRET", old_secret);
}
