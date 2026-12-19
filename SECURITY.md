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
- **Cookies** are `HttpOnly`, `SameSite=Lax`, `Path=/`, and gain `Secure` when `COOKIE_SECURE=true`.
- **Password changes** verify the current password with Argon2id, enforce the password policy, store a fresh salted hash and revoke every existing session for that account; the browser making the change receives a new session. Brand password changes are recorded in the audit trail.
- **Audit trail** (`audit_logs`) is append-only and brand-scoped: settings, API-key rotations, product changes, purchases, win-back runs, retailer terms/status/payouts, manual credit adjustments, model retraining and password changes are recorded with actor, summary and metadata.
- **CSRF**: state-changing browser requests are checked against `Sec-Fetch-Site`, `Origin` and `Referer`; cross-site requests are rejected. JSON APIs accept bearer/header credentials rather than cookies, so cookie-authenticated browser contexts cannot be abused cross-origin.
- **Authorization**: API keys are scoped to principal kind (`brand` or `retailer`). Queries always constrain brand/retailer ownership by the authenticated principal id (`brand_id = ? AND id = ?`, `retailer_id = ?`), and credits are locked to the issuing brand in the ledger.

## Transport, headers and availability

Every response receives:

- `Content-Security-Policy` (`default-src 'self'`, no inline scripts, `object-src 'none'`, `base-uri 'self'`, `frame-ancestors 'none'`, `form-action 'self'`, `upgrade-insecure-requests` over HTTPS)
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
3. Store SQLite on a persistent, access-controlled volume and back it up (`sqlite3 sanchay.db ".backup ..."`). Serverless/ephemeral filesystems are not durable.
4. Set a stable `SANCHAY_PQC_SECRET_KEY` via your secret manager (or a `0600` `PQC_KEY_FILE` on persistent storage). Rotate by deploying a new key and re-fetching `/api/v1/security/pqc`; sealed envelopes made for the old key expire immediately.
5. Keep an eye on `cargo audit`/Dependabot updates and rebuild regularly.
6. Rate limits are in-process; with multiple replicas, enforce additional limits at the edge/proxy and use unique proxy headers so client IPs are accurate.
7. Monitor logs for repeated 401/403/429 responses and rotate API keys from the dashboard or `/api/v1/manufacturer/keys` / `/api/v1/retailer/keys` if exposed.
