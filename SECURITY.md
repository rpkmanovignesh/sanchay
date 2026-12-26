# Security

Sanchay handles customer identities, brand-locked reward balances and money owed to retailers. This document describes the controls in the repository and what operators must configure for a hardened deployment.

No web application can honestly be called "unhackable". Sanchay uses defence in depth and removes common classes of bugs (SQL injection via bound parameters, XSS via Askama auto-escaping and a strict CSP, CSRF via Origin/Referer/Sec-Fetch-Site checks, credential leakage via hashing and constant-time dummy verification), but security also depends on TLS termination, secret management, patching and monitoring in your environment.

## Reporting a vulnerability

Please report suspected vulnerabilities privately through GitHub Security Advisories on the repository (`Security` → `Advisories` → `Report a vulnerability`). Do not open a public issue for an unfixed vulnerability. Include reproduction steps and impact; we aim to acknowledge within 3 working days.

`/.well-known/security.txt` points to the same channel.

## Authentication and secrets

- **Passwords** are hashed with Argon2id (v0x13, 19,456 KiB memory, 2 iterations, 1 lane) with per-password salts.
- **Session tokens** are 64-character random bearer tokens. Only a domain-separated SHA-256 digest is stored in `sessions.token`; the raw token exists only in the client cookie or Authorization header.
- **API keys** are random `sk_brand_…` / `sk_ret_…` keys. Only a domain-separated SHA-256 digest (`api_keys.key_hash`) and a display prefix (`api_keys.key_prefix`) are stored. The plaintext is returned once at creation/rotation/registration and never displayed again. Legacy plaintext `brands.api_key` values are converted to hashes on startup and the legacy column is overwritten with a sentinel.
- **Login protections**: per-IP buckets, per-account lockout (5 attempts / 15 minutes), and a dummy Argon2 verification when an account does not exist so response timing does not reveal registered emails.
- **Google sign-in**: OAuth 2.0 authorisation-code flow with PKCE (`S256`). State and verifier are stored hashed in `oauth_states` (10-minute expiry, single-use, bound to an `HttpOnly` + `SameSite=Lax` cookie). Only verified Google emails are accepted; manufacturer/retailer portals never auto-create accounts. An existing customer account that already has a password is refused rather than linked, so a Google identity cannot silently enter a password-protected account; new Google customers are created passwordless. Credentials come only from `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET` in the environment.
- **Mobile sign-in (customer portal)**: phone numbers are normalised to E.164 and checked against the Indian mobile shape. OTPs are 6 digits, valid for 10 minutes, capped at 5 verification attempts, rate-limited per IP and phone, and stored only as a salted SHA-256 digest including the phone number. Successful verification consumes the row. Between code request and verification the number is kept in an `HttpOnly` cookie (`sanchay_otp_phone`) rather than a URL query parameter, and the cookie is cleared after success. Mobile-only customers use a reserved `@phone.sanchay.invalid` placeholder in the legacy email column, which is hidden from the UI, JSON API and CSV exports; their phone number is shown as the customer contact instead.
- **Passwordless accounts**: accounts created via Google or mobile have an empty password hash; password login and the JSON login API reject them without performing a password check and direct the user to their configured method. Customers whose account has a real email (Google-created customers) can set a first password from `/wallet` (`POST /account/password` with `new_password` only): the password policy is enforced, existing sessions are revoked and no current password is required because none exists. Accounts that already have a password must use the normal change flow; mobile-only accounts with the placeholder email cannot set a password until they add a real email.
- **Customer lookup for purchase logging**: brand and retailer purchase logging and JSON APIs accept a customer email or mobile number (`customer_email` / `customer_phone`); phone numbers are normalised to E.164, emails lowercased, and email takes precedence when both are supplied. The internal placeholder email is rejected as a lookup key, unknown contacts return `404 customer_not_found`, and missing/invalid contacts return `422 validation`. The purchases and customers CSV exports include a `phone` column and leave placeholder emails blank.
- **SMS delivery**: Twilio Messages API over HTTPS with `SMS_PROVIDER=twilio` and `TWILIO_*` credentials. The development bypass `SANCHAY_DEV_OTP=true` uses a fixed code and logs a warning; it must never be set in production.
- **Cookies** are `HttpOnly`, `SameSite=Lax`, `Path=/`, and gain `Secure` when `COOKIE_SECURE=true`. Customers use `sanchay_session`; brand and retailer desks use the separate `sanchay_partner_session` cookie so both sites can coexist in `all` mode without overwriting each other.
- **Password changes**: brand, retailer and customer changes verify the current password with Argon2id, enforce the password policy, store a fresh salted hash and revoke every existing session for that account; the browser making the change receives a new session (customer passwordless first-password setup also revokes existing sessions and is only available for accounts with a real email). Brand password changes are recorded in the audit trail.
- **Audit trail** (`audit_logs`) is append-only and brand-scoped: settings, API-key rotations, product changes, purchases, win-back runs, retailer terms/status/payouts, manual credit adjustments, model retraining and password changes are recorded with actor, summary and metadata.
- **CSRF**: state-changing browser requests are checked against `Sec-Fetch-Site`, `Origin` and `Referer`; cross-site requests are rejected. JSON APIs accept bearer/header credentials rather than cookies, so cookie-authenticated browser contexts cannot be abused cross-origin.
- **Authorization**: API keys are scoped to principal kind (`brand` or `retailer`). Queries always constrain brand/retailer ownership by the authenticated principal id (`brand_id = ? AND id = ?`, `retailer_id = ?`), credits are locked to the issuing brand in the ledger, and win-back sweeps/decisions are brand-scoped.
- **Two-site isolation (`SANCHAY_SITE=consumer|partners`)**: a split deployment hides the other site's browser paths (wrong-site `GET`/`HEAD` redirects to the configured counterpart origin, or `404` when unset) and returns `404` JSON for the other site's API paths. State-changing requests still go through the origin/CSRF guard. `/healthz`, `/readyz`, `/static/*`, `/auth/google/*` and `/api/v1/security/pqc` are shared across both sites. Separate split deployments must share the same database (accounts, sessions, credits) and the same PQC key; an isolated per-instance SQLite file would diverge.

## Transport, headers and availability

Every response receives:

- `Content-Security-Policy` (`default-src 'self'`, no inline scripts, `object-src 'none'`, `base-uri 'self'`, `frame-ancestors 'none'`, `form-action 'self'`, `upgrade-insecure-requests` over HTTPS). This is a deliberately scoped deviation from a strictly self-only CSP: the only third-party origins allowlisted are for the Firebase web project `sanchay-007` — pinned Firebase JS SDK modules from `https://www.gstatic.com`, gtag/Analytics script from `https://www.googletagmanager.com`, and Firebase/Google Analytics endpoints under `*.googleapis.com`, `*.google-analytics.com`, `*.analytics.google.com` and `*.googletagmanager.com` (script/connect/image directives only). Inline scripts, styles, frames and objects remain blocked. If telemetry is not wanted, remove the `firebase.js` script tag from the templates and drop those origins to return to a pure `'self'` policy.
- `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: strict-origin-when-cross-origin`
- `Permissions-Policy` disabling camera, microphone, geolocation, payment and related APIs
- `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Resource-Policy: same-origin`, `X-Permitted-Cross-Domain-Policies: none`
- `Cache-Control: no-store` and `Pragma: no-cache` on private/API responses (static assets are cacheable)
- `Strict-Transport-Security: max-age=31536000; includeSubDomains; preload` when served over HTTPS or when `COOKIE_SECURE=true`

Additional controls:

- HTTPS redirect when `COOKIE_SECURE=true` or `FORCE_HTTPS=true` (honours `X-Forwarded-Proto` from the TLS-terminating proxy).
- Host header validation and malformed `Host` rejection.
- Request body limit of 160 KiB and a 20-second request timeout.
- IP rate limits (600/min API, 60/min auth, 1200/min web) plus account login buckets.
- SQLite runs with `secure_delete=ON` so deleted secrets/pages are overwritten, foreign keys enabled and WAL mode.
- All SQL uses bound parameters; templates use Askama auto-escaping.
- Client telemetry is limited to Firebase Analytics for the configured web project. The web config in `static/firebase.js` is public client configuration (not a secret); restrict the API key by HTTP referrer in Google Cloud/Firebase console for production. To omit Firebase entirely, remove the `firebase.js` script tag from the templates and the Firebase origins from the CSP.
- `GET /readyz` is an unauthenticated deep readiness probe that verifies SQLite connectivity and required schema tables without exposing data; `GET /healthz` remains a lightweight liveness probe.

## Post-quantum cryptography (PQC)

Sanchay integrates a hybrid post-quantum KEM for application-layer sealed API payloads on top of TLS:

- **KEM:** `X25519 + ML-KEM-768` (FIPS 203) hybrid via the `pqc-kem` crate. Recovering the shared secret requires breaking both the classical and post-quantum components.
- **AEAD:** `XChaCha20-Poly1305`.
- **Key publishing:** `GET /api/v1/security/pqc` returns the algorithm, AEAD suite, a short key id (`pqc_<hash>`), and the canonical 1,216-byte hybrid public key in JSON and hex.
- **Request sealing:** clients seal the JSON body with the server public key, binding the ciphertext to `(METHOD, path)` as AAD and the `sanchay-api-request-v1` context, then send `X-Sanchay-PQC: sealed` with `{"pqc_envelope": …}`.
- **Response sealing:** if the request includes `X-Sanchay-PQC-Response-Key` (hex of an ephemeral client hybrid public key), the response JSON is sealed to that key with the `sanchay-api-response-v1` context and the same AAD. Ephemeral per-request response keys provide forward secrecy for response payloads.
- **Server key persistence:** configure `SANCHAY_PQC_SECRET_KEY` (96-byte secret as 192 hex chars) or `PQC_KEY_FILE`. Without either, a fresh ephemeral key is generated at startup and previously sealed envelopes will fail after a restart. Identify the active key by `key_id` from the public bundle before sealing.
- **Failure handling:** tampered, replayed to another path, wrong-key or wrong-context envelopes are rejected with `400` and `pqc_decryption_failed`. Missing/invalid client response keys return `400 invalid_pqc_response_key`.

PQC envelopes do not replace TLS. Always terminate TLS 1.2+ (preferably TLS 1.3) in front of Sanchay and keep the database file/volume private.

## Production checklist

1. Serve only over HTTPS (`COOKIE_SECURE=true`, `FORCE_HTTPS=true`, HSTS enabled). Do not expose port 8080 directly to the internet without TLS.
2. Set `SEED_ON_EMPTY=false` and remove demo accounts before real use.
3. Store SQLite on a persistent, access-controlled volume and back it up (`sqlite3 sanchay.db ".backup ..."`). Serverless/ephemeral filesystems are not durable. If running the consumer and partner sites as separate deployments, point both at the same shared persistent database and secret store.
4. Set a stable `SANCHAY_PQC_SECRET_KEY` via your secret manager (or a `0600` `PQC_KEY_FILE` on persistent storage). Rotate by deploying a new key and re-fetching `/api/v1/security/pqc`; sealed envelopes made for the old key expire immediately.
5. Keep an eye on `cargo audit`/Dependabot updates and rebuild regularly.
6. Rate limits are in-process; with multiple replicas, enforce additional limits at the edge/proxy and use unique proxy headers so client IPs are accurate.
7. Monitor logs for repeated 401/403/429 responses and rotate API keys from the dashboard or `/api/v1/manufacturer/keys` / `/api/v1/retailer/keys` if exposed.
8. Sign-in providers: keep `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` and `TWILIO_*` in the platform secret store, register only your real `/auth/google/callback` origin with Google, and never set `SANCHAY_DEV_OTP=true` in production. Leave provider variables empty to disable those buttons entirely.
9. Two-site deployments: set `SANCHAY_SITE=consumer` on the wallet origin and `SANCHAY_SITE=partners` on the partner origin, set `CONSUMER_SITE_URL` and `PARTNER_SITE_URL` to their exact public `https://` origins, and register both hosts' Google callback origins if Google sign-in is enabled. Keep `COOKIE_SECURE=true` and set a stable `SANCHAY_PQC_SECRET_KEY` shared by both deployments.
10. Deployment hygiene: never commit or upload `.env*`, SQLite database files (`*.db`, `*.db-wal`, `*.db-shm`), `data/`, `.agents/` or `pitch/`. The repository's `.vercelignore` excludes these paths from Vercel uploads, but build from a clean checkout and keep secrets in the platform's environment/secret store. Rotate any credential that has ever been exposed in a deployment, archive or log.
11. Serverless filesystems are ephemeral: a SQLite URL on `/tmp` (common on Vercel/function hosts) is a demo-only store and can be lost or diverge between instances. Use a persistent volume (the Docker image's `/data`) or attach durable shared storage; run migrations/backups against that persistent store.
