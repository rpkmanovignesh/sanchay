-- Retailer channel: retail shops that sell a brand's products, log attributed
-- sales from their own dashboard, and earn cash commissions plus an optional
-- monthly volume bonus. Money is integer paise; time is unix seconds (UTC).

CREATE TABLE retailers (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  email TEXT NOT NULL UNIQUE COLLATE NOCASE,
  phone TEXT NOT NULL DEFAULT '',
  city TEXT NOT NULL DEFAULT '',
  password_hash TEXT NOT NULL,
  created_at INTEGER NOT NULL
);

-- One row per brand-retailer relationship. "invited" rows have no retailer_id
-- yet; they activate automatically when a retailer registers with that email.
CREATE TABLE brand_retailers (
  id INTEGER PRIMARY KEY,
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  retailer_id INTEGER REFERENCES retailers(id),
  invited_email TEXT NOT NULL COLLATE NOCASE,
  status TEXT NOT NULL CHECK (status IN ('invited', 'active', 'paused')),
  commission_kind TEXT NOT NULL CHECK (commission_kind IN ('percent', 'fixed')),
  commission_value INTEGER NOT NULL CHECK (commission_value > 0),
  bonus_threshold_paise INTEGER NOT NULL DEFAULT 0 CHECK (bonus_threshold_paise >= 0),
  bonus_paise INTEGER NOT NULL DEFAULT 0 CHECK (bonus_paise >= 0),
  invited_at INTEGER NOT NULL,
  linked_at INTEGER,
  updated_at INTEGER NOT NULL,
  UNIQUE (brand_id, invited_email),
  CHECK ((retailer_id IS NULL) = (status = 'invited')),
  CHECK ((bonus_threshold_paise = 0) = (bonus_paise = 0))
);
CREATE INDEX idx_brand_retailers_retailer ON brand_retailers(retailer_id);
CREATE INDEX idx_brand_retailers_brand ON brand_retailers(brand_id);

-- Brand-level defaults for the invite form.
ALTER TABLE brands ADD COLUMN retailer_commission_kind TEXT NOT NULL DEFAULT 'percent';
ALTER TABLE brands ADD COLUMN retailer_commission_value INTEGER NOT NULL DEFAULT 200;
ALTER TABLE brands ADD COLUMN retailer_bonus_threshold_paise INTEGER NOT NULL DEFAULT 0;
ALTER TABLE brands ADD COLUMN retailer_bonus_paise INTEGER NOT NULL DEFAULT 0;

-- Attribution: a purchase logged by a retailer carries that retailer's id.
ALTER TABLE purchases ADD COLUMN retailer_id INTEGER REFERENCES retailers(id);
CREATE INDEX idx_purchases_retailer ON purchases(retailer_id, brand_id, purchased_at);

-- Payouts recorded by a brand against a retailer's owed earnings.
CREATE TABLE retailer_payouts (
  id INTEGER PRIMARY KEY,
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  retailer_id INTEGER NOT NULL REFERENCES retailers(id),
  amount_paise INTEGER NOT NULL CHECK (amount_paise > 0),
  reference TEXT NOT NULL,
  note TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_retailer_payouts ON retailer_payouts(brand_id, retailer_id, created_at);

-- Retailer earnings: commission per attributed sale and a bonus once per month.
CREATE TABLE retailer_earnings (
  id INTEGER PRIMARY KEY,
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  retailer_id INTEGER NOT NULL REFERENCES retailers(id),
  purchase_id INTEGER REFERENCES purchases(id),
  kind TEXT NOT NULL CHECK (kind IN ('commission', 'bonus')),
  amount_paise INTEGER NOT NULL CHECK (amount_paise > 0),
  period_key TEXT NOT NULL,
  note TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'owed' CHECK (status IN ('owed', 'paid')),
  payout_id INTEGER REFERENCES retailer_payouts(id),
  created_at INTEGER NOT NULL,
  paid_at INTEGER,
  CHECK ((kind = 'commission') = (purchase_id IS NOT NULL)),
  CHECK ((status = 'paid') = (payout_id IS NOT NULL)),
  CHECK ((status = 'paid') = (paid_at IS NOT NULL))
);
CREATE UNIQUE INDEX uq_retailer_commission ON retailer_earnings(purchase_id) WHERE kind = 'commission';
CREATE UNIQUE INDEX uq_retailer_bonus ON retailer_earnings(retailer_id, brand_id, period_key) WHERE kind = 'bonus';
CREATE INDEX idx_retailer_earnings_retailer ON retailer_earnings(retailer_id, status);
CREATE INDEX idx_retailer_earnings_brand ON retailer_earnings(brand_id, status);

-- Retailers can hold sessions too: rebuild sessions to widen the kind check.
CREATE TABLE sessions_new (
  token TEXT PRIMARY KEY,
  user_kind TEXT NOT NULL CHECK (user_kind IN ('brand', 'customer', 'retailer')),
  user_id INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
INSERT INTO sessions_new (token, user_kind, user_id, created_at, expires_at)
SELECT token, user_kind, user_id, created_at, expires_at FROM sessions;
DROP TABLE sessions;
ALTER TABLE sessions_new RENAME TO sessions;
