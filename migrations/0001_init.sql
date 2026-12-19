-- Sanchay initial schema (SQLite)
-- Money is stored as integer paise. Time is stored as unix seconds (UTC).

CREATE TABLE brands (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  slug TEXT NOT NULL UNIQUE,
  email TEXT NOT NULL UNIQUE COLLATE NOCASE,
  password_hash TEXT NOT NULL,
  api_key TEXT NOT NULL UNIQUE,
  winback_paise INTEGER NOT NULL DEFAULT 5000 CHECK (winback_paise > 0),
  credit_expiry_days INTEGER NOT NULL DEFAULT 180 CHECK (credit_expiry_days > 0),
  created_at INTEGER NOT NULL
);

CREATE TABLE customers (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  email TEXT NOT NULL UNIQUE COLLATE NOCASE,
  password_hash TEXT NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE TABLE products (
  id INTEGER PRIMARY KEY,
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  name TEXT NOT NULL,
  price_paise INTEGER NOT NULL CHECK (price_paise > 0),
  active INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_products_brand ON products(brand_id);

CREATE TABLE reward_rules (
  brand_id INTEGER PRIMARY KEY REFERENCES brands(id),
  kind TEXT NOT NULL CHECK (kind IN ('percent', 'fixed')),
  value INTEGER NOT NULL CHECK (value > 0),
  updated_at INTEGER NOT NULL
);

CREATE TABLE budgets (
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  month TEXT NOT NULL,
  budget_paise INTEGER NOT NULL CHECK (budget_paise >= 0),
  per_customer_cap_paise INTEGER NOT NULL CHECK (per_customer_cap_paise >= 0),
  PRIMARY KEY (brand_id, month)
);

CREATE TABLE purchases (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER NOT NULL REFERENCES customers(id),
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  product_id INTEGER NOT NULL REFERENCES products(id),
  amount_paise INTEGER NOT NULL CHECK (amount_paise > 0),
  credits_applied_paise INTEGER NOT NULL DEFAULT 0 CHECK (credits_applied_paise >= 0),
  purchased_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_purchases_cb ON purchases(customer_id, brand_id, purchased_at);
CREATE INDEX idx_purchases_brand ON purchases(brand_id, purchased_at);

-- Append-only credit ledger. Balance for a customer + brand is SUM(amount_paise).
-- Credits are structurally locked to a brand: every movement carries brand_id.
CREATE TABLE ledger (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER NOT NULL REFERENCES customers(id),
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  amount_paise INTEGER NOT NULL CHECK (amount_paise != 0),
  kind TEXT NOT NULL CHECK (kind IN ('earned', 'winback', 'spent', 'expired', 'adjusted')),
  reason TEXT NOT NULL,
  purchase_id INTEGER REFERENCES purchases(id),
  expires_at INTEGER,
  expired_lot_id INTEGER UNIQUE REFERENCES ledger(id),
  created_at INTEGER NOT NULL,
  CHECK ((kind IN ('earned', 'winback')) = (expires_at IS NOT NULL))
);
CREATE INDEX idx_ledger_cb ON ledger(customer_id, brand_id, created_at);
CREATE INDEX idx_ledger_brand ON ledger(brand_id, created_at);
CREATE INDEX idx_ledger_expires ON ledger(expires_at) WHERE expires_at IS NOT NULL;

-- One platform fee record per reward issued.
CREATE TABLE platform_fees (
  id INTEGER PRIMARY KEY,
  ledger_id INTEGER NOT NULL UNIQUE REFERENCES ledger(id),
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  reward_paise INTEGER NOT NULL,
  fee_bps INTEGER NOT NULL,
  fee_paise INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_fees_brand ON platform_fees(brand_id, created_at);

-- Win-back rewards that were actually issued. Unique per (customer, brand, overdue period)
-- so the same overdue stretch can never be rewarded twice. period_key = last purchase time.
CREATE TABLE winbacks (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER NOT NULL REFERENCES customers(id),
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  ledger_id INTEGER NOT NULL UNIQUE REFERENCES ledger(id),
  period_key INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE (customer_id, brand_id, period_key)
);

-- Currently overdue customers with the explanation behind each flag.
CREATE TABLE overdue_flags (
  customer_id INTEGER NOT NULL REFERENCES customers(id),
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  risk_score REAL NOT NULL,
  reason TEXT NOT NULL,
  median_gap_days REAL NOT NULL,
  days_since_last REAL NOT NULL,
  flagged_at INTEGER NOT NULL,
  PRIMARY KEY (customer_id, brand_id)
);

CREATE TABLE notifications (
  id INTEGER PRIMARY KEY,
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_notifications_brand ON notifications(brand_id, created_at);

CREATE TABLE sessions (
  token TEXT PRIMARY KEY,
  user_kind TEXT NOT NULL CHECK (user_kind IN ('brand', 'customer')),
  user_id INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
