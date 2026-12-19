-- Security hardening: hashed API keys, digest-only sessions, indexes.

-- API keys for manufacturers (brands) and retailers. Only a SHA-256 digest
-- and a display prefix are stored; the plaintext key is shown once.
CREATE TABLE api_keys (
  id INTEGER PRIMARY KEY,
  principal_kind TEXT NOT NULL CHECK (principal_kind IN ('brand', 'retailer')),
  principal_id INTEGER NOT NULL,
  label TEXT NOT NULL DEFAULT 'default',
  key_prefix TEXT NOT NULL,
  key_hash TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL,
  last_used_at INTEGER,
  revoked_at INTEGER
);
CREATE INDEX idx_api_keys_principal ON api_keys(principal_kind, principal_id);
CREATE INDEX idx_api_keys_active ON api_keys(principal_kind, principal_id, revoked_at);

-- Legacy plaintext session tokens are invalidated on upgrade; new sessions
-- store only SHA-256 digests of high-entropy bearer tokens.
DELETE FROM sessions;
CREATE INDEX idx_sessions_expires ON sessions(expires_at);
