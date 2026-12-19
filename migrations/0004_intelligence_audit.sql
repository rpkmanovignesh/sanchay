-- Intelligence, audit trail and production controls.

-- Trained machine-learning model artifacts. Each retrain creates a new version;
-- the dashboard and win-back engine always use the latest version per brand.
CREATE TABLE ml_models (
  id INTEGER PRIMARY KEY,
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  model_kind TEXT NOT NULL,
  version INTEGER NOT NULL,
  trained_at INTEGER NOT NULL,
  samples INTEGER NOT NULL,
  metrics_json TEXT NOT NULL,
  artifact_json TEXT NOT NULL,
  UNIQUE (brand_id, model_kind, version)
);
CREATE INDEX idx_ml_models_brand ON ml_models(brand_id, model_kind, id DESC);

-- Append-only audit trail for consequential brand actions.
CREATE TABLE audit_logs (
  id INTEGER PRIMARY KEY,
  brand_id INTEGER NOT NULL REFERENCES brands(id),
  actor_kind TEXT NOT NULL,
  actor_id INTEGER NOT NULL,
  action TEXT NOT NULL,
  summary TEXT NOT NULL,
  metadata_json TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_audit_logs_brand ON audit_logs(brand_id, created_at DESC);
