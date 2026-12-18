-- 0004_finance_macro_and_search.sql
-- Financial sector (Banks, Deposits, Loans, CreditScores, Securities),
-- Macroeconomics & Time-Series rollups (Demographics, MacroSnapshots, NetWorth, MarketCandles),
-- Idempotent game calendar ticks, and Public Omni-Search index (Russian tsvector + pg_trgm).

CREATE TABLE bank_profiles (
    organization_id           BIGINT PRIMARY KEY,
    regulator_jurisdiction_id BIGINT NOT NULL,
    state_json                JSONB NOT NULL,
    licensed_at               TIMESTAMPTZ NOT NULL
);

CREATE TABLE deposits (
    id           UUID PRIMARY KEY,
    bank_id      BIGINT NOT NULL REFERENCES bank_profiles (organization_id),
    depositor_id BIGINT NOT NULL,
    is_active    BOOLEAN NOT NULL DEFAULT TRUE,
    state_json   JSONB NOT NULL,
    opened_at    TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_deposits_active_bank ON deposits (bank_id) WHERE is_active = TRUE;
CREATE INDEX idx_deposits_depositor ON deposits (depositor_id);

CREATE TABLE loans (
    id          UUID PRIMARY KEY,
    lender_id   BIGINT NOT NULL,
    borrower_id BIGINT NOT NULL,
    is_active   BOOLEAN NOT NULL DEFAULT TRUE,
    state_json  JSONB NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_loans_active_borrower ON loans (borrower_id) WHERE is_active = TRUE;

CREATE TABLE credit_scores (
    account_id BIGINT PRIMARY KEY,
    score      SMALLINT NOT NULL CHECK (score BETWEEN 300 AND 850),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE equity_shares (
    id            UUID PRIMARY KEY,
    issuer_org_id BIGINT NOT NULL,
    ticker        TEXT NOT NULL UNIQUE,
    state_json    JSONB NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL
);

CREATE TABLE bonds (
    id          UUID PRIMARY KEY,
    issuer_id   BIGINT NOT NULL,
    ticker      TEXT NOT NULL UNIQUE,
    maturity_at TIMESTAMPTZ NOT NULL,
    state_json  JSONB NOT NULL,
    issued_at   TIMESTAMPTZ NOT NULL
);

CREATE TABLE state_demographics (
    state_id   BIGINT PRIMARY KEY,
    population BIGINT NOT NULL CHECK (population >= 0),
    wellbeing  NUMERIC(6, 2) NOT NULL CHECK (wellbeing BETWEEN 0 AND 100),
    state_json JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE macro_snapshots (
    game_month_id BIGINT NOT NULL,
    scope_key     TEXT NOT NULL,
    state_json    JSONB NOT NULL,
    recorded_at   TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (game_month_id, scope_key)
);
CREATE INDEX idx_macro_snapshots_scope ON macro_snapshots (scope_key, game_month_id DESC);

CREATE TABLE account_net_worth_snapshots (
    account_id     BIGINT NOT NULL,
    game_month_id  BIGINT NOT NULL,
    wallets_mlc    NUMERIC(28, 8) NOT NULL,
    deposits_mlc   NUMERIC(28, 8) NOT NULL,
    securities_mlc NUMERIC(28, 8) NOT NULL,
    inventory_mlc  NUMERIC(28, 8) NOT NULL,
    debts_mlc      NUMERIC(28, 8) NOT NULL,
    recorded_at    TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (account_id, game_month_id)
);

CREATE TABLE market_candles (
    pair_key         TEXT NOT NULL,
    interval_kind    TEXT NOT NULL CHECK (interval_kind IN ('Hour1', 'Day1')),
    bucket_start     TIMESTAMPTZ NOT NULL,
    pair_json        JSONB NOT NULL,
    open_price       NUMERIC(28, 8) NOT NULL,
    high_price       NUMERIC(28, 8) NOT NULL,
    low_price        NUMERIC(28, 8) NOT NULL,
    close_price      NUMERIC(28, 8) NOT NULL,
    volume_base      NUMERIC(28, 8) NOT NULL DEFAULT 0,
    volume_quote     NUMERIC(28, 8) NOT NULL DEFAULT 0,
    fundamental_rate NUMERIC(28, 8),
    PRIMARY KEY (pair_key, interval_kind, bucket_start)
);
CREATE INDEX idx_market_candles_lookup
    ON market_candles (pair_key, interval_kind, bucket_start DESC);

-- Idempotent calendar ticks (00:00 UTC = 1 game month)
CREATE TABLE game_calendar_ticks (
    game_month_id BIGINT PRIMARY KEY,
    status        TEXT NOT NULL CHECK (status IN ('running', 'completed', 'failed')),
    started_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at  TIMESTAMPTZ
);

CREATE TABLE contract_tick_log (
    contract_id   UUID NOT NULL,
    game_month_id BIGINT NOT NULL,
    processed_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (contract_id, game_month_id)
);

-- Public Omni-Search index (Russian stemming + trigram typo tolerance)
CREATE TABLE search_index (
    entity_type TEXT NOT NULL,
    entity_id   TEXT NOT NULL,
    title       TEXT NOT NULL,
    subtitle    TEXT,
    body        TEXT,
    icon_id     UUID,
    popularity  DOUBLE PRECISION NOT NULL DEFAULT 0,
    tsv         tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('russian', coalesce(title, '')), 'A') ||
        setweight(to_tsvector('russian', coalesce(subtitle, '')), 'B') ||
        setweight(to_tsvector('russian', coalesce(body, '')), 'C')
    ) STORED,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (entity_type, entity_id)
);
CREATE INDEX idx_search_index_tsv ON search_index USING GIN (tsv);
CREATE INDEX idx_search_index_trgm ON search_index USING GIN (title gin_trgm_ops);
