# Sanchay JSON API service (manufacturers & retailers)

Sanchay exposes a JSON API for **manufacturers** (brands) and **retailers** alongside the customer API used by the mobile app. All endpoints are under `/api/v1`, exchange UTF-8 JSON, and return errors as:

```json
{ "error": "machine_code", "message": "Human readable explanation" }
```

Base URL in local development: `http://localhost:8080`. In production always use `https://`.

> All `/api/` routes accept optional post-quantum sealed request/response payloads. See [Post-quantum transport envelopes](#post-quantum-transport-envelopes).

## Two-site deployment modes

The JSON API follows the same `SANCHAY_SITE` split as the web UI:

- `all` (default): every API route is available on one host.
- `consumer`: manufacturer and retailer API paths (`/api/v1/manufacturer*`, `/api/v1/retailer*`) return `404 {"error":"not_found",...}`.
- `partners`: customer API paths (`/api/v1/auth*`, `/api/v1/wallet*`, `/api/v1/brands*`, `/api/v1/redeem*`, `/api/v1/purchases*`) return `404 {"error":"not_found",...}`.

`GET /api/v1/security/pqc` is shared and available in every mode. The UI/API sets the partner session cookie as `sanchay_partner_session` and the customer session cookie as `sanchay_session`; JSON bearer tokens are unaffected by cookie naming.

## Authentication

Two bearer-style credentials are supported, with strict principal scoping:

| Credential | How to send | Notes |
| --- | --- | --- |
| API key | `X-Api-Key: sk_brand_…` or `sk_ret_…` (also accepted as `Authorization: Bearer sk_…`) | Random 48-char suffix; stored only as a SHA-256 hash + display prefix; shown once on create/rotate. |
| Session token | `Authorization: Bearer s_…` | Returned by JSON login/register; stored only as a SHA-256 digest; expires after `SESSION_DAYS`. |

- A manufacturer API key/session can only call `/api/v1/manufacturer/*`; a retailer credential can only call `/api/v1/retailer/*`. Wrong-kind credentials return `401 invalid_api_key` / `unauthorized`.
- The existing customer API (`/api/v1/auth/*`, `/api/v1/wallet`, `/api/v1/brands`, `/api/v1/redeem`) authenticates only customer session bearer tokens.
- `POST /api/v1/purchases` authenticates a manufacturer API key (`X-Api-Key`) and remains compatible with existing POS integrations.
- Purchase logging by a manufacturer or retailer accepts a customer identified by `customer_email`, `customer_phone`, or both (at least one required). Emails are trimmed/lowercased and must be valid; phone numbers are normalised to E.164. When both are supplied, email takes precedence. The internal placeholder email used by mobile-only customer accounts is rejected; unknown customers return `404 customer_not_found`, and missing or malformed contacts return `422 validation`.
- Login has a per-account lockout (5 attempts per 15 minutes) on top of the per-IP rate limit; repeated failures return `429 rate_limited`.
- Passwords must be 8–128 characters and not all whitespace. Emails must be valid ASCII addresses up to 254 characters.

## Key management

Every brand and retailer can mint and revoke API keys. Only the plaintext returned by create/register is usable; `GET .../keys` lists metadata (`id`, `label`, `key_prefix`, `created_at`, `last_used_at`, `revoked_at`) and never returns the key or its hash.

| Method & path | Auth | Body / result |
| --- | --- | --- |
| `GET /api/v1/manufacturer/keys` | Manufacturer | `{api_keys: [...]}` |
| `POST /api/v1/manufacturer/keys` | Manufacturer | `{label?}` → `201 {id, key, key_prefix, label, hint}` |
| `POST /api/v1/manufacturer/keys/{id}/revoke` | Manufacturer | → `{revoked: true, id}`; revoked keys fail authentication immediately |
| `GET /api/v1/retailer/keys` | Retailer | `{api_keys: [...]}` |
| `POST /api/v1/retailer/keys` | Retailer | `{label?}` → `201 {id, key, key_prefix, label, hint}` |
| `POST /api/v1/retailer/keys/{id}/revoke` | Retailer | → `{revoked: true, id}` |

The brand dashboard's **Reward settings → Rotate API key** revokes all active brand keys and shows the new key once.

## Manufacturer (brand) endpoints

Registration creates the brand account, default reward rule (5% percent) and first API key. A brand account has one owner login; keys can be shared with POS/integration servers.

| Method & path | Auth | Body / notes |
| --- | --- | --- |
| `POST /api/v1/manufacturer/auth/register` | — | `{name, email, password}` → `201 {token, api_key, api_key_hint, brand}`; `409 email_taken`, `422 validation` |
| `POST /api/v1/manufacturer/auth/login` | — | `{email, password}` → `{token, brand}`; `401 invalid_credentials`, `429 rate_limited` |
| `GET /api/v1/manufacturer/me` | Manufacturer | `{brand, reward_rule, current_month, budget}`; budget is `null` until set |
| `GET /api/v1/manufacturer/overview` | Manufacturer | Monthly/current totals: `budget_paise`, `rewards_issued_paise`, `budget_remaining_paise`, `fees_month_paise`, `fees_total_paise`, reward/purchase counts, retailer sales/owed/paid/active counts, `overdue_flagged` |
| `GET /api/v1/manufacturer/products` | Manufacturer | `{products: [{id, name, price_paise, active, created_at}]}` |
| `POST /api/v1/manufacturer/products` | Manufacturer | `{name, price_paise}` (1–120 chars; 1–100,000,000 paise) → `201 {product}` |
| `POST /api/v1/manufacturer/products/{id}/toggle` | Manufacturer | Pauses/resumes own product → `{product}`; cannot touch another brand's product |
| `GET /api/v1/manufacturer/purchases` | Manufacturer | `?limit=1..200` (default 50) → `{purchases: [...]}` with customer, product, reward, fee, retailer channel |
| `POST /api/v1/manufacturer/purchases` | Manufacturer | `{customer_email?, customer_phone?, product_id}` (at least one contact; email wins if both) → `201 {purchase_id, reward_paise, fee_paise, skipped}`; same logic as `POST /api/v1/purchases` |
| `GET /api/v1/manufacturer/retailers` | Manufacturer | `{retailers: [...], totals: {owed_paise, paid_paise, links_count}}`; each link includes terms, status, attributed sales and owed/paid |
| `POST /api/v1/manufacturer/retailers/invite` | Manufacturer | `{email, commission_kind?, commission_value?, bonus_threshold_paise?, bonus_paise?}` → `201 {linked_now, retailer_name, link}`; omitted terms use brand defaults. Existing retailer accounts link immediately; otherwise pending until that email registers |
| `GET /api/v1/manufacturer/retailers/{id}` | Manufacturer | Own link only → `{link, sales, earnings, payouts}` |
| `POST /api/v1/manufacturer/retailers/{id}/terms` | Manufacturer | `{commission_kind, commission_value, bonus_threshold_paise?, bonus_paise?}` → `{link}`; edits apply to new sales only |
| `POST /api/v1/manufacturer/retailers/{id}/status` | Manufacturer | `{status: "active" \| "paused"}` → `{link}`; paused links reject retailer sales |
| `POST /api/v1/manufacturer/retailers/{id}/payout` | Manufacturer | `{reference, note?}` → `201 {payout_id, amount_paise, earnings_paid_count, reference, note}`; settles all owed earnings for that brand+retailer. `404 not_found`, `409 invitation_pending/nothing_owed`, `422 validation` |
| `GET /api/v1/manufacturer/intelligence` | Manufacturer | Full intelligence report: `model` (churn algorithm, version, `trained_at`, `samples`, `threshold`, `metrics`, `feature_weights`, `fallback`), `portfolio`, `customers` (churn probability, risk band, segment, CLV, next-purchase, `orders_per_month`, `predicted_orders_90d`, `predicted_spend_90d_paise`, `favourite_share_pct`, `winback_overdue`), `segments`, `budget_forecast`, `response_model` (weekly ridge sales forecast metrics, `evaluation`, `fallback`, `reward_elasticity`, `reward_elasticity_learned`, weekly forecast), `budget_plan` (health low/high/balanced/unset, action, recommended budget/cap/win-back amounts, 30/90-day sales forecast, projected spend/fees/ROAS, win-back lift/net, reasons), `products` (30/90-day units, unique/repeat buyers, frequency, growth, top buyers and 30-day demand forecast), `winback_plan` (policy with honest fallback fields, cadence limits, eligible/suppressed counts, per-customer decisions with expected/net value and reasons), `product_affinity`, `anomalies`, `recommendations`. Loads the latest persisted models, retrains stale ones, or trains on first use |
| `POST /api/v1/manufacturer/intelligence/retrain` | Manufacturer | Retrains and persists new versions of all three models (churn, sales response, win-back reactivation) transactionally → `{retrained: true, model, response_model, winback_model}`; writes an audit entry |
| `POST /api/v1/manufacturer/intelligence/apply-budget` | Manufacturer | Recomputes the report and applies `budget_plan`: writes this month's budget + per-customer cap and updates the brand's fixed win-back reward → `{applied: true, plan}`; writes an audit entry |
| `POST /api/v1/manufacturer/winback/run` | Manufacturer | Runs the brand-scoped hybrid win-back sweep (ML value + cadence guards, budget/cap guardrails) → `{ran: true, summary: {pairs_checked, overdue, issued, already_rewarded, skipped_budget, skipped_cap, suppressed_cooldown, suppressed_frequency, suppressed_value, issued_paise, cleared, description}}`; writes an audit entry |
| `GET /api/v1/manufacturer/customers` | Manufacturer | `?q=&segment=&risk=&limit=1..500` (default 100) → `{total, returned, customers: [...]}`; fields match the report's customer insights (`customer_id`, `name`, `email`, `segment`, `risk_band`, `churn_probability`, `total_spend_paise`, `balance_paise`, `predicted_next_days`, `clv_paise`, ...) |
| `POST /api/v1/manufacturer/customers/adjust` | Manufacturer | `{customer_id, delta_paise, reason}` (positive credits, negative debits; `delta_paise: 0` or balance below zero rejected) → `{customer_id, delta_paise, balance_paise}`. `404 customer_not_found`, `422 invalid_amount/amount_too_large/insufficient_balance`. Append-only `adjusted` ledger entry, separate from reward budget and platform fees |
| `GET /api/v1/manufacturer/fees` | Manufacturer | `{fee_bps, totals: {reward_count, reward_paise, fee_paise}, monthly: [{month, reward_count, reward_paise, fee_paise}], recent: [{created_at, created_at_iso, customer, source, reward_paise, fee_bps, fee_paise}]}` (last 24 months, latest 100 rewards) |
| `GET /api/v1/manufacturer/audit` | Manufacturer | `?limit=1..500` (default 100) → `{entries: [{id, actor_kind, actor_id, action, summary, metadata, created_at, created_at_iso}]}` newest first, brand-scoped |

Commission terms: `commission_kind` is `"percent"` (basis points, e.g. `300` = 3%, max `10000`) or `"fixed"` (paise per attributed sale, max 1,000,000,000). Optional monthly bonus requires both `bonus_threshold_paise` (1–10,000,000,000) and `bonus_paise` (1–1,000,000,000), or both zero. Retailer earnings are obligations separate from the customer reward budget and never reduce it.

### Intelligence model lifecycle and honest fallback

- **Freshness:** persisting models are reused only while younger than 24 hours (`MODEL_MAX_AGE_SECS` in `src/intelligence.rs`); otherwise `GET .../intelligence` retrains and stores a new version. All three artifacts are versioned per brand in `ml_models` and stored with transactional inserts. `POST .../intelligence/retrain` forces all three.
- **Churn (`model`):** `algorithm` is `logistic_regression_sgd_v1` when trained, or `heuristic_fallback_v1` with `fallback: true` and empty/None metrics when history is too thin. `ModelMetrics` fields (`accuracy`, `precision`, `recall`, `f1`, `auc`, `positive_rate`) are `null` when not evaluated — never filled with fabricated values.
- **Sales response (`response_model`):** ridge autoregression with lagged reward-spend regressors. `evaluation` is `"time_ordered_holdout"` (chronological holdout), `"in_sample"` (too few weeks for a holdout), or `"none"` (fallback). `fallback: true` means the weekly history is too thin and the forecast/error figures are a conservative prior, not a learned backtest. `reward_elasticity` is the reward-spend elasticity of sales and `reward_elasticity_learned` is `false` while it is the 0.30 prior.
- **Win-back (`winback_plan.policy`):** fields are `algorithm`, `version`, `trained_at`, `outcomes_observed`, `outcomes_reactivated`, `empirical_success_pct`, `uplift_odds`, `reward_elasticity`, `reward_elasticity_learned`, `fallback`, plus the configured `cooldown_days`, `max_per_180_days`, `max_per_run` and sweep counts. With fewer than 5 observed win-back outcomes the artifact reports `algorithm: "empirical_bayes_prior_v1"`, `fallback: true` and a conservative 35% reactivation / 1.35× uplift prior (raw counts still shown in `outcomes_observed` / `outcomes_reactivated`); once at least 5 outcomes exist it reports `algorithm: "empirical_bayes_uplift_v1"` and the shrunk empirical rate. All decisions and sweeps are scoped to the authenticated brand.

## Retailer endpoints

Registering with an email that has pending brand invitations automatically activates them and returns `joined_brands`. Registration also creates the retailer's first API key.

| Method & path | Auth | Body / notes |
| --- | --- | --- |
| `POST /api/v1/retailer/auth/register` | — | `{name, email, password, phone?, city?}` → `201 {token, api_key, api_key_hint, retailer, joined_brands}`; `409 email_taken`, `422 validation` |
| `POST /api/v1/retailer/auth/login` | — | `{email, password}` → `{token, retailer}` |
| `GET /api/v1/retailer/me` | Retailer | `{retailer}` |
| `GET /api/v1/retailer/overview` | Retailer | `{retailer_id, overview}` with month totals, owed/paid, linked brand cards, recent sales/earnings/payouts |
| `GET /api/v1/retailer/brands` | Retailer | `{month, brands: [...]}`; each linked brand includes status, commission terms, bonus terms, month sales, owed and (for active links) active products |
| `GET /api/v1/retailer/sales` | Retailer | `?limit=1..200` (default 50) → `{sales: [...]}` with brand/customer/product/commission |
| `POST /api/v1/retailer/sales` | Retailer | `{brand_id, product_id, customer_email?, customer_phone?}` (at least one contact; email wins if both) → `201 {purchase_id, customer_name, product_name, amount_paise, commission_paise, bonus_paise, month_sales_paise, bonus_threshold_paise, bonus_earned}`. Errors: `403 not_linked`, `404 not_found/customer_not_found`, `422 validation` |
| `GET /api/v1/retailer/earnings` | Retailer | `?status=owed\|paid\|all&limit=1..200` (default 100) → `{earnings: [...], totals: {owed_paise, paid_paise}}` |
| `GET /api/v1/retailer/payouts` | Retailer | `?limit=1..200` (default 50) → `{payouts: [{id, brand_id, brand_name, amount_paise, reference, note, created_at, created_at_iso}]}` |

An attributed sale logs a purchase for the customer at that brand (reward rules still apply, subject to budget/cap), records the retailer commission (or fixed fee), and awards the monthly volume bonus once per calendar month when cumulative attributed sales cross the threshold. Only active links can sell; a brand or product from another brand is rejected (`403 not_linked` / `404 not_found`).

## Post-quantum transport envelopes

Sanchay adds an optional application-layer post-quantum envelope on top of HTTPS for both the new API and the existing `/api/` routes.

- **Algorithm:** hybrid `X25519 + ML-KEM-768` KEM (`pqc-kem` crate, `hybrid` + `aead-wrap` features) with `XChaCha20-Poly1305` AEAD. Both the classical and lattice shared secrets must be broken to recover the key.
- **Published key:** `GET /api/v1/security/pqc` (no auth) returns:

```json
{
  "algorithm": "X25519+ML-KEM-768",
  "aead": "XChaCha20-Poly1305",
  "key_id": "pqc_…",
  "public_key": { "...": "pqc-kem HybridPublicKey JSON" },
  "public_key_hex": "<2432 hex chars = canonical 1216-byte hybrid public key>",
  "request_context": "sanchay-api-request-v1",
  "response_context": "sanchay-api-response-v1",
  "request_header": "X-Sanchay-PQC: sealed",
  "response_header": "X-Sanchay-PQC-Response-Key: <hex of canonical 1216-byte hybrid public key>",
  "aad_format": "<METHOD> <path> (query string excluded)",
  "envelope_shape": { "...": "metadata example" }
}
```

### Sealing a request

1. `GET /api/v1/security/pqc`. Check `key_id` matches the server key you intend to use (pin or compare out-of-band if your threat model requires it).
2. Optional but recommended for response confidentiality/forward secrecy: generate a fresh hybrid keypair on the client for this request and keep the private key locally. Send its canonical public key as hex in `X-Sanchay-PQC-Response-Key`.
3. Serialise your normal JSON body to bytes. Compute:

   ```text
   aad      = "<METHOD> <path>"          e.g. "POST /api/v1/manufacturer/products"
   context  = "sanchay-api-request-v1"
   envelope = seal_hybrid(&mut OsRng, server_public_key, context, aad, plaintext)
   ```

   `aad` uses the request path only (no query string). The `pqc-kem` `SealedBox` contains `kem_algorithm`, `suite`, `kem_ct`, `nonce`, `ciphertext` (base64url fields).
4. Send:

   ```http
   POST /api/v1/manufacturer/products HTTP/1.1
   Host: localhost:8080
   Content-Type: application/json
   X-Api-Key: sk_brand_…
   X-Sanchay-PQC: sealed
   X-Sanchay-PQC-Response-Key: <optional ephemeral public key hex>

   { "pqc_envelope": { "algorithm": "X25519+ML-KEM-768", "aead": "XChaCha20-Poly1305", "key_id": "pqc_…", "sealed": { … } } }
   ```

   The server also accepts `{"pqc_envelope": { …sealed box fields… }}` or a bare sealed box inside `pqc_envelope`. The plaintext must be valid JSON for the target route.

### Opening a sealed response

If `X-Sanchay-PQC-Response-Key` was supplied and valid, the response has `X-Sanchay-PQC: sealed` and its JSON body is the full envelope produced by `seal_hybrid` to your ephemeral public key:

```json
{
  "algorithm": "X25519+ML-KEM-768",
  "aead": "XChaCha20-Poly1305",
  "key_id": "pqc_…",
  "sealed": { "kem_algorithm": "…", "suite": "…", "kem_ct": "…", "nonce": "…", "ciphertext": "…" }
}
```

Open it with `open_hybrid(&client_keypair, &sealed_box, "sanchay-api-response-v1", aad)`. The plaintext is the same JSON the unsealed endpoint would have returned (with the real HTTP status code on the outer response).

### Failure behaviour

| Condition | Response |
| --- | --- |
| Malformed JSON body with `X-Sanchay-PQC: sealed` | `400 invalid_pqc_envelope` |
| Unknown/mismatched `key_id`, wrong key, tampered ciphertext, wrong context, wrong/replayed method/path (AAD) | `400 pqc_decryption_failed` |
| `X-Sanchay-PQC-Response-Key` is not canonical 1216-byte hybrid public key hex | `400 invalid_pqc_response_key` |
| Sealed request body exceeds 160 KiB overall limit | `413 payload_too_large` |

Unsealed requests continue to work unchanged. Envelope transport requires TLS in production; it is an additional defence against future quantum cryptanalysis of recorded traffic and against application-layer plaintext capture in proxies/logs, not a replacement for TLS.

### Rust client sketch

```rust
use pqc_kem::aead_wrap::{open_hybrid, seal_hybrid, SealedBox};
use pqc_kem::fips203::HybridKemKeypair;
use pqc_kem::HybridPublicKey;
use rand::rngs::OsRng;

let aad = b"POST /api/v1/manufacturer/products";
let request = seal_hybrid(
    &mut OsRng,
    &server_public_key,       // HybridPublicKey parsed from public_key_hex
    b"sanchay-api-request-v1",
    aad,
    serde_json::to_vec(&payload)?.as_slice(),
)?;
let body = serde_json::json!({ "pqc_envelope": request });

// Response sealing with a per-request ephemeral keypair:
let (client_keypair, client_public_hex, _) = /* generated via HybridKemKeypair::generate(&mut OsRng) + to_bytes() */;
// Send client_public_hex in X-Sanchay-PQC-Response-Key, then:
let sealed: SealedBox = serde_json::from_value(response_json["sealed"].clone())?;
let plaintext = open_hybrid(
    &client_keypair,
    &sealed,
    b"sanchay-api-response-v1",
    aad,
)?;
```

## Customer API (unchanged for mobile)

The existing Android customer API remains compatible:

| Method & path | Auth | Body / notes |
| --- | --- | --- |
| `POST /api/v1/auth/register` | — | `{name, email, password}` → `201 {token, customer}` |
| `POST /api/v1/auth/login` | — | `{email, password}` → `{token, customer}` |
| `GET /api/v1/wallet` | Customer bearer | `{wallet: [{brand_id, brand_name, slug, balance_paise, recent: [...]}]}` |
| `GET /api/v1/brands` | Customer bearer | `{brands: [...]}` |
| `GET /api/v1/brands/{id}` | Customer bearer | `{brand, balance_paise, products}` |
| `POST /api/v1/redeem` | Customer bearer | `{brand_id, product_id, credits_paise}` → redemption result |
| `POST /api/v1/purchases` | Manufacturer `X-Api-Key` | `{customer_email?, customer_phone?, product_id}` (at least one contact; email wins if both) → `201 {purchase_id, reward_paise, fee_paise, skipped}` |

## Account password changes

Brand, retailer and customer web accounts can change their password from their dashboard (brand `/brand/settings`, retailer `/retailer/earnings`, customer `/wallet`). The form posts `current_password` and `new_password` to `/brand/password`, `/retailer/password` or `/account/password` respectively; the current password is verified, the policy (8–128 characters) is enforced, all existing sessions for the account are revoked, and a fresh session is issued to the browser that made the change. Brand password changes are also written to the brand audit trail.

Customer accounts created through Google or mobile sign-in have no password. A passwordless customer with a real email (for example a Google-created account with its verified email) can set a first password from the wallet's **Account security** card by posting only `new_password` to `/account/password`; the policy is enforced and all existing sessions are revoked before a fresh session is issued. Mobile-only customer accounts that use the internal placeholder email cannot set a password until they have a real email. Accounts that already have a password cannot use the first-password path and must supply `current_password`.

## Health and readiness

| Method & path | Auth | Response |
| --- | --- | --- |
| `GET /healthz` | — | `200 ok` plain text liveness probe |
| `GET /readyz` | — | `200 {status: "ready", database: "ok", schema: "ok", version}` when SQLite is reachable and all required tables exist; `503 {status: "not_ready", ...}` otherwise |

## Rate limits and content limits

- `/api/*`: 600 requests per minute per client IP (in-process bucket); returns `429 rate_limited` with `Retry-After`.
- Web auth pages (`/login`, `/register`, `/brand/login`, `/retailer/login` and their register forms): 60 requests per minute per IP.
- Login handlers (web and API) also enforce a per-account lockout of 5 failed attempts per 15 minutes.
- Request bodies are limited to 160 KiB; requests time out after 20 seconds.
- Every response includes strict security headers and `Cache-Control: no-store`.

## Quick `curl` examples

```bash
# Public post-quantum key bundle
curl -s localhost:8080/api/v1/security/pqc | jq '{algorithm, aead, key_id}

# Manufacturer login (demo brand after seeding, or an account created via auth/register)
MFR=$(curl -s -X POST localhost:8080/api/v1/manufacturer/auth/login \
  -H 'content-type: application/json' \
  -d '{"email":"hello@maltandmoss.in","password":"demo1234"}')
MFR_KEY=$(curl -s -X POST localhost:8080/api/v1/manufacturer/keys \
  -H "Authorization: Bearer $(echo "$MFR" | jq -r .token)" \
  -H 'content-type: application/json' -d '{"label":"pos"}' | jq -r .key)

curl -s localhost:8080/api/v1/manufacturer/overview -H "X-Api-Key: $MFR_KEY" | jq
curl -s -X POST localhost:8080/api/v1/manufacturer/products \
  -H "X-Api-Key: $MFR_KEY" -H 'content-type: application/json' \
  -d '{"name":"Monsoon Blend","price_paise":45000}' | jq

# Retailer login (demo retailer after seeding)
RET=$(curl -s -X POST localhost:8080/api/v1/retailer/auth/login \
  -H 'content-type: application/json' \
  -d '{"email":"hello@greenleafgrocers.in","password":"demo1234"}')
RET_KEY=$(curl -s -X POST localhost:8080/api/v1/retailer/keys \
  -H "Authorization: Bearer $(echo "$RET" | jq -r .token)" \
  -H 'content-type: application/json' -d '{"label":"counter"}' | jq -r .key)

curl -s localhost:8080/api/v1/retailer/brands -H "X-Api-Key: $RET_KEY" | jq
```

> The seeded demo brands/retailers have API keys created with hashed storage only; the plaintext is not recoverable. Log in and mint a fresh key as above (or use the brand dashboard's rotate button).
