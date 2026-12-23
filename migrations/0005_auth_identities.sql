-- Google, email and mobile-number authentication.
--
-- Customers may exist without a password (Google / mobile OTP only), so the
-- password hash is stored as an empty string for those accounts. Mobile-only
-- customers get a private placeholder address in `customers.email` so the
-- existing NOT NULL UNIQUE email constraint keeps working; the public-facing
-- identity is the phone number and the row in `customer_identities`.

ALTER TABLE customers ADD COLUMN phone TEXT NOT NULL DEFAULT '';

CREATE UNIQUE INDEX idx_customers_phone ON customers(phone) WHERE phone <> '';

-- External identities linked to a customer account. `subject` is the stable
-- provider identifier (Google `sub`, or the E.164 phone number).
CREATE TABLE customer_identities (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER NOT NULL REFERENCES customers(id),
  provider TEXT NOT NULL CHECK (provider IN ('google', 'phone')),
  subject TEXT NOT NULL,
  email TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  UNIQUE (provider, subject)
);
CREATE INDEX idx_customer_identities_customer ON customer_identities(customer_id);

-- Short-lived OAuth authorization state (hashed) + PKCE verifier.
CREATE TABLE oauth_states (
  state_hash TEXT PRIMARY KEY,
  verifier TEXT NOT NULL,
  portal TEXT NOT NULL CHECK (portal IN ('customer', 'brand', 'retailer')),
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  consumed_at INTEGER
);

-- One-time codes for mobile-number verification. Only a salted digest is
-- stored; codes expire quickly and allow a small number of attempts.
CREATE TABLE phone_otps (
  id INTEGER PRIMARY KEY,
  phone TEXT NOT NULL,
  code_hash TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  consumed_at INTEGER
);
CREATE INDEX idx_phone_otps_phone ON phone_otps(phone, id DESC);
