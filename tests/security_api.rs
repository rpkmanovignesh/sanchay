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
        Self::with_config(|_| {}).await
    }

    async fn with_config(tweak: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}/security.db", dir.path().display());
        let pool = db::connect(&url).await.expect("connect + migrate");
        let mut cfg = Config {
            site: sanchay::config::Site::All,
            consumer_site_url: String::new(),
            partner_site_url: String::new(),
            database_url: url,
            bind_addr: "127.0.0.1:0".to_string(),
            platform_fee_bps: 1000,
            churn_margin_pct: 25.0,
            session_days: 30,
            cookie_secure: false,
            seed_on_empty: false,
            winback_cooldown_days: 45,
            winback_max_per_180_days: 2,
            winback_max_per_run: 50,
            google_client_id: String::new(),
            google_client_secret: String::new(),
            public_base_url: String::new(),
            sms_provider: String::new(),
            twilio_account_sid: String::new(),
            twilio_auth_token: String::new(),
            twilio_from_number: String::new(),
            dev_otp_code: String::new(),
        };
        tweak(&mut cfg);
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
    let csp = headers["content-security-policy"].to_str().unwrap();
    assert!(
        csp.contains("script-src 'self' https://www.gstatic.com https://www.googletagmanager.com")
    );
    assert!(csp.contains("connect-src 'self' https://*.googleapis.com"));
    assert!(csp.contains("https://*.google-analytics.com"));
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

    // The consumer site lives at `/`; the partner site (brand + retailer) lives
    // at `/partners` in shared-host mode.
    let (status, headers, body) = app.send_raw(Method::GET, "/", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Every reward, in your name."));
    assert!(html.contains("Customer copy"));
    assert!(html.contains("Open your wallet"));
    assert!(html.contains("href=\"/login\""));
    assert!(html.contains("href=\"/register\""));
    assert!(html.contains("href=\"/partners\""));
    assert!(html.contains("/static/sanchay.js?v=5"));
    assert!(html.contains("/static/theme.css?v=5"));
    assert!(html.contains("/static/favicon.svg?v=7"));
    assert!(html.contains("/static/firebase.js?v=1"));
    assert!(html.contains("class=\"docket\""));
    assert!(html.contains("class=\"khata-book\""));
    assert!(html.contains("class=\"khata-seal\""));
    assert!(html.contains("class=\"ledger-strip\""));
    assert!(!html.contains("<canvas"));
    assert!(!html.contains("style=\""));

    let (status, headers, body) = app.send_raw(Method::GET, "/partners", &[], None).await;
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
    assert!(html.contains("href=\"/register\""));
    assert!(html.contains("/api/v1/security/pqc"));
    assert!(html.contains("/static/sanchay.js?v=5"));
    assert!(html.contains("/static/theme.css?v=5"));
    assert!(html.contains("/static/favicon.svg?v=7"));
    assert!(html.contains("/static/firebase.js?v=1"));
    assert!(html.contains("class=\"docket\""));
    assert!(html.contains("class=\"reward-slip\""));
    assert!(html.contains("class=\"slip-copy\""));
    assert!(html.contains("class=\"slip-perf\""));
    assert!(!html.contains("<canvas"));
    assert!(!html.contains("style=\""));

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

    let (status, headers, theme_css) = app
        .send_raw(Method::GET, "/static/theme.css", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    assert_eq!(headers["cache-control"], "public, max-age=3600");
    let theme_css = String::from_utf8_lossy(&theme_css);
    assert!(theme_css.contains(".auth-stage"));
    assert!(theme_css.contains(".passbook-preview"));
    assert!(theme_css.contains(".oauth-btn"));
    assert!(theme_css.contains(".reward-slip"));
    assert!(theme_css.contains("Bricolage Grotesque"));
    assert!(theme_css.contains("--carbon: #B6452C"));
    assert!(theme_css.contains(".khata-book"));
    assert!(theme_css.contains("Fraunces"));
    assert!(theme_css.contains("#172038"));

    let (status, headers, js) = app
        .send_raw(Method::GET, "/static/sanchay.js", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/javascript; charset=utf-8");
    assert_eq!(headers["cache-control"], "public, max-age=3600");
    let js = String::from_utf8_lossy(&js);
    assert!(js.contains("[data-filter-input]"));
    assert!(js.contains("[data-filter-empty]"));
    assert!(!js.contains("webgl"));
    assert!(!js.contains("constellation"));
    assert!(!css.contains("#171512"));
    assert!(!css.contains("#F6EFE3"));

    let (status, headers, firebase_js) = app
        .send_raw(Method::GET, "/static/firebase.js", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/javascript; charset=utf-8");
    assert_eq!(headers["cache-control"], "public, max-age=3600");
    let firebase_js = String::from_utf8_lossy(&firebase_js);
    assert!(firebase_js.contains("projectId: \"sanchay-007\""));
    assert!(firebase_js.contains("measurementId: \"G-Z5MCS67Q8N\""));
    assert!(firebase_js.contains("firebasejs/13.5.1/firebase-app.js"));
    assert!(firebase_js.contains("getAnalytics"));

    let (status, headers, icons) = app
        .send_raw(Method::GET, "/static/icons.svg", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/svg+xml");
    let icons = String::from_utf8_lossy(&icons);
    assert!(icons.contains("id=\"i-overview\""));
    assert!(icons.contains("id=\"i-shield\""));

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

    let (status, headers, display_font) = app
        .send_raw(
            Method::GET,
            "/static/fonts/BricolageGrotesque-normal-latin.woff2",
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "font/woff2");
    assert_eq!(headers["cache-control"], "public, max-age=3600");
    assert!(display_font.len() > 10_000);

    let (status, headers, _) = app
        .send_raw(Method::GET, "/static/missing.css", &[], None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["cache-control"], "no-store");

    let (status, headers, _) = app.send_raw(Method::GET, "/manufacturers", &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/partners#manufacturers");

    let (status, headers, _) = app.send_raw(Method::GET, "/retailers", &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/partners#retailers");
}

#[tokio::test]
async fn production_readiness_intelligence_admin_api_and_password_change() {
    let app = TestApp::new().await;

    // Deep readiness probe checks SQLite connectivity and the full schema.
    let (status, _, ready) = app.send_json(Method::GET, "/readyz", &[], None).await;
    assert_eq!(status, StatusCode::OK, "readyz failed: {ready}");
    assert_eq!(ready["status"], "ready");
    assert_eq!(ready["database"], "ok");
    assert_eq!(ready["schema"], "ok");

    let registered = app.register_manufacturer("ops@api.test").await;
    let brand_id = registered["brand"]["id"].as_i64().unwrap();
    let api_key = registered["api_key"].as_str().unwrap().to_string();
    let token = registered["token"].as_str().unwrap().to_string();

    // Configure a reward budget directly (the API focuses on catalogue and
    // purchase ingestion; programme rules are managed in the brand desk).
    let now = sanchay::timeutil::now_ts();
    let month = sanchay::timeutil::month_key(now);
    sqlx::query(
        "INSERT INTO budgets (brand_id, month, budget_paise, per_customer_cap_paise)
         VALUES (?, ?, 1000000, 100000)",
    )
    .bind(brand_id)
    .bind(&month)
    .execute(&app.state.pool)
    .await
    .unwrap();

    let (status, _, product) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/products",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"name": "Kesar Mango", "price_paise": 80000})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "product failed: {product}");
    let product_id = product["product"]["id"].as_i64().unwrap();

    let (status, _, _) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            &[],
            Some(&json!({
                "name": "Meera Ops",
                "email": "meera.ops@api.test",
                "password": "CustomerPass9"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, purchase) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/purchases",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"customer_email": "meera.ops@api.test", "product_id": product_id})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "purchase failed: {purchase}");
    let reward = purchase["reward_paise"].as_i64().unwrap();
    assert!(reward > 0);
    assert!(purchase["fee_paise"].as_i64().unwrap() > 0);

    // Intelligence report trains on demand and exposes model + portfolio data.
    let (status, _, report) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/intelligence",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "intelligence failed: {report}");
    assert!(report["model"]["version"].as_i64().unwrap() >= 1);
    assert_eq!(report["portfolio"]["customers"], 1);
    assert_eq!(report["customers"].as_array().unwrap().len(), 1);
    assert_eq!(report["customers"][0]["email"], "meera.ops@api.test");
    assert!(report["budget_forecast"]["budget_paise"].as_i64().unwrap() > 0);
    assert!(report["response_model"]["version"].as_i64().unwrap() >= 1);
    assert!(
        report["budget_plan"]["forecast_next_30d_sales_paise"]
            .as_i64()
            .unwrap()
            >= 0
    );
    assert!(
        report["budget_plan"]["recommended_budget_paise"]
            .as_i64()
            .unwrap()
            > 0
    );
    assert!(!report["budget_plan"]["verdict"]
        .as_str()
        .unwrap()
        .is_empty());
    assert!(
        report["winback_plan"]["policy"]["cooldown_days"]
            .as_i64()
            .unwrap()
            > 0
    );
    assert_eq!(report["products"].as_array().unwrap().len(), 1);
    assert_eq!(report["products"][0]["name"], "Kesar Mango");
    assert!(report["customers"][0]["orders_per_month"].as_f64().unwrap() >= 0.0);

    let (status, _, retrained) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/intelligence/retrain",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "retrain failed: {retrained}");
    assert_eq!(retrained["retrained"], true);
    assert!(retrained["model"]["version"].as_i64().unwrap() >= 2);
    assert!(retrained["response_model"]["version"].as_i64().unwrap() >= 1);
    assert!(retrained["winback_model"]["version"].as_i64().unwrap() >= 1);

    let (status, _, applied) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/intelligence/apply-budget",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "apply budget failed: {applied}");
    assert_eq!(applied["applied"], true);
    assert!(
        applied["plan"]["recommended_budget_paise"]
            .as_i64()
            .unwrap()
            > 0
    );

    let (status, _, sweep) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/winback/run",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "winback run failed: {sweep}");
    assert_eq!(sweep["ran"], true);
    assert!(sweep["summary"]["pairs_checked"].as_u64().unwrap() >= 1);

    let (status, _, customers) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/customers?q=meera&risk=Low",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(customers["total"], 1);
    assert_eq!(customers["returned"], 1);
    let customer_id = customers["customers"][0]["customer_id"].as_i64().unwrap();

    // Manual adjustments via the API, with scoping and validation.
    let (status, _, adjusted) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/customers/adjust",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({
                "customer_id": customer_id,
                "delta_paise": 15000,
                "reason": "Service recovery"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "adjust failed: {adjusted}");
    assert_eq!(adjusted["balance_paise"].as_i64().unwrap(), reward + 15000);
    let (status, _, rejected) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/customers/adjust",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({
                "customer_id": customer_id,
                "delta_paise": -(reward + 16000),
                "reason": "Too much"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(rejected["error"], "insufficient_balance");

    let (status, _, fees) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/fees",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "fees failed: {fees}");
    assert_eq!(fees["fee_bps"], 1000);
    assert_eq!(fees["totals"]["reward_count"], 1);
    assert_eq!(
        fees["totals"]["fee_paise"],
        purchase["fee_paise"].as_i64().unwrap()
    );
    assert_eq!(fees["monthly"].as_array().unwrap().len(), 1);
    assert_eq!(fees["recent"].as_array().unwrap().len(), 1);

    let (status, _, audit) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/audit",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "audit failed: {audit}");
    let actions: Vec<&str> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"manual_adjustment"));
    assert!(actions.contains(&"model_retrained"));

    // Wrong-scheme authentication is rejected for the new admin endpoints.
    let (status, _, _) = app
        .send_json(Method::GET, "/api/v1/manufacturer/intelligence", &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Password change via the web form verifies the current password, rotates
    // the session and revokes all existing sessions.
    let form_body = format!(
        "current_password={}&new_password={}",
        sanchay::cookies::percent_encode("ManufacturerPass9!"),
        sanchay::cookies::percent_encode("NewBrandPass9")
    );
    let cookie = format!("sanchay_partner_session={token}");
    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/brand/password",
            &[
                ("origin", "https://sanchay.test"),
                ("cookie", cookie.as_str()),
                ("content-type", "application/x-www-form-urlencoded"),
            ],
            Some(form_body.into_bytes()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/brand/settings");
    let set_cookies: Vec<String> = headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_string)
        .collect();
    assert!(set_cookies
        .iter()
        .any(|c| c.starts_with("sanchay_partner_session=s_")));

    let old_auth = format!("Bearer {token}");
    let (status, _, _) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/me",
            &[("authorization", old_auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/auth/login",
            &[],
            Some(&json!({"email": "ops@api.test", "password": "ManufacturerPass9!"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "old password still works: {body}"
    );
    let (status, _, relogin) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/auth/login",
            &[],
            Some(&json!({"email": "ops@api.test", "password": "NewBrandPass9"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "new password failed: {relogin}");
    assert!(relogin["token"].as_str().unwrap().starts_with("s_"));
}

#[tokio::test]
async fn brand_dashboard_intelligence_pages_and_exports_render() {
    let app = TestApp::new().await;
    let registered = app.register_manufacturer("dash@api.test").await;
    let brand_id = registered["brand"]["id"].as_i64().unwrap();
    let api_key = registered["api_key"].as_str().unwrap().to_string();
    let token = registered["token"].as_str().unwrap().to_string();
    let now = sanchay::timeutil::now_ts();
    let month = sanchay::timeutil::month_key(now);
    sqlx::query(
        "INSERT INTO budgets (brand_id, month, budget_paise, per_customer_cap_paise)
         VALUES (?, ?, 500000, 50000)",
    )
    .bind(brand_id)
    .bind(&month)
    .execute(&app.state.pool)
    .await
    .unwrap();

    let (status, _, product) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/products",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"name": "Cardamom Dulce", "price_paise": 45000})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "product: {product}");
    let product_id = product["product"]["id"].as_i64().unwrap();
    let (status, _, _) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            &[],
            Some(&json!({
                "name": "Meera Nair",
                "email": "meera.dash@api.test",
                "password": "CustomerPass9"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, purchase) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/purchases",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"customer_email": "meera.dash@api.test", "product_id": product_id})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "purchase: {purchase}");

    let cookie = format!("sanchay_partner_session={token}");
    let cookie_header = ("cookie", cookie.as_str());
    for (path, marker) in [
        ("/brand", "Brand desk"),
        ("/brand/intelligence", "Budget autopilot"),
        ("/brand/customers", "Manual credit adjustment"),
        ("/brand/fees", "Platform fees"),
        ("/brand/audit", "Audit trail"),
        ("/brand/products", "Cardamom Dulce"),
        ("/brand/purchases", "Log purchase"),
        ("/brand/retailers", "Retailers"),
        ("/brand/settings", "Change password"),
        ("/brand/winback", "Win-back decision model"),
    ] {
        let (status, headers, body) = app
            .send_raw(Method::GET, path, &[cookie_header], None)
            .await;
        assert_eq!(status, StatusCode::OK, "GET {path} failed");
        assert_eq!(headers["cache-control"], "no-store");
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains(marker), "GET {path} missing marker {marker}");
    }

    for (path, needle, disposition) in [
        (
            "/brand/export/customers.csv",
            "customer_id,name,email,segment",
            "sanchay-customers.csv",
        ),
        (
            "/brand/export/fees.csv",
            "timestamp_iso,month,customer,source",
            "sanchay-platform-fees.csv",
        ),
        (
            "/brand/export/purchases.csv",
            "timestamp_iso,customer,email,product",
            "sanchay-purchases.csv",
        ),
    ] {
        let (status, headers, body) = app
            .send_raw(Method::GET, path, &[cookie_header], None)
            .await;
        assert_eq!(status, StatusCode::OK, "GET {path} failed");
        assert_eq!(headers["content-type"], "text/csv; charset=utf-8");
        assert!(headers["content-disposition"]
            .to_str()
            .unwrap()
            .contains(disposition));
        let csv = String::from_utf8_lossy(&body);
        assert!(csv.contains(needle), "{path} header mismatch: {csv}");
    }

    // Seed a manual adjustment and verify the audit page includes it.
    let customer_id: i64 = sqlx::query_scalar("SELECT id FROM customers WHERE email = ?")
        .bind("meera.dash@api.test")
        .fetch_one(&app.state.pool)
        .await
        .unwrap();
    let (status, _, _) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/customers/adjust",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"customer_id": customer_id, "delta_paise": 5000, "reason": "Goodwill"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = app
        .send_raw(Method::GET, "/brand/audit", &[cookie_header], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("Manual credit adjustment"));
}

fn set_cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all("set-cookie").iter() {
        let Ok(raw) = value.to_str() else { continue };
        let first = raw.split(';').next().unwrap_or("");
        if let Some((k, v)) = first.split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

#[tokio::test]
async fn auth_options_explain_when_unconfigured_and_mobile_otp_signs_in() {
    let app = TestApp::with_config(|cfg| {
        cfg.dev_otp_code = "123456".to_string();
    })
    .await;

    // Google is not configured: its button is hidden and direct hits return a clear message.
    let (status, _, body) = app.send_raw(Method::GET, "/login", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("action=\"/login\""));
    assert!(html.contains("/login?method=phone"));
    assert!(!html.contains("/auth/google/start"));
    let (status, _, body) = app
        .send_raw(Method::GET, "/login?method=phone", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("action=\"/auth/phone/send\""));
    let (status, headers, _) = app
        .send_raw(Method::GET, "/auth/google/start?portal=customer", &[], None)
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/login");
    let flash = set_cookie_value(&headers, "sanchay_flash").expect("flash cookie");
    assert!(flash.contains("Google%20sign-in%20isn%27t%20enabled"));

    // Brand login still renders its email form with Google unconfigured.
    let (status, _, body) = app.send_raw(Method::GET, "/brand/login", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("action=\"/brand/login\""));
    assert!(!html.contains("/auth/google/start"));

    // Request an OTP in local development mode.
    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/auth/phone/send",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(b"phone=98765+43210".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers["location"].to_str().unwrap();
    assert_eq!(location, "/login?method=phone&verify=1");
    assert!(
        !location.contains("98765") && !location.contains("phone="),
        "phone number must not be placed in the redirect URL: {location}"
    );
    let otp_cookie = set_cookie_value(&headers, "sanchay_otp_phone").expect("otp phone cookie");
    assert_eq!(otp_cookie, "%2B919876543210");
    let otp_cookie_raw = headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("sanchay_otp_phone="))
        .expect("raw otp cookie");
    assert!(otp_cookie_raw.contains("HttpOnly"));
    assert!(otp_cookie_raw.contains("SameSite=Lax"));
    let flash = set_cookie_value(&headers, "sanchay_flash").expect("flash cookie");
    assert!(flash.contains("123456"));

    // The verify step asks for the 6-digit code sent to the normalised number.
    let verify_cookie = format!("sanchay_otp_phone={otp_cookie}");
    let (status, _, body) = app
        .send_raw(
            Method::GET,
            "/login?method=phone&verify=1",
            &[("cookie", verify_cookie.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("action=\"/auth/phone/verify\""));
    assert!(html.contains("+919876543210"));
    assert!(html.contains("input-otp"));

    // A wrong code is rejected and counted, not signed in.
    let (status, headers, body) = app
        .send_raw(
            Method::POST,
            "/auth/phone/verify",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(b"phone=9876543210&code=000000&name=Phone+User".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(set_cookie_value(&headers, "sanchay_session").is_none());
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Check the digits"));
    let attempts: i64 = sqlx::query_scalar(
        "SELECT attempts FROM phone_otps WHERE phone = '+919876543210' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    assert_eq!(attempts, 1);

    // The right code creates the mobile-only customer and a session.
    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/auth/phone/verify",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(b"phone=9876543210&code=123456&name=Phone+User".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/wallet");
    let session = set_cookie_value(&headers, "sanchay_session").expect("session cookie");
    assert!(session.len() >= 48);
    assert_eq!(
        set_cookie_value(&headers, "sanchay_otp_phone").as_deref(),
        Some("")
    );

    let row: (String, String, String, String) = sqlx::query_as(
        "SELECT name, email, phone, password_hash FROM customers WHERE phone = '+919876543210'",
    )
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    assert_eq!(row.0, "Phone User");
    assert_eq!(row.1, "919876543210@phone.sanchay.invalid");
    assert_eq!(row.2, "+919876543210");
    assert!(
        row.3.is_empty(),
        "mobile-only customers have no password hash"
    );
    let identity: (String, String) = sqlx::query_as(
        "SELECT provider, subject FROM customer_identities WHERE customer_id = (SELECT id FROM customers WHERE phone = '+919876543210')",
    )
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    assert_eq!(identity.0, "phone");
    assert_eq!(identity.1, "+919876543210");
    let consumed: Option<i64> = sqlx::query_scalar(
        "SELECT consumed_at FROM phone_otps WHERE phone = '+919876543210' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    assert!(consumed.is_some());

    let cookie_header = format!("sanchay_session={session}");
    let (status, _, body) = app
        .send_raw(
            Method::GET,
            "/wallet",
            &[("cookie", cookie_header.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Phone"));

    // The used code cannot be replayed.
    let (status, headers, body) = app
        .send_raw(
            Method::POST,
            "/auth/phone/verify",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(b"phone=9876543210&code=123456&name=Phone+User".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(set_cookie_value(&headers, "sanchay_session").is_none());
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("no longer valid"));
}

#[tokio::test]
async fn google_buttons_show_only_when_oauth_is_configured() {
    let app = TestApp::with_config(|cfg| {
        cfg.google_client_id = "test-client-id.apps.googleusercontent.com".to_string();
        cfg.google_client_secret = "test-secret".to_string();
        cfg.public_base_url = "https://sanchay.example".to_string();
        cfg.cookie_secure = true;
    })
    .await;

    for (path, portal) in [
        ("/login", "customer"),
        ("/brand/login", "brand"),
        ("/retailer/login", "retailer"),
    ] {
        let (status, _, body) = app.send_raw(Method::GET, path, &[], None).await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8_lossy(&body);
        assert!(
            html.contains("Continue with Google"),
            "{path} missing Google button"
        );
        assert!(html.contains(&format!("/auth/google/start?portal={portal}")));
    }

    // Starting the flow creates a single-use PKCE state bound by an HttpOnly cookie.
    let (status, headers, _) = app
        .send_raw(Method::GET, "/auth/google/start?portal=brand", &[], None)
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers["location"].to_str().unwrap();
    assert!(location.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    assert!(location.contains("client_id=test-client-id.apps.googleusercontent.com"));
    assert!(
        location.contains("redirect_uri=https%3A%2F%2Fsanchay.example%2Fauth%2Fgoogle%2Fcallback")
    );
    assert!(location.contains("code_challenge_method=S256"));
    assert!(location.contains("state="));
    let state_cookie = set_cookie_value(&headers, "sanchay_oauth_state").expect("state cookie");
    assert!(
        set_cookie_value(&headers, "sanchay_oauth_state")
            .unwrap()
            .len()
            == 64
    );
    let state_param = location
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    assert_eq!(state_cookie, state_param);
    let row: (String, String, i64, Option<i64>) = sqlx::query_as(
        "SELECT portal, verifier, expires_at, consumed_at FROM oauth_states WHERE state_hash = ?",
    )
    .bind(auth::sha256_hex(state_param.as_bytes()))
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    assert_eq!(row.0, "brand");
    assert!(!row.1.is_empty());
    assert!(row.3.is_none());

    // A callback with a mismatched state is rejected and the state is not consumed.
    let (status, headers, _) = app
        .send_raw(
            Method::GET,
            &format!("/auth/google/callback?code=abc&state={state_param}"),
            &[("cookie", "sanchay_oauth_state=wrong-state")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/brand/login");
    let consumed: Option<i64> =
        sqlx::query_scalar("SELECT consumed_at FROM oauth_states WHERE state_hash = ?")
            .bind(auth::sha256_hex(state_param.as_bytes()))
            .fetch_one(&app.state.pool)
            .await
            .unwrap();
    assert!(consumed.is_none());
}

#[tokio::test]
async fn site_split_isolates_consumer_and_partner_surfaces() {
    use sanchay::config::Site;

    // Consumer deployment: only wallet/shop/auth routes are served locally.
    let consumer = TestApp::with_config(|cfg| {
        cfg.site = Site::Consumer;
        cfg.consumer_site_url = "https://app.sanchay.test".to_string();
        cfg.partner_site_url = "https://partners.sanchay.test".to_string();
    })
    .await;

    let (status, _, body) = consumer.send_raw(Method::GET, "/", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Every reward, in your name."));
    assert!(html.contains("https://partners.sanchay.test/brand/login"));
    assert!(html.contains("https://partners.sanchay.test/retailer/login"));

    let (status, _, body) = consumer.send_raw(Method::GET, "/login", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Customer entry"));
    assert!(html.contains("https://partners.sanchay.test/brand/login"));
    assert!(html.contains("https://partners.sanchay.test/retailer/login"));

    // Partner routes on the consumer site redirect browsers to the partner site.
    let (status, headers, _) = consumer
        .send_raw(Method::GET, "/brand/login", &[], None)
        .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        headers["location"],
        "https://partners.sanchay.test/brand/login"
    );
    let (status, headers, _) = consumer.send_raw(Method::GET, "/partners", &[], None).await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "https://partners.sanchay.test");
    // Partner APIs are not exposed on the consumer origin.
    let (status, _, body) = consumer
        .send_json(Method::GET, "/api/v1/manufacturer/me", &[], None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");
    let (status, _, body) = consumer
        .send_json(Method::GET, "/api/v1/retailer/me", &[], None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");

    // Consumer routes still work (unauthenticated wallet redirects to login).
    let (status, headers, _) = consumer.send_raw(Method::GET, "/wallet", &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/login");
    let (status, _, _) = consumer.send_raw(Method::GET, "/shop", &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    // Partner deployment: brand/retailer routes served locally, consumer routes
    // redirect to the consumer site and consumer APIs are absent.
    let partner = TestApp::with_config(|cfg| {
        cfg.site = Site::Partners;
        cfg.consumer_site_url = "https://app.sanchay.test".to_string();
        cfg.partner_site_url = "https://partners.sanchay.test".to_string();
    })
    .await;

    let (status, _, body) = partner.send_raw(Method::GET, "/", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Manufacturer-facing programme"));
    assert!(html.contains("https://app.sanchay.test/login"));
    assert!(html.contains("https://app.sanchay.test/register"));
    assert!(html.contains("href=\"/brand/login\""));
    assert!(html.contains("href=\"/retailer/login\""));

    let (status, headers, _) = partner.send_raw(Method::GET, "/login", &[], None).await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "https://app.sanchay.test/login");
    let (status, headers, _) = partner.send_raw(Method::GET, "/wallet", &[], None).await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "https://app.sanchay.test/wallet");
    let (status, _, body) = partner
        .send_json(Method::GET, "/api/v1/wallet", &[], None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");

    let (status, _, body) = partner
        .send_raw(Method::GET, "/brand/login", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("Brand login"));
    assert!(String::from_utf8_lossy(&body).contains("https://app.sanchay.test/login"));

    let (status, headers, _) = partner.send_raw(Method::GET, "/partners", &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/");
    let (status, headers, _) = partner
        .send_raw(Method::GET, "/manufacturers", &[], None)
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers["location"],
        "https://partners.sanchay.test/#manufacturers"
    );
    let (status, headers, _) = partner
        .send_raw(Method::GET, "/go/consumer", &[], None)
        .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "https://app.sanchay.test");
    let (status, headers, _) = partner
        .send_raw(Method::GET, "/go/partners", &[], None)
        .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "https://partners.sanchay.test");
}

#[tokio::test]
async fn phone_otp_redirect_hides_phone_and_keeps_register_intent() {
    let app = TestApp::with_config(|cfg| {
        cfg.dev_otp_code = "123456".to_string();
    })
    .await;

    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/auth/phone/send",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(b"phone=91234+56780&intent=register".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers["location"].to_str().unwrap();
    assert_eq!(location, "/register?method=phone&verify=1");
    assert!(!location.contains("91234") && !location.contains("phone%3D"));
    let otp_cookie = set_cookie_value(&headers, "sanchay_otp_phone").expect("otp phone cookie");
    assert_eq!(otp_cookie, "%2B919123456780");

    // Without the short-lived cookie the verify page asks for a new code.
    let (status, _, body) = app
        .send_raw(Method::GET, "/register?method=phone&verify=1", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Request a new verification code"));
    assert!(!html.contains("action=\"/auth/phone/verify\""));

    // The cookie supplies the number; a forged query value is ignored.
    let cookie = format!("sanchay_otp_phone={otp_cookie}");
    let (status, _, body) = app
        .send_raw(
            Method::GET,
            "/register?method=phone&verify=1&phone=%2B910000000000",
            &[("cookie", cookie.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("action=\"/auth/phone/verify\""));
    assert!(html.contains("value=\"register\""));
    assert!(html.contains("+919123456780"));
    assert!(!html.contains("+910000000000"));

    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/auth/phone/verify",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("cookie", cookie.as_str()),
            ],
            Some(b"phone=9123456780&code=123456&name=Reg+User&intent=register".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/wallet");
    assert!(set_cookie_value(&headers, "sanchay_session").is_some());
    assert_eq!(
        set_cookie_value(&headers, "sanchay_otp_phone").as_deref(),
        Some("")
    );
    let row: (String, String, String) =
        sqlx::query_as("SELECT name, email, phone FROM customers WHERE phone = '+919123456780'")
            .fetch_one(&app.state.pool)
            .await
            .unwrap();
    assert_eq!(row.0, "Reg User");
    assert_eq!(row.1, "919123456780@phone.sanchay.invalid");
    assert_eq!(row.2, "+919123456780");
}

#[tokio::test]
async fn mobile_only_customer_earns_credit_across_purchase_paths() {
    let app = TestApp::new().await;
    let registered = app.register_manufacturer("mobile.brand@api.test").await;
    let brand_id = registered["brand"]["id"].as_i64().unwrap();
    let api_key = registered["api_key"].as_str().unwrap().to_string();
    let token = registered["token"].as_str().unwrap().to_string();
    let now = sanchay::timeutil::now_ts();
    let month = sanchay::timeutil::month_key(now);
    sqlx::query(
        "INSERT INTO budgets (brand_id, month, budget_paise, per_customer_cap_paise)
         VALUES (?, ?, 1000000, 100000)",
    )
    .bind(brand_id)
    .bind(&month)
    .execute(&app.state.pool)
    .await
    .unwrap();

    let (status, _, product) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/products",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"name": "Neem Soap", "price_paise": 40000})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "product: {product}");
    let product_id = product["product"]["id"].as_i64().unwrap();

    let (status, _, _) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/retailers/invite",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"email": "mobile.shop@api.test"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, retailer) = app
        .send_json(
            Method::POST,
            "/api/v1/retailer/auth/register",
            &[],
            Some(&json!({
                "name": "Mobile Shop",
                "email": "mobile.shop@api.test",
                "password": "RetailPass9!",
                "city": "Chennai"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "retailer: {retailer}");
    let retailer_key = retailer["api_key"].as_str().unwrap().to_string();

    let phone = "+919123456780";
    let customer_id: i64 = sqlx::query_scalar(
        "INSERT INTO customers (name, email, phone, password_hash, created_at)
         VALUES ('Mobile Buyer', '9123456780@phone.sanchay.invalid', ?, '', ?) RETURNING id",
    )
    .bind(phone)
    .bind(now)
    .fetch_one(&app.state.pool)
    .await
    .unwrap();

    // Legacy purchase endpoint accepts customer_phone without breaking email callers.
    let (status, _, legacy) = app
        .send_json(
            Method::POST,
            "/api/v1/purchases",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"customer_phone": "91234 56780", "product_id": product_id})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "legacy purchase: {legacy}");
    assert!(legacy["reward_paise"].as_i64().unwrap() > 0);

    // Manufacturer purchase endpoint resolves the same mobile number.
    let (status, _, purchase) = app
        .send_json(
            Method::POST,
            "/api/v1/manufacturer/purchases",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"customer_phone": "+91 91234 56780", "product_id": product_id})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "manufacturer purchase: {purchase}"
    );
    assert!(purchase["fee_paise"].as_i64().unwrap() > 0);

    // Retailer JSON sale accepts customer_phone.
    let (status, _, sale) = app
        .send_json(
            Method::POST,
            "/api/v1/retailer/sales",
            &[("x-api-key", retailer_key.as_str())],
            Some(&json!({
                "brand_id": brand_id,
                "product_id": product_id,
                "customer_phone": "9123456780"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "retailer sale: {sale}");
    assert_eq!(sale["customer_name"], "Mobile Buyer");

    // Retailer sell form accepts either email or mobile in one field.
    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/retailer/login",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(b"email=mobile.shop%40api.test&password=RetailPass9%21".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let retailer_session =
        set_cookie_value(&headers, "sanchay_partner_session").expect("retailer session cookie");
    let retailer_cookie = format!("sanchay_partner_session={retailer_session}");
    let form_body = format!("product_id={product_id}&customer_contact=9123456780");
    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/retailer/sell",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("cookie", retailer_cookie.as_str()),
            ],
            Some(form_body.into_bytes()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/retailer");
    let flash = set_cookie_value(&headers, "sanchay_flash").expect("sale flash");
    assert!(flash.contains("Sale%20logged"));

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM purchases WHERE customer_id = ?")
        .bind(customer_id)
        .fetch_one(&app.state.pool)
        .await
        .unwrap();
    assert_eq!(count, 4, "all four purchase paths should log a sale");

    // Missing/unknown mobile lookups return clear API errors.
    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/purchases",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"customer_phone": "9000000000", "product_id": product_id})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "customer_not_found");
    let (status, _, body) = app
        .send_json(
            Method::POST,
            "/api/v1/purchases",
            &[("x-api-key", api_key.as_str())],
            Some(&json!({"product_id": product_id})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "validation");

    // Manufacturer views use the mobile number and hide the placeholder email.
    let (status, _, body) = app
        .send_json(
            Method::GET,
            "/api/v1/manufacturer/customers",
            &[("x-api-key", api_key.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["customers"][0]["email"], "");
    assert_eq!(body["customers"][0]["phone"], phone);
    assert!(!body.to_string().contains("phone.sanchay.invalid"));

    let brand_cookie = format!("sanchay_partner_session={token}");
    let brand_headers = [("cookie", brand_cookie.as_str())];
    let (status, _, body) = app
        .send_raw(Method::GET, "/brand/customers", &brand_headers, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains(phone), "customers page missing phone");
    assert!(!html.contains("phone.sanchay.invalid"));
    let (status, _, body) = app
        .send_raw(Method::GET, "/brand/intelligence", &brand_headers, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!String::from_utf8_lossy(&body).contains("phone.sanchay.invalid"));
    let (status, _, body) = app
        .send_raw(Method::GET, "/brand/winback", &brand_headers, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!String::from_utf8_lossy(&body).contains("phone.sanchay.invalid"));

    for (path, header) in [
        ("/brand/export/customers.csv", "favourite_product,phone\n"),
        ("/brand/export/purchases.csv", "fee_paise,phone\n"),
    ] {
        let (status, _, body) = app.send_raw(Method::GET, path, &brand_headers, None).await;
        assert_eq!(status, StatusCode::OK);
        let csv = String::from_utf8_lossy(&body);
        assert!(csv.contains(phone), "{path} missing phone: {csv}");
        assert!(
            !csv.contains("phone.sanchay.invalid"),
            "{path} leaked placeholder email: {csv}"
        );
        if path.ends_with("customers.csv") {
            assert!(csv.contains(header), "customers header changed: {csv}");
        } else {
            assert!(csv.contains(header), "purchases header changed: {csv}");
        }
    }
}

#[tokio::test]
async fn google_refuses_password_accounts_and_passwordless_can_add_password() {
    let app = TestApp::new().await;

    let (status, _, _) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            &[],
            Some(&json!({
                "name": "Password Owner",
                "email": "owner@google.test",
                "password": "ExistingPass9!"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let refused = auth::find_or_create_google_customer(
        &app.state.pool,
        "google-sub-1",
        "owner@google.test",
        "Password Owner",
    )
    .await;
    assert!(
        matches!(refused, Err(auth::GoogleCustomerError::EmailUsesPassword)),
        "Google must not auto-link into an existing password account: {refused:?}"
    );

    // A new verified Google customer is created passwordless and can add a password.
    let google_customer = auth::find_or_create_google_customer(
        &app.state.pool,
        "google-sub-2",
        "new.google@google.test",
        "New Google",
    )
    .await
    .unwrap();
    assert!(google_customer.password_hash.is_empty());
    let session = auth::create_session(&app.state.pool, "customer", google_customer.id, 30)
        .await
        .unwrap();
    let cookie = format!("sanchay_session={session}");
    let (status, _, body) = app
        .send_raw(Method::GET, "/wallet", &[("cookie", cookie.as_str())], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Set password"));
    assert!(html.contains("action=\"/account/password\""));
    assert!(!html.contains("name=\"current_password\""));

    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/account/password",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("cookie", cookie.as_str()),
            ],
            Some(b"new_password=FirstPass9!".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/wallet");
    let new_session = set_cookie_value(&headers, "sanchay_session").expect("fresh session cookie");
    assert_ne!(new_session, session);
    assert!(auth::resolve_session(&app.state.pool, &session)
        .await
        .is_none());
    let stored_hash: String =
        sqlx::query_scalar("SELECT password_hash FROM customers WHERE id = ?")
            .bind(google_customer.id)
            .fetch_one(&app.state.pool)
            .await
            .unwrap();
    assert!(auth::verify_password("FirstPass9!", &stored_hash));

    let (status, _, login) = app
        .send_json(
            Method::POST,
            "/api/v1/auth/login",
            &[],
            Some(&json!({"email": "new.google@google.test", "password": "FirstPass9!"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "email/password login failed: {login}"
    );
    assert_eq!(login["customer"]["email"], "new.google@google.test");

    // Existing Google identity still resolves after a password is added.
    let again = auth::find_or_create_google_customer(
        &app.state.pool,
        "google-sub-2",
        "new.google@google.test",
        "New Google",
    )
    .await
    .unwrap();
    assert_eq!(again.id, google_customer.id);

    // A phone-only placeholder account has no verified email, so it cannot set
    // an email/password sign-in method yet.
    let phone_id: i64 = sqlx::query_scalar(
        "INSERT INTO customers (name, email, phone, password_hash, created_at)
         VALUES ('Mobile Only', '919123456781@phone.sanchay.invalid', '+919123456781', '', ?) RETURNING id",
    )
    .bind(sanchay::timeutil::now_ts())
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    let phone_session = auth::create_session(&app.state.pool, "customer", phone_id, 30)
        .await
        .unwrap();
    let phone_cookie = format!("sanchay_session={phone_session}");
    let (status, _, body) = app
        .send_raw(
            Method::GET,
            "/wallet",
            &[("cookie", phone_cookie.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Mobile sign-in"));
    assert!(!html.contains("name=\"new_password\""));
    let (status, headers, _) = app
        .send_raw(
            Method::POST,
            "/account/password",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("cookie", phone_cookie.as_str()),
            ],
            Some(b"new_password=FirstPass9!".to_vec()),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/wallet");
    let flash = set_cookie_value(&headers, "sanchay_flash").expect("mobile-only flash");
    assert!(flash.contains("Mobile-only%20accounts"));
    let hash: String = sqlx::query_scalar("SELECT password_hash FROM customers WHERE id = ?")
        .bind(phone_id)
        .fetch_one(&app.state.pool)
        .await
        .unwrap();
    assert!(hash.is_empty());
}
