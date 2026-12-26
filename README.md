# Sanchay

**Brand-locked rewards, win-backs and a retailer channel for manufacturers.**

Sanchay gives a brand a small, sharp desk to run its own rewards programme: issue credits out of a monthly budget you control, keep them locked to your brand, track the platform fee owed on every reward, and let an automatic win-back engine pull quiet customers back with a fixed reward — with a plain-language reason for every flag.

It also runs a **retailer channel**: invite retail shops by email on per-link commission terms (percent or fixed, plus an optional monthly volume bonus), attribute counter sales to a brand product and customer, track commissions owed vs paid, and record payouts with a reference. Brands get a manufacturer JSON API; retailers get their own login desk and JSON API.

Customers get one quiet place to see balances across brands, mobile web and native Android — each brand's credits separate, never pooled, only spendable where they were earned.

- **Backend:** Rust (Axum 0.8), SQLite (SQLite only — no external database server), server-rendered Askama templates, self-hosted Fraunces + Instrument Sans + Bricolage Grotesque, light "Pressroom Ledger" theme only.
- **Brand desk:** professional desktop web dashboard (overview, purchases, products, win-back, customers, intelligence, platform fees, audit trail, settings, retailers, CSV exports).
- **Retailer desk:** desktop web dashboard for linked shops (overview, attributed sales, earnings, payouts).
- **Customer app:** mobile-first web app plus a native Kotlin / Jetpack Compose Android app.
- **Security:** hashed sessions/API keys, Argon2id, strict CSP/security headers, CSRF origin checks, HTTPS enforcement, rate limiting/lockout, body limits/timeouts, and **hybrid post-quantum sealed envelopes** (`X25519 + ML-KEM-768` + XChaCha20-Poly1305) on the API.
- **Intelligence core:** pure-Rust machine learning on each brand's purchase history — churn propensity (hybrid rule + trained logistic model), RFM k-means segmentation, CLV/next-purchase forecasts, weekly sales-response forecasting, learned budget/cap/win-back recommendations, product demand and purchase-frequency forecasts, win-back reactivation/uplift scoring, budget run-rate forecasting, product affinity and anomaly detection — persisted per brand in SQLite.
- **API service:** documented JSON APIs for manufacturers and retailers, plus the existing customer API, in [`docs/API.md`](docs/API.md).
- **Deployment:** single Docker image / `docker compose`, plus GitHub Actions for backend checks and the Android debug APK.

---

## Quick start

Requirements: Rust stable (edition 2021). Nothing else — SQLite is embedded.

```bash
./scripts/setup.sh     # copies .env.example to .env if missing, prints next steps
cargo run              # http://localhost:8080 (consumer site at /, partner site at /partners)
```

On first run the empty SQLite file is created, migrations run, and demo data is seeded automatically (`SEED_ON_EMPTY=true`).

### Two-site split (consumer wallet · partner desk)

Sanchay is built as two front doors on one ledger:

- **Consumer site** — landing, customer register/login (email, Google when configured, mobile OTP when configured), wallet, Explore and redeem.
- **Partner site** — landing, brand and retailer login/register, desks, and the manufacturer/retailer JSON APIs.

`SANCHAY_SITE` chooses the deployment shape:

| `SANCHAY_SITE` | What the process serves |
| --- | --- |
| `all` (default) | Both sites on one host: consumer landing at `/`, partner landing at `/partners`; brand/retailer routes at `/brand/*`, `/retailer/*`; consumer routes at `/login`, `/wallet`, `/shop/*`. |
| `consumer` | Only the consumer site. Partner paths (`/brand*`, `/retailer*`, `/partners`, `/manufacturers`, `/retailers`, `/api/v1/manufacturer*`, `/api/v1/retailer*`) are hidden: browser GET/HEAD requests redirect to `PARTNER_SITE_URL` when set (otherwise 404), API calls return 404 JSON. |
| `partners` | Only the partner site. Consumer paths (`/login`, `/register`, `/wallet`, `/shop*`, `/account*`, `/logout`, `/auth/phone*`, customer `/api/v1/*`) are hidden the same way using `CONSUMER_SITE_URL`. |

Set `CONSUMER_SITE_URL` and `PARTNER_SITE_URL` (public origins, no trailing slash) so cross-site links and redirects point at the other deployment. `/go/consumer` and `/go/partners` redirect to those origins. Brand/retailer sessions use the separate `sanchay_partner_session` cookie; customers keep `sanchay_session`, so both can coexist on one host in `all` mode. Separate deployments must share one database (SQLite on a shared persistent volume) because accounts, sessions and credits live there. `/healthz`, `/readyz`, `/static/*`, `/auth/google/*` and `/api/v1/security/pqc` stay reachable on both sites.

### Sign-in options (Google · Email · Mobile)

Email + password works out of the box. Google and mobile-number sign-in stay hidden until configured; no credentials are committed to the repository. Set these in `.env` or your hosting provider's environment:

| Variable | Purpose |
| --- | --- |
| `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` | Google OAuth 2.0 **Web application** client. Add `https://<your-domain>/auth/google/callback` (and `http://localhost:8080/auth/google/callback` for local use) to Authorised redirect URIs. |
| `PUBLIC_BASE_URL` | Public origin behind a proxy, e.g. `https://sanchay.example`. Used to build the callback URL; defaults to the request host. |
| `SMS_PROVIDER=twilio`, `TWILIO_ACCOUNT_SID`, `TWILIO_AUTH_TOKEN`, `TWILIO_FROM_NUMBER` | Mobile OTP delivery for the customer portal through Twilio (E.164 sender, e.g. `+14155550123`). |
| `SANCHAY_DEV_OTP=true` (+ optional `SANCHAY_DEV_OTP_CODE`, default `123456`) | **Local development only**: accepts a fixed OTP and sends no SMS. Never enable in production. |

How it behaves:

- **Google**: authorisation-code flow with PKCE (S256) and a single-use state stored hashed in `oauth_states` and bound to an `HttpOnly` cookie. Customers are matched by verified Google email or created on first sign-in (verified email required). An existing customer account that already has a password is refused with a message to use email + password instead — Google is never silently linked into a password account. Brand and retailer portals only sign in existing accounts whose verified email matches.
- **Mobile (customer portal)**: numbers are normalised to E.164 (10-digit Indian numbers gain `+91`). A 6-digit code is stored only as a salted SHA-256 hash, expires in 10 minutes, allows 5 attempts, and is rate-limited. The phone number is carried between the code request and verification in an `HttpOnly` cookie rather than in the redirect URL. Mobile-only customers get a reserved placeholder email internally; it is hidden from the UI, JSON API and CSV exports, and their mobile number is used wherever a customer contact is shown.
- **Adding methods**: customer accounts created with Google (or otherwise passwordless) can set a first password from **Wallet → Account security** when they have a real email; the new password policy is enforced and other sessions are signed out. Mobile-only accounts need a verified email before email/password sign-in can be added. Until a password is set, password login explains that the account uses Google or mobile sign-in.
- **Customer lookup**: brand purchase logging and retailer Sell (web forms and JSON purchase APIs) accept a customer email or mobile number; numbers are normalised to E.164. Dashboards, win-back and intelligence show whichever contact the customer has; purchases and customers CSV exports include a separate `phone` column and leave the internal placeholder email blank.

If `GOOGLE_*` or Twilio variables are missing, the corresponding buttons are hidden and direct hits to `/auth/google/start` redirect with an explanatory message instead of erroring.

### Demo logins

Every demo account uses the password **`demo1234`**.

| Where | URL | Accounts |
| --- | --- | --- |
| Brand desk | `/brand/login` | `hello@maltandmoss.in`, `hello@auricbotanicals.in`, `hello@peppertrail.in` |
| Retailer desk | `/retailer/login` | `hello@greenleafgrocers.in` (featured), `hello@sundaramprovisions.in`, `hello@cauverynaturals.in`, `hello@thespiceshelf.in`, `hello@lotusapothecary.in` |
| Customer web | `/login` | `meera.nair@example.com` (featured), `aarav.sharma@example.com`, and 48 more at `first.last@example.com` |

**Meera Nair** is the featured customer: a loyal Malt & Moss coffee buyer with credits to spend, lapsing at Auric Botanicals (flagged overdue with a win-back reward waiting), and a regular at Pepper Trail.

### What the seed creates

- **3 brands** with products, reward rules, budgets and win-back settings:

  | Brand | Reward rule | Monthly budget | Per-customer cap | Win-back | Credit expiry |
  | --- | --- | --- | --- | --- | --- |
  | Malt & Moss (coffee) | 10% of price | ₹60,000 | ₹400 | ₹75 | 180 days |
  | Auric Botanicals (skincare) | ₹40 fixed | ₹40,000 | ₹300 | ₹50 | 90 days |
  | Pepper Trail (spices) | 7.5% of price | ₹25,000 | ₹250 | ₹60 | 365 days |

- **50 customers** across five deterministic buying profiles (loyal, regular, lapsing, new, dormant).
- **5 retailers** linked to brands on seeded terms with monthly volume bonuses, attributed sales, commission/bonus earnings and recorded payouts (including a pending invitation for a new shop email).
- **~6 months of history**: 821 purchases (300 attributed to retailers) and redemptions flowing through the real reward, budget, fee, ledger and retailer-earnings code, six monthly budget rows per brand, some credit expiry, and a first win-back run — so the dashboards, wallet and win-back desk look alive on day one.
- Seeded API keys are minted and hashed at seed time; the plaintext is not retained. Log in and rotate/create a key to get a fresh secret (see `docs/API.md`).

---

## Repository layout

```
src/
  main.rs        entry point, daily scheduler (hybrid win-back + model refresh + expiry), PQC key init
  lib.rs         AppState (DB pool, config, rate limiter, PQC key)
  routes/
    mod.rs       security headers, CSRF guard, HTTPS redirect, rate limit, site guard, extractors
    brand.rs     brand dashboard (overview, purchases, products, settings, keys)
    brand_intelligence.rs  intelligence, customers & adjustments, fees, audit, CSV exports
    brand_retailers.rs  brand retailer programme screens
    retailer.rs  retailer dashboard (overview, sell, earnings)
    customer.rs  customer mobile web app
    api.rs       existing customer JSON API + /api/v1/purchases
    api_service.rs  manufacturer & retailer JSON API + PQC envelope middleware
    static_assets.rs  embeds CSS, fonts and icons in the binary
  rewards.rs     reward calculation, budget + cap guardrails, purchase logging, redeem
  retailers.rs   invitations, terms, attributed sales, commissions, bonuses, payouts
  ledger.rs      append-only credit ledger, balance, platform fee recording
  expiry.rs      FIFO lot expiry sweep
  churn.rs       Features, ChurnModel trait, GapRuleModel (+ unit tests)
  intelligence.rs  trained churn, sales-response, win-back, demand/frequency, segments, budget plan, affinity, anomalies
  audit.rs       append-only brand audit trail helper
  winback.rs     overdue check, value/cadence guards + automatic win-back issuance
  auth.rs        Argon2id passwords, hashed sessions/API keys, limiter, validation, identity linking
  oauth.rs       Google OAuth (PKCE), mobile OTP hashing/verification, Twilio SMS sender
  pqc.rs         hybrid X25519 + ML-KEM-768 + XChaCha20-Poly1305 seal/open
  seed.rs        deterministic demo data
  cookies.rs     dependency-free cookie + flash helpers
  money.rs       paise <-> rupee parsing/formatting (Indian grouping)
  timeutil.rs    unix-second date helpers
migrations/      SQLite schema (0001_init, 0002_retailers, 0003_security, 0004_intelligence_audit)
templates/       Askama templates — consumer landing, partner landing, brand desk, retailer desk, mobile web
static/          Pressroom Ledger CSS (theme.css over app.css), icons sprite, small progressive-enhancement script, Firebase telemetry snippet, self-hosted fonts, SVG mark/favicon
docs/API.md      manufacturer, retailer, customer and PQC API reference
SECURITY.md      security controls, PQC protocol and production checklist
tests/           integration tests against real temporary SQLite DBs
android/         native Kotlin + Compose customer app (Gradle project)
.github/workflows/  backend CI + Android APK build
Dockerfile, docker-compose.yml
```

---

## Feature checklist

**Brand desk**
- Email/password accounts, Argon2id hashing, digest-only server-side sessions, HttpOnly `SameSite=Lax` cookies (Secure over HTTPS), strict Origin/Referer/Sec-Fetch-Site checks on state-changing requests, login lockout and rate limiting.
- **Overview**: monthly reward budget used/remaining with a progress meter and low-budget warning, rewards issued this month, platform fees owed this month and all-time, retailer channel stats and a retailer column on purchases, latest purchases, recent brand notices, win-back summary and current rule in plain words.
- **Purchases**: log a purchase against a customer + product; the reward is computed and issued in the same transaction; every row shows cash amount, credits applied, reward, fee and retail channel attribution.
- **Products**: add products, pause/resume them.
- **Retailers**: invite a shop by email with per-link percent-basis-point or fixed-paise commission plus optional monthly volume bonus; edit terms for future sales, pause/resume, inspect sales/earnings, and record payouts with reference + note that settle all owed earnings for that brand+retailer.
- **Reward settings**: percent (basis points, accepts `7.5`) or fixed (rupees) rule, monthly budget, per-customer monthly cap, fixed win-back reward, credit expiry days, and retailer programme defaults. Shows only the active API key prefix and has a **Rotate API key** button (new key shown once; old keys revoked).
- **Win-back**: overdue customers with the model's risk score, days since last purchase, usual gap and the plain-English reason; learned win-back policy card (uplift, success rate, cooldown/frequency limits, eligible vs suppressed counts), per-customer model verdict (eligible, cooldown, frequency cap, below value bar) with expected value and net after reward, current budget-fit plan with **Apply recommended plan**, status per customer (sent, or waiting on budget / cap / next run), table of win-back rewards sent and **Run check now** button.
- **Intelligence**: churn model card (algorithm, version, training samples, AUC/accuracy/precision/recall/F1 and tuned threshold, logistic feature weights), portfolio metrics, sales-response forecast card (next 30/90-day sales, MAPE, MAE, R², confidence and learned reward economics), **budget autopilot** plan (low/high/balanced verdict, exact recommended budget/cap/win-back amounts, projected reward spend, platform fees, ROAS and win-back lift, reasons, one-click apply), product demand and frequency table (units, buyers, repeat buyers, orders/buyer, frequency, revenue, share, growth, 30-day forecast and top buyers), win-back decision list, budget run-rate forecast, RFM segments, top-risk customers, product affinity pairs, anomaly alerts and prioritised recommendations; **Retrain model** button retrains all three learned models.
- **Customers**: searchable customer list (name, email/mobile, segment, risk band) with segment, churn-risk band, spend, brand balance, predicted next purchase and CLV, plus **manual credit adjustment** (credit or debit with a reason) recorded as an append-only `adjusted` ledger row — separated from the reward budget and platform fees.
- **Platform fees**: fees owed at the configured rate (`PLATFORM_FEE_BPS`), totals, monthly breakdown with effective rate and recent fee records.
- **Audit trail**: append-only log of consequential brand actions (settings, API keys, products, purchases, win-backs, retailer terms/status/payouts, manual adjustments, model retraining, password changes).
- **CSV exports**: purchases, customers and platform fees (`/brand/export/{purchases,customers,fees}.csv`).
- **Settings**: programme configuration plus **Change password** (verifies current password, revokes every other session and issues a fresh session for this browser).
- New brand sign-up (`/brand/register`) and a 30-day session with logout.

**Retailer desk**
- Register (`/retailer/register`) or log in (`/retailer/login`); registering with an invited email automatically activates pending brand links. 30-day session, logout, CSRF/rate-limit/lockout protections.
- **Overview**: total owed vs paid, this month's attributed sales and earnings, linked brand cards with terms, month sales, bonus status and product list.
- **Sell**: record an attributed sale by picking a linked active brand, one of its active products and an existing customer email. The sale logs a customer purchase and issues commission (and monthly bonus when the volume threshold is reached).
- **Earnings**: ledger of commission and bonus entries with owed/paid status, payout references and totals.

**Security & cryptography**
- Passwords: Argon2id with per-password salts; constant-work dummy verify for unknown login emails.
- Sessions & API keys: only SHA-256 domain-separated digests are stored. API keys are `sk_brand_…` / `sk_ret_…`, listed only by prefix, revocable, and scoped to their principal.
- Sign-in hardening: Google sign-in refuses existing password accounts instead of auto-linking; passwordless customers can set a first password from the wallet; mobile OTP keeps the phone number in an `HttpOnly` cookie rather than the redirect URL; customer lookup supports normalised E.164 mobile numbers while hiding the internal placeholder email from UI, JSON and CSV output.
- Headers on every response: strict CSP (`script-src 'self'` plus a deliberate pinned Firebase SDK/Analytics allowlist for telemetry; no inline scripts or styles), `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, Referrer-Policy, Permissions-Policy, COOP/CORP, `Cache-Control: no-store` (static assets cacheable), HSTS over HTTPS.
- Transport: HTTPS redirect with `COOKIE_SECURE=true` / `FORCE_HTTPS=true`, Host header validation, 160 KiB body limit, 20-second timeout, per-IP rate buckets, per-account login lockout.
- Database: SQLite `secure_delete=ON`, WAL, foreign keys, all queries bound; legacy plaintext brand API keys are migrated to hashes on startup and legacy sessions are invalidated.
- **Post-quantum cryptography:** hybrid `X25519 + ML-KEM-768` KEM (FIPS 203) with `XChaCha20-Poly1305` via `pqc-kem`. Published at `GET /api/v1/security/pqc`; API clients may seal request bodies with `X-Sanchay-PQC: sealed` (AAD binds method + path) and request sealed responses with an ephemeral `X-Sanchay-PQC-Response-Key`. Server key comes from `SANCHAY_PQC_SECRET_KEY` / `PQC_KEY_FILE` or is ephemeral for local dev. See [`docs/API.md`](docs/API.md#post-quantum-transport-envelopes) and [`SECURITY.md`](SECURITY.md).

**Manufacturer & retailer API service**
- Full JSON APIs documented in [`docs/API.md`](docs/API.md): manufacturer auth/keys/me/overview/products/purchases/retailers/invite/terms/status/payout; retailer auth/keys/me/overview/brands/sales/earnings/payouts.
- API-key or session bearer auth, strict ownership scoping (brands cannot fetch/modify other brands, retailers only see their own sales/earnings), immediate key revocation.
- Existing customer Android API and `POST /api/v1/purchases` remain compatible and also accept optional PQC envelopes.

**Customer mobile web**
- Register / log in with email + password, Google, or a mobile number OTP (each method appears when configured).
- Google-created customers with a verified email can set their first password from the wallet's Account security card.
- **Wallet**: one card per brand the customer has activity with — balance in ₹ with Indian digit grouping, four most recent ledger entries, link to spend at that brand. No cross-brand total anywhere.
- **Explore / Shop**: all brands, product list per brand, redeem form prefilled with `min(balance, price)`, clear flash feedback (credits spent, card amount, credits earned back, or why a reward was skipped).
- Mobile-first light "Pressroom Ledger" UI with bottom tab bar, safe-area padding, self-hosted fonts.

**Native Android customer app** (`android/`)
- Kotlin 2.0.21, Jetpack Compose Material 3, AGP 8.7.3, Gradle 8.9, minSdk 26 / targetSdk 35.
- Auth (login + register), Wallet, Explore and Shop screens with per-brand balances and redeem flow, talking to the same `/api/v1` JSON API with a Bearer token.
- Light theme only, custom two-circle launcher icon, serif display headings.
- Built by GitHub Actions; the debug APK is uploaded as the `sanchay-android-debug` artifact on every run (see [Android APK](#android-apk)).

---

## How it works

### Money

All amounts are integer **paise** in the database and API (`125050` = ₹1,250.50). Rupee inputs on the web forms accept `1,250.50`, `₹1250.50`, `1250` and similar; output uses Indian grouping (`₹1,23,456.78`). Basis points are used for percentages (`750` = 7.5%).

### Brand-locked ledger

`ledger` is an append-only table. One row per credit movement:

| kind | meaning | expires_at |
| --- | --- | --- |
| `earned` | purchase reward | set (reward time + brand expiry days) |
| `winback` | automatic win-back reward | set |
| `spent` | credits applied at redemption (negative) | null |
| `expired` | write-off of an unspent lot (negative, `expired_lot_id` → the lot) | null |
| `adjusted` | manual debit/credit (append-only, reason recorded, never below zero) | null |

**Balance = `SUM(amount_paise) WHERE customer_id = ? AND brand_id = ?`.** There is no stored balance to drift, and every query that moves or reads credits is keyed by the brand. That is what structurally locks credits to the brand that issued them: another brand's credits are invisible and cannot be redeemed.

### Rewards, budget, caps and fees

`POST` purchase logging and customer redemption go through `rewards::log_purchase` / `rewards::redeem`:

1. **Reward:** percent → `price × bps / 10000` (rounded down to paise); fixed → the fixed amount. On a redemption, the reward is calculated only on the **cash portion** (`price − credits applied`); paying entirely in credits earns nothing.
2. **Guardrails at issue time:** a brand's effective budget is the latest `budgets` row with `month <= current month` (budgets carry forward). A reward is issued only if `rewards issued this month + reward <= monthly budget` and `this customer's rewards from this brand this month + reward <= per-customer cap`. Rewards and win-backs count toward both; spends, expiry and fees do not. When a guardrail blocks a reward the purchase is still logged (and for win-backs the customer stays flagged and is retried later).
3. **Platform fee:** 10% of every reward (`PLATFORM_FEE_BPS=1000`) is recorded in `platform_fees` linked to the reward's ledger entry as **fees owed** by the brand. The fee is billed separately — it is never deducted from the reward or the brand's budget; the reward alone consumes budget. Skipped rewards create no fee.
4. Everything above happens in one SQLite transaction.

### Credit expiry

Each `earned` / `winback` entry is a lot with `expires_at`. Spends consume lots FIFO (oldest credits first). `expiry::expire_due` replays each `(customer, brand)` ledger, tracks what remains in each lot, and writes an `expired` entry for any lot past its expiry that still has value. `expired_lot_id` is `UNIQUE`, which makes the sweep idempotent. The sweep runs at startup and daily; changing a brand's expiry days applies to rewards issued from then on.

### Win-back engine

The daily job (and the **Run check now** button) calls `winback::run_winback_check`, which works per `(customer, brand)` pair:

1. Build model-agnostic `Features`: purchase count, median and mean gap in days, days since last purchase, average spend, spend trend, last purchase time.
2. Ask the configured `ChurnModel` for an `Assessment { overdue, risk_score, reason }`.
3. If overdue: upsert an `overdue_flags` row with the reason; if not overdue: clear any flag.
4. For an overdue customer, check `winbacks` for `(customer, brand, period_key)` where `period_key` is the customer's **last purchase time**. If a win-back was already sent for this overdue stretch, skip. Otherwise enforce occasional-reward cadence guards: no second reward within `WINBACK_COOLDOWN_DAYS` (default 45) and at most `WINBACK_MAX_PER_180_DAYS` (default 2) in any rolling 180 days, plus `WINBACK_MAX_PER_RUN` (default 50) per sweep. The hybrid sweep also scores net expected value with the learned win-back model and suppresses low-value candidates. Survivors are issued the brand's fixed win-back reward through the same budget/cap/fee guardrails; on success insert the `winbacks` row and a brand notification. A skipped win-back is retried on the next run.
5. A new purchase starts a new period (`period_key` changes), so the customer can be rewarded again only after they lapse again and the cooldown/frequency/value guards allow it.

**Stage 1 model — `GapRuleModel`** (`CHURN_MARGIN_PCT`, default 25): with at least 3 purchases, a customer is overdue when

```
days_since_last > median_gap_days × (1 + margin_pct / 100)
```

The median is used so one unusual gap (a bulk shop, a holiday) does not distort the rhythm. The reason string spells it out, e.g. *"Buys about every 18 days; last purchase was 47 days ago — 261% of their usual gap, past the +25% margin (23 days)"*.

**Stage 2 — the learned layer (`src/intelligence.rs`):** in addition to the rule seam (`ChurnModel` trait), every brand gets a persisted machine-learning pipeline in pure Rust:

- **Churn propensity:** an L2-regularised logistic regression trained on historical snapshots built from `purchases` (recency pressure, frequency, spend trend, basket size, rhythm irregularity), with a time-ordered holdout, F1-tuned decision threshold and per-feature contributions. Models are versioned in `ml_models` with metrics (AUC, accuracy, precision, recall, F1) and reloaded on demand; cold starts train synchronously and fall back to a rule prior (`fallback: true`, `heuristic_fallback_v1`) when history is too thin.
- **Hybrid win-back:** `winback::run_winback_check_hybrid_for_brand` combines the gap-rule floor with the learned probability so rising-risk customers can be flagged before the fixed margin is crossed, then applies the brand-scoped win-back decision engine.
- **Sales response + budget autopilot (`budget_response_v1`):** a ridge autoregression over weekly sales history with lagged reward-spend regressors and a time-ordered holdout forecasts the next 30 and 90 days. It reports how error was measured (`evaluation: time_ordered_holdout` / `in_sample` / `none`), whether it is a fallback (`fallback`), and a learned/shrunk reward elasticity (`reward_elasticity`, `reward_elasticity_learned`). A reward-response simulation turns that forecast into concrete monthly budget, per-customer cap and fixed win-back recommendations, classifies the current budget as low/high/balanced/unset, projects reward spend, sales lift, net win-back value, platform fee income and ROAS, explains its reasons and can be applied in one click (persisting the current month's budget/cap and the brand's win-back reward, with an audit entry).
- **Win-back reactivation model (artifact kind `winback_reactivation_v1`):** empirical-Bayes reactivation odds are learned from observed win-back outcomes; with fewer than 5 observed outcomes it reports `algorithm: empirical_bayes_prior_v1`, `fallback: true`, and a conservative 35% reactivation prior / 1.35× uplift prior rather than presenting a noisy empirical rate as learned truth. Once enough outcomes exist it reports `empirical_bayes_uplift_v1`. Expected sales lift and net value after reward cost drive scoring; churn probability, expected return chance, CLV and strict cooldown/frequency guards keep rewards occasional. Reward elasticity carries the learned/shrunk flag from the sales-response model (`reward_elasticity_learned`).
- **Product demand + frequency:** per-customer learned buying rhythm, expected orders/month, 90-day order and spend forecast, favourite-product share; per-product 30/90-day units, unique and repeat buyers, average orders per buyer, purchase frequency per month, revenue share, growth, top buyers and a ridge-trend 30-day unit/revenue forecast.
- **Segmentation:** k-means over normalised RFM (recency, frequency, monetary) values with deterministic initialisation and plain-language segment names.
- **Forecasting:** next-purchase timing and customer lifetime value per customer; brand budget run-rate with trailing 7-day average and linear-regression month-end projection.
- **Product affinity:** association rules (support, confidence, lift) between products bought in the same basket window.
- **Anomaly detection:** median-based order-value outliers, purchase bursts and retailer sales spikes.

All model artifacts are versioned per brand in `ml_models` (latest 30 versions per kind): `churn_logistic_v1`, `budget_response_v1` and `winback_reactivation_v1`. Models are retrained automatically when older than 24 hours (`MODEL_MAX_AGE_SECS`, a code constant), on first use when absent, or on demand via **Retrain model**. Dashboard and API payloads carry explicit `fallback` / `evaluation` / learned-vs-prior fields so a thin-data deployment shows an honest prior instead of a fake learned metric; persistence uses transactional inserts so a failed retrain cannot leave a partial artifact.

The integration tests cover model training/persistence/versioning for all three model kinds, learned churn discrimination, hybrid win-back flagging, tenant isolation and brand-scoped win-back, win-back cooldown/frequency/value gating, sales-response forecasting, freshness retraining with honest metrics, product demand/frequency, low/high budget classification and plan application, manual adjustments and the rule-model swap seam.

---

## JSON API (v1)

Base URL `http://localhost:8080`. Requests and responses are JSON. Errors look like `{"error": "code", "message": "..."}`. Customer endpoints take `Authorization: Bearer <token>`; brand and retailer APIs take `X-Api-Key: <key>` (or a session bearer token from their JSON login endpoint). Full endpoint tables, scoping rules and the post-quantum envelope wire format are in **[`docs/API.md`](docs/API.md)**.

**Customer + purchase API (compatible with the Android app):**

| Method & path | Auth | Body / notes |
| --- | --- | --- |
| `POST /api/v1/auth/register` | — | `{name, email, password}` → `201 {token, customer}`; `409` if email taken, `422` validation |
| `POST /api/v1/auth/login` | — | `{email, password}` → `200 {token, customer}`; `401` on bad credentials |
| `GET /api/v1/wallet` | Bearer | `{wallet: [{brand_id, brand_name, slug, balance_paise, recent: [{id, kind, amount_paise, reason, created_at}]}]}` — only brands with ledger activity |
| `GET /api/v1/brands` | Bearer | `{brands: [{id, name, slug, product_count, balance_paise}]}` |
| `GET /api/v1/brands/{id}` | Bearer | `{brand: {id, name, slug}, balance_paise, products: [{id, name, price_paise}]}` |
| `POST /api/v1/redeem` | Bearer | `{brand_id, product_id, credits_paise}` → `{purchase_id, product_name, spent_paise, earned_paise, cash_paise, balance_paise, skipped}`; `409 insufficient_balance`, `422 invalid_credits` / `credits_exceed_price`, `404 not_found` |
| `POST /api/v1/purchases` | `X-Api-Key` | `{customer_email?, customer_phone?, product_id}` (at least one contact; email wins if both) → `201 {purchase_id, reward_paise, fee_paise, skipped}` (skipped is a reason code or null) |

**Manufacturer & retailer API service:**

- Manufacturer: `/api/v1/manufacturer/auth/{register,login}`, `/me`, `/overview`, `/products`, `/products/{id}/toggle`, `/purchases`, `/retailers`, `/retailers/invite`, `/retailers/{id}`, `/retailers/{id}/{terms,status,payout}`, `/intelligence` (full ML report including response model, budget plan, product forecasts and win-back plan), `/intelligence/retrain` (all three models), `/intelligence/apply-budget` (apply the recommended budget/cap/win-back plan), `/winback/run` (hybrid sweep), `/customers`, `/customers/adjust`, `/fees`, `/audit`, `/keys`, `/keys/{id}/revoke`.
- Retailer: `/api/v1/retailer/auth/{register,login}`, `/me`, `/overview`, `/brands`, `/sales`, `/earnings`, `/payouts`, `/keys`, `/keys/{id}/revoke`.
- Post-quantum: `GET /api/v1/security/pqc` publishes the hybrid `X25519 + ML-KEM-768` public key; optional sealed request/response envelopes are described in `docs/API.md`.

```bash
# Customer login and wallet
TOKEN=$(curl -s -X POST localhost:8080/api/v1/auth/login \
  -H 'content-type: application/json' \
  -d '{"email":"meera.nair@example.com","password":"demo1234"}' | jq -r .token)

curl -s localhost:8080/api/v1/wallet -H "Authorization: Bearer $TOKEN" | jq

# Redeem ₹20 of Auric Botanicals credits on one of its products
curl -s -X POST localhost:8080/api/v1/redeem \
  -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"brand_id":2,"product_id":7,"credits_paise":2000}' | jq

# Brand logs a purchase from its POS (mint/rotate an API key for the brand first)
curl -s -X POST localhost:8080/api/v1/purchases \
  -H "X-Api-Key: $BRAND_API_KEY" -H 'content-type: application/json' \
  -d '{"customer_email":"meera.nair@example.com","product_id":1}' | jq

# Post-quantum key bundle (sealed request/response envelope docs in docs/API.md)
curl -s localhost:8080/api/v1/security/pqc | jq '{algorithm, aead, key_id}
```

`GET /healthz` returns `ok` for load balancers and container liveness checks; `GET /readyz` is a deep readiness probe that verifies SQLite connectivity and the presence of the required schema tables, returning `503` with JSON details when not ready. `GET /.well-known/security.txt` points at the private disclosure channel in `SECURITY.md`.

---

## Tests

```bash
cargo test
```

- Unit tests in `src/churn.rs` (median gap, minimum history, margin boundary), `src/intelligence.rs` (logistic learning, fallback artifact, RFM segmentation, median), `src/money.rs` (paise/rupee parsing, Indian grouping, fees), `src/retailers.rs` (commission/bonus math and terms validation) and `src/pqc.rs` (hybrid envelope round-trip, AAD/context tampering, key persistence and ephemeral response sealing).
- `tests/integration.rs` runs against fresh temporary SQLite databases with all migrations and covers: reward + fee + balance + expiry, brand locking and redemption validation, budget exhaustion, per-customer monthly cap and reset, win-back dedupe/reward cycles, budget-blocked win-back retry, FIFO expiry with partial spends and idempotency, custom `ChurnModel`, manual credit adjustment scoping/budget separation, intelligence model training/persistence/forecasting/hybrid win-back, retailer invitations/activation, percent & fixed commissions, terms edits, paused/unlinked sales, monthly volume bonus, payouts, and skipped-reward attribution.
- `tests/security_api.rs` exercises the real Axum router: security headers/HSTS, CSRF origin/rejection, oversized-body limit, login lockout and validation, hashed API keys & sessions at rest, PQC public key publication and sealed request/response round-trip (plus replay/response-key failures), the full manufacturer→invite→retailer registration→sale→commission→payout flow with cross-principal scoping checks, `/readyz`, new intelligence/customers/fees/audit APIs, brand dashboard screens and CSV exports, and password change with session revocation.

CI (`.github/workflows/ci.yml`) runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --all` on every push and pull request.

---

## Docker deployment

The image is a two-stage build (`rust:1.93-slim` → `debian:bookworm-slim`), runs as a non-root user, and stores SQLite in a volume at `/data`.

```bash
docker compose up -d --build      # http://localhost:8080
docker compose logs -f app
```

Or with plain Docker:

```bash
docker build -t sanchay .
docker run -d --name sanchay -p 8080:8080 -v sanchay-data:/data \
  -e COOKIE_SECURE=false sanchay
```

Production notes:
- Put Sanchay behind a TLS-terminating reverse proxy (Caddy, nginx, a load balancer), set `COOKIE_SECURE=true` and `FORCE_HTTPS=true`, and never expose the container port directly to the internet. HSTS is emitted on HTTPS requests or when `COOKIE_SECURE=true`.
- The SQLite database, WAL and SHM files live in the `/data` volume; back up that volume (or use `sqlite3 sanchay.db ".backup ..."`). The app uses a single SQLite connection, which is the right fit for one container with a modest write load. Ephemeral filesystems (for example serverless containers) lose data between instances — use persistent storage for production.
- The Docker image sets `PQC_KEY_FILE=/data/pqc.key`, so the hybrid post-quantum key is generated once on the volume (mode `0600`) and survives restarts. For multi-replica/serverless deployments set a stable 96-byte hex `SANCHAY_PQC_SECRET_KEY` in your secret manager instead.
- Set `SEED_ON_EMPTY=false` for a clean production database.
- Configure `PLATFORM_FEE_BPS` and `CHURN_MARGIN_PCT` as needed.
- For separate consumer and partner deployments, set `SANCHAY_SITE=consumer` on the wallet site and `SANCHAY_SITE=partners` on the partner site, set `CONSUMER_SITE_URL` / `PARTNER_SITE_URL` to their public origins, and point both containers at the same persistent SQLite volume (or migrate to a shared database) plus the same `SANCHAY_PQC_SECRET_KEY`. With the current per-container SQLite setup, two separate serverless deployments would hold divergent data and sessions.
- Review [`SECURITY.md`](SECURITY.md) for the full deployment checklist and the honest limits of any web security guarantee.

### Firebase Analytics

The web surfaces (landing page, brand desk, retailer desk and customer web app) are wired to the Firebase project **`sanchay-007`** via `static/firebase.js`:

- `static/firebase.js` holds the Firebase web config (public client configuration — not a credential) and initialises `firebase/app` plus `firebase/analytics` (measurement ID `G-Z5MCS67Q8N`) using pinned ES modules from `https://www.gstatic.com/firebasejs/13.5.1/`.
- Every base/auth template loads it as `<script type="module" src="/static/firebase.js?v=1">`; the asset is embedded in the binary like the other static files.
- `src/routes/mod.rs` allowlists only the origins needed by the Firebase SDK and Google Analytics in the CSP (`script-src`, `connect-src`, `img-src`); inline scripts remain forbidden. This is a deliberate documented deviation from a strictly self-only CSP — remove the `firebase.js` script tag and those origins to tighten it to `'self'`.
- Analytics initialises only when the browser supports it (`isSupported()`); otherwise the app continues normally. The initialised instances are exposed as `window.sanchayFirebase` (`{ app, analytics }`), and a `sanchay:firebase-ready` event fires when Analytics is active.
- For production, restrict the web API key to your own domains in Google Cloud console (APIs & Services → Credentials → HTTP referrers). Firebase Auth, Firestore and the Android Firebase SDK are not wired here; the Android app would additionally need a registered Android app and its `google-services.json`.

### Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `DATABASE_URL` | `sqlite://sanchay.db` | SQLite file (created if missing) |
| `BIND_ADDR` | `0.0.0.0:8080` | HTTP listen address |
| `PLATFORM_FEE_BPS` | `1000` | Platform fee on each reward, in basis points |
| `CHURN_MARGIN_PCT` | `25` | Overdue margin over the median purchase gap |
| `WINBACK_COOLDOWN_DAYS` | `45` | Minimum days between two win-back rewards for the same customer + brand |
| `WINBACK_MAX_PER_180_DAYS` | `2` | Rolling 180-day cap on win-back rewards per customer + brand |
| `WINBACK_MAX_PER_RUN` | `50` | Maximum win-back rewards a single sweep can send |
| `SESSION_DAYS` | `30` | Login session lifetime |
| `COOKIE_SECURE` | `false` | Add `Secure` to cookies and enable HSTS/HTTPS redirect assumptions |
| `FORCE_HTTPS` | `false` | Redirect plaintext requests (`X-Forwarded-Proto: http`) to HTTPS |
| `SANCHAY_SITE` | `all` | Site split: `all` (both sites, partner landing at `/partners`), `consumer` (wallet/shop only) or `partners` (brand + retailer desks only) |
| `CONSUMER_SITE_URL` | unset | Public origin of the consumer site for cross-site links/redirects when split (no trailing slash) |
| `PARTNER_SITE_URL` | unset | Public origin of the partner site for cross-site links/redirects when split (no trailing slash) |
| `SANCHAY_PQC_SECRET_KEY` | unset (ephemeral) | 96-byte hybrid PQC secret key as 192 hex chars for stable sealed-envelope decryption |
| `PQC_KEY_FILE` | unset | Persist an auto-generated PQC key to this `0600` file instead of env; Docker uses `/data/pqc.key` |
| `SEED_ON_EMPTY` | `true` | Seed demo data when the database has no brands |

---

## Android APK

The native customer app lives in `android/` (see `android/README.md` for details, including how to point it at a backend from an emulator or a physical device).

The APK is built in GitHub Actions (`.github/workflows/android.yml`) — there is no local Android SDK requirement. On every push to `main` (or on manual **Run workflow**) the build is uploaded as the **`sanchay-android-debug`** artifact under the repository's **Actions** tab.

Version tags publish a **GitHub Release** with the APK attached. The current release is [v0.1.0](https://github.com/rpkmanovignesh/sanchay/releases/tag/v0.1.0); to cut a new one:

```bash
git tag -a v0.2.0 -m "Sanchay v0.2.0"
git push origin v0.2.0
```

Install the downloaded `app-debug.apk` with `adb install app-debug.apk` or copy it to a device.

The debug build's API base URL is `http://10.0.2.2:8080/` (host machine as seen from the Android emulator, cleartext HTTP allowed for debug). For a physical device change `API_BASE_URL` in `android/app/build.gradle.kts`, or run `adb reverse tcp:8080 tcp:8080` and use `http://127.0.0.1:8080/`.

---

## Scope and limitations

The production feature set is complete for the locked platform scope; these boundaries are deliberate:

- **No QR codes or claim codes.** Purchases are logged in the brand desk form, via `POST /api/v1/purchases` with a per-brand API key, retailer attributed sales, or by a customer redeeming credits.
- Discounts/percent-off redemptions are not modelled — credits are rupee-denominated and applied against a product's price, with any remainder paid by card.
- Platform fees are **recorded as owed** per reward and exposed in the brand desk and API; there is no payment collection, invoicing or settlement gateway, and no cross-brand admin console.
- A custom win-back amount is fixed per brand (not per customer or band); the win-back reward is one per overdue stretch, issued while budget, caps and the occasional-reward guards (45-day cooldown default, max 2 per 180 days, value gate on the hybrid sweep) allow.
- No email/SMS delivery: brand notices appear on the brand desk inbox, and SMS is used only for customer mobile OTP delivery when Twilio is configured. Password changes and first-password setup are available for brands, retailers and customers, but email-based password recovery requires an email provider; mobile-only customer accounts without a real email cannot add email/password sign-in yet.
- Access control is single-user per brand account (no team roles).
- Android ships as a debug APK built in CI, not a signed Play Store release.
- On serverless hosts with an ephemeral filesystem (such as the current Vercel demo), SQLite is not durable across instances — use the Docker image with a persistent `/data` volume or attach persistent storage for production data. Because the two sites share one database, a genuinely split deployment also needs shared persistent storage; two isolated serverless deployments would diverge.
- Never commit or deploy `.env*`, SQLite database files (`*.db*`), `data/`, `.agents/` or `pitch/`; `.vercelignore` excludes them from Vercel uploads. Keep runtime secrets (`GOOGLE_*`, `TWILIO_*`, `SANCHAY_PQC_SECRET_KEY`, hosting tokens) in the platform's environment/secret store and rotate anything that has ever been shared outside it.
