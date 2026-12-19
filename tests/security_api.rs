//! Security hardening, post-quantum transport envelopes and the manufacturer /
//! retailer JSON API service, exercised over the real Axum router.

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use sanchay::config::Config;
use sanchay::pqc;
use sanchay::{auth, db, routes, AppState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

struct TestApp {
    _dir: TempDir,
    state: AppState,
    app: Router,
}

impl TestApp {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}/security.db", dir.path().display());
        let pool = db::connect(&url).await.expect("connect + migrate");
        let cfg = Config {
            database_url: url,
            bind_addr: "127.0.0.1:0".to_string(),
            platform_fee_bps: 1000,
            churn_margin_pct: 25.0,
            session_days: 30,
            cookie_secure: false,
            seed_on_empty: false,
        };
        let key = pqc::PqcKey::generate().expect("pqc key");
        let state = AppState::with_pqc(pool, cfg, key);
        let app = routes::app(state.clone());
        Self {
            _dir: dir,
            state,
            app,
        }
    }

    async fn send_raw(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "sanchay.test");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder
            .body(body.map(Body::from).unwrap_or_else(Body::empty))
            .expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .expect("body")
            .to_vec();
        (status, headers, bytes)
    }

    async fn send_json(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut all_headers = headers.to_vec();
        let mut payload = None;
        if let Some(value) = body {
            all_headers.push(("content-type", "application/json"));
            payload = Some(serde_json::to_vec(value).unwrap());
        }
        let (status, headers, bytes) = self.send_raw(method, uri, &all_headers, payload).await;
        let parsed = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
        (status, headers, parsed)
    }

    async fn register_manufacturer(&self, email: &str) -> Value {
        let (status, _, body) = self
            .send_json(
                Method::POST,
                "/api/v1/manufacturer/auth/register",
                &[],
                Some(&json!({
                    "name": "API Test Brand",
                    "email": email,
                    "password": "ManufacturerPass9!"
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "register failed: {body}");
        body
    }
}

#[tokio::test]
async fn security_headers_origin_guard_and_body_limit() {
    let app = TestApp::new().await;

    let (status, headers, _) = app.send_raw(Method::GET, "/healthz", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["x-frame-options"], "DENY");
    assert_eq!(
        headers["referrer-policy"],
        "strict-origin-when-cross-origin"
    );
    assert!(headers["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("default-src 'self'"));
    assert!(headers["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));
    assert!(!headers["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("unsafe-inline"));
    assert_eq!(headers["cache-control"], "no-store");
    assert!(headers.get("strict-transport-security").is_none());

    // HTTPS forwarded requests receive HSTS and a secure CSP upgrade directive.
    let (status, headers, _) = app
        .send_raw(
            Method::GET,
            "/healthz",
            &[("x-forwarded-proto", "https")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["strict-transport-security"]
        .to_str()
        .unwrap()
        .contains("max-age=31536000"));
    assert!(headers["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("upgrade-insecure-requests"));

    // Cross-origin browser state-changing requests are rejected even with valid JSON.
    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/login",
            &[("origin", "https://evil.example")],
            Some(&json!({"email": "nobody@example.com", "password": "wrongpass"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "cross_origin");

    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/login",
            &[("sec-fetch-site", "cross-site")],
            Some(&json!({"email": "nobody@example.com", "password": "wrongpass"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "cross_origin");

    // Same-origin requests reach the login handler.
    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/login",
            &[("origin", "https://sanchay.test")],
            Some(&json!({"email": "nobody@example.com", "password": "wrongpass"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid_credentials");

    // Oversized JSON bodies are rejected at the transport limit.
    let oversized = vec![b'a'; 200 * 1024];
    let (status, _, _) = app
        .send_raw(
            Method::POST,
            "/api/v1/auth/register",
            &[("content-type", "application/json")],
            Some(oversized),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn post_quantum_public_key_and_sealed_roundtrip() {
    let app = TestApp::new().await;
    let registered = app.register_manufacturer("pqc@api.test").await;
    let api_key = registered["api_key"].as_str().unwrap().to_string();

    let (status, _, bundle) = app
        .send_json(Method::GET, "/api/v1/security/pqc", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bundle["algorithm"], pqc::ALGORITHM);
    assert_eq!(bundle["aead"], pqc::AEAD_SUITE);
    assert_eq!(bundle["key_id"], app.state.pqc.key_id());
    let published_hex = bundle["public_key_hex"].as_str().unwrap();
    assert!(pqc::public_from_hex(published_hex).is_ok());

    let path = "/api/v1/manufacturer/products";
    let plaintext = json!({"name": "Sealed Serum", "price_paise": 12900});
    let aad = pqc::request_aad("POST", path);
    let envelope = app
        .state
        .pqc
        .seal(
            serde_json::to_vec(&plaintext).unwrap().as_slice(),
            pqc::REQUEST_CONTEXT,
            &aad,
        )
        .unwrap();
    let request_body = json!({ "pqc_envelope": envelope }).to_string();
    let (client_keypair, client_public_hex, _) = pqc::generate_ephemeral().unwrap();

    let (status, headers, response_bytes) = app
        .send_raw(
            Method::POST,
            path,
            &[
                ("content-type", "application/json"),
                ("x-api-key", api_key.as_str()),
                ("x-sanchay-pqc", "sealed"),
                ("x-sanchay-pqc-response-key", client_public_hex.as_str()),
            ],
            Some(request_body.into_bytes()),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "sealed create failed: {}",
        String::from_utf8_lossy(&response_bytes)
    );
    assert_eq!(headers["x-sanchay-pqc"], "sealed");
    let sealed_response: Value = serde_json::from_slice(&response_bytes).unwrap();
    let opened = pqc::open_with_keypair(
        &client_keypair,
        &sealed_response,
        pqc::RESPONSE_CONTEXT,
        &aad,
    )
    .expect("response should decrypt with the client's ephemeral key");
    let opened_json: Value = serde_json::from_slice(&opened).unwrap();
    assert_eq!(opened_json["product"]["name"], "Sealed Serum");
    assert_eq!(opened_json["product"]["price_paise"], 12900);

    // A sealed request replayed against another path fails AAD authentication.
    let replay_envelope = app
        .state
        .pqc
        .seal(b"{}", pqc::REQUEST_CONTEXT, &aad)
        .unwrap();
    let replay_body = json!({ "pqc_envelope": replay_envelope }).to_string();
    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/keys",
            &[("x-api-key", api_key.as_str()), ("x-sanchay-pqc", "sealed")],
            Some(&serde_json::from_str(&replay_body).unwrap()),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "pqc_decryption_failed");

    // Malformed response keys are rejected.
    let (status, _, body) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/me",
            &[
                ("x-api-key", api_key.as_str()),
                ("x-sanchay-pqc-response-key", "not-a-key"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_pqc_response_key");
}

#[tokio::test]
async fn manufacturer_retailer_api_flow_and_secret_storage() {
    let app = TestApp::new().await;
    let registered = app.register_manufacturer("brand@api.test").await;
    let brand_id = registered["brand"]["id"].as_i64().unwrap();
    let token = registered["token"].as_str().unwrap().to_string();
    let api_key = registered["api_key"].as_str().unwrap().to_string();
    let auth_header = format!("Bearer {token}");

    // Secrets at rest: API keys and session tokens are hashed, never stored raw.
    let brand_sentinel: String = sqlx::query_scalar("SELECT api_key FROM brands WHERE id = ?")
        .bind(brand_id)
        .fetch_one(&app.state.pool)
        .await
        .unwrap();
    assert!(brand_sentinel.starts_with("hashed:"));
    let stored_key_hash: String = sqlx::query_scalar(
        "SELECT key_hash FROM api_keys WHERE principal_kind = 'brand' AND principal_id = ?",
    )
    .bind(brand_id)
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    assert_ne!(stored_key_hash, api_key);
    assert_eq!(stored_key_hash, auth::hash_api_key(&api_key));
    let stored_session: String =
        sqlx::query_scalar("SELECT token FROM sessions WHERE user_kind = 'brand' AND user_id = ?")
            .bind(brand_id)
            .fetch_one(&app.state.pool)
            .await
            .unwrap();
    assert_ne!(stored_session, token);
    assert_eq!(stored_session.len(), 64);
    assert!(stored_session.chars().all(|c| c.is_ascii_hexdigit()));

    // Session bearer and API key both authenticate the manufacturer API.
    let (status, _, me) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/me",
            &[("authorization", auth_header.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["brand"]["email"], "brand@api.test");

    let (status, _, keys) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/keys",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(keys["api_keys"].as_array().unwrap().len(), 1);
    assert!(keys["api_keys"][0].get("key").is_none());
    assert!(keys["api_keys"][0].get("key_hash").is_none());

    let (status, _, created_key) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/keys",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"label": "pos-terminal"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let second_key = created_key["key"].as_str().unwrap().to_string();
    let second_key_id = created_key["id"].as_i64().unwrap();
    let (status, _, _) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/me",
            &[("x-api-key", second_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = app
        .send_json(
            Method::POST,
            &format!("/api/v1/manufacturer/keys/{second_key_id}/revoke"),
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/me",
            &[("x-api-key", second_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid_api_key");

    // Manufacturer creates a product and invites a retailer.
    let (status, _, product) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/products",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"name": "Green Tea", "price_paise": 25000})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let product_id = product["product"]["id"].as_i64().unwrap();

    let (status, _, _) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/retailers/invite",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"email": "shop@api.test"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // Customer account (for the attributed sale).
    let (status, _, customer) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            &[],
            Some(&json!({
                "name": "Asha Rao",
                "email": "asha@api.test",
                "password": "CustomerPass9!"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(customer["token"].is_string());

    // Retailer registers, auto-activates the pending invitation and gets a key.
    let (status, _, retailer) = app
        .send_json(
            Method::POST,
            "/api/v1/retailer/auth/register",
            &[],
            Some(&json!({
                "name": "API Shop",
                "email": "shop@api.test",
                "password": "RetailPass9!",
                "city": "Pune"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "retailer register: {retailer}");
    let retailer_key = retailer["api_key"].as_str().unwrap().to_string();
    assert_eq!(retailer["joined_brands"].as_array().unwrap().len(), 1);

    let (status, _, brands) = app
        .send_json(
            Method::GET,
            "/api/v1/retailer/brands",
            &[("x-api-key", retailer_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(brands["brands"].as_array().unwrap().len(), 1);
    assert_eq!(brands["brands"][0]["products"][0]["name"], "Green Tea");

    // Sale creates a commission earning for the retailer.
    let (status, _, sale) = app
        .send_json(
            Method::POST,
            "/api/v1/retailer/sales",
            &[("x-api-key", retailer_key.as_str())],
            Some(&json!({
                "brand_id": brand_id,
                "product_id": product_id,
                "customer_email": "asha@api.test"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "sale failed: {sale}");
    let commission = sale["commission_paise"].as_i64().unwrap();
    assert!(commission > 0, "expected percent commission, got {sale}");

    let (status, _, earnings) = app
        .send_json(
            Method::GET,
            "/api/v1/retailer/earnings?status=owed",
            &[("x-api-key", retailer_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(earnings["totals"]["owed_paise"], commission);

    let (status, _, links) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/retailers",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let link = &links["retailers"][0];
    let link_id = link["id"].as_i64().unwrap();
    assert_eq!(link["retailer_name"], "API Shop");
    assert_eq!(link["owed_paise"], commission);

    // Payout settles the earning and is visible on both sides.
    let (status, _, payout) = app
        .send_json(
            Method::POST,
            &format!("/api/v1/manufacturer/retailers/{link_id}/payout"),
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"reference": "NEFT-100", "note": "Weekly settlement"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "payout failed: {payout}");
    assert_eq!(payout["amount_paise"], commission);

    let (status, _, earnings) = app
        .send_json(
            Method::GET,
            "/api/v1/retailer/earnings",
            &[("x-api-key", retailer_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(earnings["totals"]["owed_paise"], 0);
    assert_eq!(earnings["totals"]["paid_paise"], commission);

    let (status, _, payouts) = app
        .send_json(
            Method::GET,
            "/api/v1/retailer/payouts",
            &[("x-api-key", retailer_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payouts["payouts"][0]["reference"], "NEFT-100");

    // Keys are scoped: a brand key cannot call retailer endpoints and vice versa.
    let (status, _, body) = app
        .send_json(
            Method::GET,
            "/api/v1/retailer/me",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid_api_key");
    let (status, _, body) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/me",
            &[("x-api-key", retailer_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid_api_key");
    let (status, _, _) = app
        .send_json(Method::GET, "/api/v1/manufacturer/me", &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_lockout_and_registration_validation() {
    let app = TestApp::new().await;
    let bad_login = json!({"email": "lockout@api.test", "password": "wrong-password"});
    for attempt in 0..5 {
        let (status, _, body) = app
            .send_json(
                Method::POST,
                "/api/v1/manufacturer/auth/login",
                &[],
                Some(&bad_login),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "attempt {attempt}: {body}"
        );
        assert_eq!(body["error"], "invalid_credentials");
    }
    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/auth/login",
            &[],
            Some(&bad_login),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"], "rate_limited");

    // Registration validation rejects bad email + weak password together.
    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/retailer/auth/register",
            &[],
            Some(&json!({"name": "Tiny", "email": "bad-email", "password": "short"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "validation");
}

#[tokio::test]
async fn public_landing_page_and_embedded_static_assets() {
    let app = TestApp::new().await;

    let (status, headers, body) = app.send_raw(Method::GET, "/", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Manufacturer-facing programme"));
    assert!(html.contains("Brand desk"));
    assert!(html.contains("Retailer desk"));
    assert!(html.contains("href=\"/brand/login\""));
    assert!(html.contains("href=\"/brand/register\""));
    assert!(html.contains("href=\"/retailer/login\""));
    assert!(html.contains("href=\"/retailer/register\""));
    assert!(html.contains("href=\"/login\""));
    assert!(html.contains("/api/v1/security/pqc"));

    let (status, headers, css) = app
        .send_raw(Method::GET, "/static/app.css", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    assert_eq!(headers["cache-control"], "public, max-age=3600");
    let css = String::from_utf8_lossy(&css);
    assert!(css.contains("@font-face"));
    assert!(css.contains(".site-hero"));
    assert!(css.contains(".portal-grid"));

    let (status, headers, font) = app
        .send_raw(
            Method::GET,
            "/static/fonts/InstrumentSans-normal-latin.woff2",
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "font/woff2");
    assert!(font.len() > 10_000);

    let (status, headers, _) = app
        .send_raw(Method::GET, "/static/missing.css", &[], None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["cache-control"], "no-store");

    let (status, headers, _) = app.send_raw(Method::GET, "/manufacturers", &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/#manufacturers");

    let (status, headers, _) = app.send_raw(Method::GET, "/retailers", &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/#retailers");
}
