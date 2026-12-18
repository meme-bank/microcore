-- 0002_integrations_and_outbox.sql
-- Merchant configs (OAuth2 client_id from Auth server), SpendingAllowance (auto-wallets),
-- PaymentIntent, Idempotency-Key store, Transactional Outbox (+ LISTEN/NOTIFY trigger),
-- webhook delivery log, and immutable admin audit log.

CREATE TABLE merchant_configs (
    app_id                TEXT PRIMARY KEY,
    owner_account_id      BIGINT NOT NULL,
    settlement_account_id BIGINT NOT NULL,
    webhook_url           TEXT,
    webhook_secret_enc    TEXT,
    subscribed_events     TEXT[] NOT NULL DEFAULT '{}',
    is_active             BOOLEAN NOT NULL DEFAULT TRUE,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_merchant_configs_owner ON merchant_configs (owner_account_id);

CREATE TABLE spending_allowances (
    id                  UUID PRIMARY KEY,
    wallet_id           UUID NOT NULL REFERENCES wallets (id),
    owner_id            BIGINT NOT NULL,
    app_id              TEXT NOT NULL,
    currency_code       CHAR(3) NOT NULL REFERENCES currencies (code),
    allowed_recipient   BIGINT,
    max_per_tx          NUMERIC(28, 8) NOT NULL CHECK (max_per_tx > 0),
    max_per_period      NUMERIC(28, 8) NOT NULL CHECK (max_per_period >= max_per_tx),
    period_days         INT NOT NULL CHECK (period_days > 0),
    period_window_start TIMESTAMPTZ NOT NULL,
    spent_in_period     NUMERIC(28, 8) NOT NULL DEFAULT 0 CHECK (spent_in_period >= 0),
    total_cap           NUMERIC(28, 8) CHECK (total_cap IS NULL OR total_cap > 0),
    spent_total         NUMERIC(28, 8) NOT NULL DEFAULT 0 CHECK (spent_total >= 0),
    can_hold            BOOLEAN NOT NULL DEFAULT FALSE,
    status_json         JSONB NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL,
    expires_at          TIMESTAMPTZ
);
CREATE INDEX idx_allowances_wallet ON spending_allowances (wallet_id);
CREATE INDEX idx_allowances_app ON spending_allowances (app_id, owner_id);

CREATE TABLE payment_intents (
    id              UUID PRIMARY KEY,
    app_id          TEXT NOT NULL,
    merchant_id     BIGINT NOT NULL,
    lot_json        JSONB NOT NULL,
    capture_mode    TEXT NOT NULL CHECK (capture_mode IN ('Immediate', 'Hold')),
    idempotency_key TEXT NOT NULL,
    description     TEXT,
    status_json     JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL,
    expires_at      TIMESTAMPTZ NOT NULL,
    UNIQUE (app_id, idempotency_key)
);
CREATE INDEX idx_payment_intents_merchant ON payment_intents (merchant_id, created_at DESC);

CREATE TABLE idempotency_keys (
    app_id        TEXT NOT NULL,
    key           TEXT NOT NULL,
    response_json JSONB NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (app_id, key)
);
CREATE INDEX idx_idempotency_keys_created ON idempotency_keys (created_at);

CREATE TABLE outbox_events (
    id               UUID PRIMARY KEY,
    kind_json        JSONB NOT NULL,
    target_app_id    TEXT,
    status           TEXT NOT NULL DEFAULT 'pending'
                     CHECK (status IN ('pending', 'processing', 'delivered', 'dead_letter')),
    attempts         INT NOT NULL DEFAULT 0,
    locked_by        TEXT,
    lease_expires_at TIMESTAMPTZ,
    next_retry_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_error       TEXT,
    created_at       TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_outbox_pending
    ON outbox_events (next_retry_at ASC)
    WHERE status = 'pending';
CREATE INDEX idx_outbox_stale_leases
    ON outbox_events (lease_expires_at)
    WHERE status = 'processing';

-- Instant wakeup for membank-worker via PostgreSQL LISTEN/NOTIFY
CREATE OR REPLACE FUNCTION notify_outbox_event() RETURNS TRIGGER AS $$
BEGIN
    PERFORM pg_notify('outbox_new', NEW.id::text);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER trg_outbox_events_notify
    AFTER INSERT ON outbox_events
    FOR EACH ROW EXECUTE FUNCTION notify_outbox_event();

CREATE TABLE webhook_deliveries (
    id              UUID PRIMARY KEY,
    outbox_event_id UUID NOT NULL REFERENCES outbox_events (id),
    app_id          TEXT NOT NULL,
    webhook_url     TEXT NOT NULL,
    attempt_number  INT NOT NULL,
    http_status     INT,
    latency_ms      INT,
    response_excerpt TEXT,
    succeeded       BOOLEAN NOT NULL,
    attempted_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_webhook_deliveries_app ON webhook_deliveries (app_id, attempted_at DESC);

CREATE TABLE admin_audit_log (
    id         UUID PRIMARY KEY,
    actor_id   BIGINT NOT NULL,
    actor_role TEXT NOT NULL,
    action     TEXT NOT NULL,
    target_id  TEXT,
    diff_json  JSONB,
    reason     TEXT NOT NULL,
    is_public  BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_admin_audit_created ON admin_audit_log (created_at DESC);
CREATE INDEX idx_admin_audit_public ON admin_audit_log (created_at DESC) WHERE is_public = TRUE;
