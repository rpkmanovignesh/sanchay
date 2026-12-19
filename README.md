# Sanchay

**Brand-locked rewards and win-backs for manufacturers.**

Sanchay gives a brand a small, sharp desk to run its own rewards programme: issue credits out of a monthly budget you control, keep them locked to your brand, track the platform fee owed on every reward, and let an automatic win-back engine pull quiet customers back with a fixed reward — with a plain-language reason for every flag.

Customers get one quiet place to see balances across brands, mobile web and native Android — each brand's credits separate, never pooled, only spendable where they were earned.

- **Backend:** Rust (Axum 0.8), SQLite (SQLite only — no external database server), server-rendered Askama templates, self-hosted Fraunces + Instrument Sans, light theme only.
- **Brand desk:** professional desktop web dashboard.
- **Customer app:** mobile-first web app plus a native Kotlin / Jetpack Compose Android app.
- **Deployment:** single Docker image / `docker compose`, plus GitHub Actions for backend checks and the Android debug APK.

---

## Quick start

Requirements: Rust stable (edition 2021). Nothing else — SQLite is embedded.

```bash
./scripts/setup.sh     # copies .env.example to .env if missing, prints next steps
cargo run              # http://localhost:8080
```

On first run the empty SQLite file is created, migrations run, and demo data is seeded automatically (`SEED_ON_EMPTY=true`).

### Demo logins

Every demo account uses the password **`demo1234`**.

| Where | URL | Accounts |
| --- | --- | --- |
| Brand desk | `/brand/login` | `hello@maltandmoss.in`, `hello@auricbotanicals.in`, `hello@peppertrail.in` |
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
- **~6 months of history**: ~800 purchases and redemptions flowing through the real reward, budget, fee and ledger code, six monthly budget rows per brand, some credit expiry, and a first win-back run — so the dashboard, wallet and win-back desk look alive on day one.

---

## Repository layout

```
src/
  main.rs        entry point, daily scheduler (win-back + expiry)
  lib.rs         AppState + module wiring
  routes/        brand desk, customer web app, JSON API, shared extractors
  rewards.rs     reward calculation, budget + cap guardrails, purchase logging, redeem
  ledger.rs      append-only credit ledger, balance, platform fee recording
  expiry.rs      FIFO lot expiry sweep
  churn.rs       Features, ChurnModel trait, GapRuleModel (+ unit tests)
  winback.rs     overdue check + automatic win-back issuance
  seed.rs        deterministic demo data
  auth.rs        Argon2 passwords, sessions, slugs
  cookies.rs     dependency-free cookie + flash helpers
  money.rs       paise <-> rupee parsing/formatting (Indian grouping)
  timeutil.rs    unix-second date helpers
migrations/      SQLite schema (sqlx embedded migrations)
templates/       Askama templates — brand desk + mobile web
static/          app.css, self-hosted fonts, SVG mark/favicon
tests/           integration tests against a real temporary SQLite database
android/         native Kotlin + Compose customer app (Gradle project)
.github/workflows/  backend CI + Android APK build
Dockerfile, docker-compose.yml
```

---

## Feature checklist

**Brand desk**
- Email/password accounts, Argon2 hashing, server-side sessions, HttpOnly `SameSite=Lax` cookies, Origin check on state-changing requests.
- **Overview**: monthly reward budget used/remaining with a progress meter and low-budget warning, rewards issued this month, platform fees owed this month and all-time, latest purchases with reward + fee columns, recent brand notices, a win-back summary and the current rule in plain words.
- **Purchases**: log a purchase against a customer + product; the reward is computed and issued in the same transaction; every row shows cash amount, any credits applied, reward and fee.
- **Products**: add products, pause/resume them.
- **Reward settings**: percent (basis points, accepts `7.5`) or fixed (rupees) rule, monthly budget, per-customer monthly cap, fixed win-back reward, credit expiry days. Shows the brand's API key and a purchase API example.
- **Win-back**: overdue customers with the model's risk score, days since last purchase, usual gap and the plain-English reason; status per customer (sent, or waiting on budget / cap / next run); table of win-back rewards sent; **Run check now** button.
- New brand sign-up (`/brand/register`) and a 30-day session with logout.

**Customer mobile web**
- Register / log in.
- **Wallet**: one card per brand the customer has activity with — balance in ₹ with Indian digit grouping, four most recent ledger entries, link to spend at that brand. No cross-brand total anywhere.
- **Explore / Shop**: all brands, product list per brand, redeem form prefilled with `min(balance, price)`, clear flash feedback (credits spent, card amount, credits earned back, or why a reward was skipped).
- Mobile-first light UI with bottom tab bar, safe-area padding, self-hosted fonts.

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
| `adjusted` | manual debit/credit (reserved) | null |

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
4. For an overdue customer, check `winbacks` for `(customer, brand, period_key)` where `period_key` is the customer's **last purchase time**. If a win-back was already sent for this overdue stretch, skip. Otherwise issue the brand's fixed win-back reward through the same budget/cap/fee guardrails; on success insert the `winbacks` row and a brand notification. A skipped win-back is retried on the next run.
5. A new purchase starts a new period (`period_key` changes), so the customer can be rewarded again only after they lapse again.

**Stage 1 model — `GapRuleModel`** (`CHURN_MARGIN_PCT`, default 25): with at least 3 purchases, a customer is overdue when

```
days_since_last > median_gap_days × (1 + margin_pct / 100)
```

The median is used so one unusual gap (a bulk shop, a holiday) does not distort the rhythm. The reason string spells it out, e.g. *"Buys about every 18 days; last purchase was 47 days ago — 261% of their usual gap, past the +25% margin (23 days)"*.

**Stage 2 — a learned model:** the engine depends only on the `ChurnModel` trait (`fn assess(&self, &Features) -> Assessment`). A gradient-boosted model (for example XGBoost trained on labelled churn outcomes from `purchases`: features above plus recency/frequency/monetary aggregates) can replace `GapRuleModel` in `main.rs` and `routes/brand.rs`, returning a probability turned into `overdue` plus a human-readable reason using the top contributing features. Nothing else in the engine changes. The integration test `churn_model_is_swappable` exercises this seam with a custom model.

---

## JSON API (v1)

Base URL `http://localhost:8080`. Requests and responses are JSON. Errors look like `{"error": "code", "message": "..."}`. Customer endpoints take `Authorization: Bearer <token>`; the brand purchase endpoint takes `X-Api-Key`.

| Method & path | Auth | Body / notes |
| --- | --- | --- |
| `POST /api/v1/auth/register` | — | `{name, email, password}` → `201 {token, customer}`; `409` if email taken, `422` validation |
| `POST /api/v1/auth/login` | — | `{email, password}` → `200 {token, customer}`; `401` on bad credentials |
| `GET /api/v1/wallet` | Bearer | `{wallet: [{brand_id, brand_name, slug, balance_paise, recent: [{id, kind, amount_paise, reason, created_at}]}]}` — only brands with ledger activity |
| `GET /api/v1/brands` | Bearer | `{brands: [{id, name, slug, product_count, balance_paise}]}` |
| `GET /api/v1/brands/{id}` | Bearer | `{brand: {id, name, slug}, balance_paise, products: [{id, name, price_paise}]}` |
| `POST /api/v1/redeem` | Bearer | `{brand_id, product_id, credits_paise}` → `{purchase_id, product_name, spent_paise, earned_paise, cash_paise, balance_paise, skipped}`; `409 insufficient_balance`, `422 invalid_credits` / `credits_exceed_price`, `404 not_found` |
| `POST /api/v1/purchases` | `X-Api-Key` | `{customer_email, product_id}` → `201 {purchase_id, reward_paise, fee_paise, skipped}` (skipped is a reason code or null) |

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

# Brand logs a purchase from its POS (API key is on the brand's Reward settings page)
curl -s -X POST localhost:8080/api/v1/purchases \
  -H "X-Api-Key: $BRAND_API_KEY" -H 'content-type: application/json' \
  -d '{"customer_email":"meera.nair@example.com","product_id":1}' | jq
```

`GET /healthz` returns `ok` for load balancers and container health checks.

---

## Tests

```bash
cargo test
```

- Unit tests in `src/churn.rs` (median gap, minimum history, margin boundary) and `src/money.rs` (paise/rupee parsing, Indian grouping, fees).
- `tests/integration.rs` runs against a fresh temporary SQLite database with all migrations and covers: reward + fee + balance + expiry, brand locking and redemption validation, budget exhaustion (purchase still logged, no reward/fee, resumes after budget raise), per-customer monthly cap and reset next month, win-back dedupe within a period and re-reward in a new period, budget-blocked win-back retried later, FIFO expiry with partial spends and idempotency, and swapping in a custom `ChurnModel`.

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
- Put Sanchay behind a TLS-terminating reverse proxy (Caddy, nginx, a load balancer) and set `COOKIE_SECURE=true`.
- The SQLite database, WAL and SHM files live in the `/data` volume; back up that volume (or use `sqlite3 sanchay.db ".backup ..."`). The app uses a single SQLite connection, which is the right fit for one container with a modest write load.
- Set `SEED_ON_EMPTY=false` for a clean production database.
- Configure `PLATFORM_FEE_BPS` and `CHURN_MARGIN_PCT` as needed.

### Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `DATABASE_URL` | `sqlite://sanchay.db` | SQLite file (created if missing) |
| `BIND_ADDR` | `0.0.0.0:8080` | HTTP listen address |
| `PLATFORM_FEE_BPS` | `1000` | Platform fee on each reward, in basis points |
| `CHURN_MARGIN_PCT` | `25` | Overdue margin over the median purchase gap |
| `SESSION_DAYS` | `30` | Login session lifetime |
| `COOKIE_SECURE` | `false` | Add `Secure` to cookies when served over HTTPS |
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

This is an MVP, deliberately narrow:

- **No QR codes or claim codes.** Purchases are logged in the brand desk form, via `POST /api/v1/purchases` with a per-brand API key, or by a customer redeeming credits.
- Discounts/percent-off redemptions are not modelled — credits are rupee-denominated and applied against a product's price, with any remainder paid by card.
- Platform fees are **recorded as owed** per reward; there is no payment collection, invoicing or settlement flow, and no admin console across brands.
- A custom win-back amount is fixed per brand (not per customer or band); the win-back reward is one per overdue stretch, issued while budget and caps allow.
- No email/SMS delivery: brand notices appear on the brand desk inbox.
- Access control is single-user per brand account (no team roles); there is no password reset flow.
- Android ships as a debug APK built in CI, not a signed Play Store release.
