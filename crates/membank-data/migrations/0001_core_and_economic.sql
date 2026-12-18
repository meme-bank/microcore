-- 0001_core_and_economic.sql
-- Core settings/photos, currencies & reserves, wallets (with CHECK & reserve safety),
-- holds/escrow, double-entry ledger, transfer notes, tax policies and union economic profiles.

CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE TABLE settings (
    key           TEXT PRIMARY KEY,
    display_name  TEXT NOT NULL,
    value_json    JSONB NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    changed_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    changed_by_id BIGINT
);

CREATE TABLE photos (
    id                UUID PRIMARY KEY,
    owner_id          BIGINT NOT NULL,
    photo_type        TEXT NOT NULL,
    upload_state_json JSONB NOT NULL,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_photos_owner ON photos (owner_id);

CREATE TABLE currencies (
    code                      CHAR(3) PRIMARY KEY,
    issuer_id                 BIGINT NOT NULL,
    name                      TEXT NOT NULL,
    regime_json               JSONB NOT NULL,
    reserve_vault_json        JSONB NOT NULL DEFAULT '{"holdings":[]}'::jsonb,
    exchange_rate_to_leuro    NUMERIC(28, 8) NOT NULL CHECK (exchange_rate_to_leuro > 0),
    fundamental_rate_to_leuro NUMERIC(28, 8) CHECK (fundamental_rate_to_leuro IS NULL OR fundamental_rate_to_leuro >= 0),
    total_supply              NUMERIC(28, 8) NOT NULL DEFAULT 0 CHECK (total_supply >= 0),
    monochrome_icon_id        UUID,
    legal_tender_ids          BIGINT[] NOT NULL DEFAULT '{}',
    created_at                TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_rate_update          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_currencies_issuer ON currencies (issuer_id);

CREATE TABLE currency_rate_history (
    id                        UUID PRIMARY KEY,
    currency_code             CHAR(3) NOT NULL REFERENCES currencies (code),
    exchange_rate_to_leuro    NUMERIC(28, 8) NOT NULL CHECK (exchange_rate_to_leuro > 0),
    fundamental_rate_to_leuro NUMERIC(28, 8),
    recorded_at               TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_currency_rate_history_lookup
    ON currency_rate_history (currency_code, recorded_at DESC);

CREATE TABLE wallets (
    id                    UUID PRIMARY KEY,
    owner_id              BIGINT NOT NULL,
    currency_code         CHAR(3) NOT NULL REFERENCES currencies (code),
    available             NUMERIC(28, 8) NOT NULL DEFAULT 0 CHECK (available >= 0),
    held                  NUMERIC(28, 8) NOT NULL DEFAULT 0 CHECK (held >= 0),
    kind                  TEXT NOT NULL CHECK (kind IN ('Standard', 'OperationalAuto', 'ReserveVault', 'BankMandatoryReserve')),
    allow_delegated_debit BOOLEAN NOT NULL DEFAULT FALSE,
    name                  TEXT NOT NULL CHECK (char_length(trim(name)) >= 3),
    description           TEXT,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- DB-level defense: reserve accounts can NEVER allow delegated bot debits
    CONSTRAINT chk_reserve_no_delegated_debit
        CHECK (NOT (allow_delegated_debit AND kind IN ('ReserveVault', 'BankMandatoryReserve')))
);
CREATE INDEX idx_wallets_owner ON wallets (owner_id);
CREATE INDEX idx_wallets_currency ON wallets (currency_code);

CREATE TABLE holds (
    id          UUID PRIMARY KEY,
    owner_id    BIGINT NOT NULL,
    lot_json    JSONB NOT NULL,
    reason_json JSONB NOT NULL,
    status_json JSONB NOT NULL,
    is_active   BOOLEAN NOT NULL DEFAULT TRUE,
    created_at  TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ
);
CREATE INDEX idx_holds_owner_active ON holds (owner_id) WHERE is_active = TRUE;
CREATE INDEX idx_holds_expiring ON holds (expires_at) WHERE is_active = TRUE AND expires_at IS NOT NULL;

CREATE TABLE ledger_transactions (
    id                  UUID PRIMARY KEY,
    kind                TEXT NOT NULL,
    initiated_by_app_id TEXT,
    reference_id        UUID,
    description         TEXT,
    recorded_at         TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_ledger_tx_recorded_at ON ledger_transactions (recorded_at DESC);
CREATE INDEX idx_ledger_tx_reference ON ledger_transactions (reference_id) WHERE reference_id IS NOT NULL;

CREATE TABLE ledger_entries (
    id             BIGSERIAL PRIMARY KEY,
    transaction_id UUID NOT NULL REFERENCES ledger_transactions (id) ON DELETE RESTRICT,
    account_id     BIGINT NOT NULL,
    direction      TEXT NOT NULL CHECK (direction IN ('Debit', 'Credit')),
    asset_json     JSONB NOT NULL,
    amount_json    JSONB NOT NULL
);
CREATE INDEX idx_ledger_entries_tx ON ledger_entries (transaction_id);
CREATE INDEX idx_ledger_entries_account ON ledger_entries (account_id);

CREATE TABLE transfer_notes (
    id                        UUID PRIMARY KEY,
    note_type                 TEXT NOT NULL,
    sender_wallet_id          UUID NOT NULL REFERENCES wallets (id),
    receiver_wallet_id        UUID NOT NULL REFERENCES wallets (id),
    amount                    NUMERIC(28, 8) NOT NULL CHECK (amount > 0),
    currency_code             CHAR(3) NOT NULL REFERENCES currencies (code),
    exchange_rate_at_transfer NUMERIC(28, 8) NOT NULL CHECK (exchange_rate_at_transfer > 0),
    initiated_by_app_id       TEXT,
    reference_id              UUID,
    description               TEXT,
    noted_at                  TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_transfer_notes_sender ON transfer_notes (sender_wallet_id, noted_at DESC);
CREATE INDEX idx_transfer_notes_receiver ON transfer_notes (receiver_wallet_id, noted_at DESC);

CREATE TABLE tax_policies (
    jurisdiction_id     BIGINT PRIMARY KEY,
    treasury_account_id BIGINT NOT NULL,
    active_rates_json   JSONB NOT NULL,
    pending_change_json JSONB,
    max_allowed_tax_bps INT NOT NULL CHECK (max_allowed_tax_bps BETWEEN 0 AND 10000),
    notice_period_hours BIGINT NOT NULL DEFAULT 24 CHECK (notice_period_hours >= 0)
);

CREATE TABLE union_economic_profiles (
    union_account_id          BIGINT PRIMARY KEY,
    treaties_json             JSONB NOT NULL,
    member_state_ids          BIGINT[] NOT NULL DEFAULT '{}',
    reserve_contributions_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    updated_at                TIMESTAMPTZ NOT NULL DEFAULT now()
);
