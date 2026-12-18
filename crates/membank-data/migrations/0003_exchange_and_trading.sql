-- 0003_exchange_and_trading.sql
-- Exchange venues (LiquidityPools, OrderBooks, Listings, Auctions, DirectSwaps)
-- and Real Sector (Categories, Blueprints, Inventory, ItemInstances, ResourceNodes,
-- CraftJobs with partial due index, ServiceContracts, Subscriptions).

CREATE TABLE liquidity_pools (
    id         UUID PRIMARY KEY,
    asset_a    JSONB NOT NULL,
    asset_b    JSONB NOT NULL,
    state_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE order_books (
    pair_key   TEXT PRIMARY KEY,
    pair_json  JSONB NOT NULL,
    state_json JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE listings (
    id              UUID PRIMARY KEY,
    seller_id       BIGINT NOT NULL,
    jurisdiction_id BIGINT,
    remaining_stock INT NOT NULL CHECK (remaining_stock >= 0),
    is_active       BOOLEAN NOT NULL DEFAULT TRUE,
    state_json      JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_listings_active ON listings (created_at DESC) WHERE is_active = TRUE;

CREATE TABLE auctions (
    id         UUID PRIMARY KEY,
    seller_id  BIGINT NOT NULL,
    is_open    BOOLEAN NOT NULL DEFAULT TRUE,
    ends_at    TIMESTAMPTZ NOT NULL,
    state_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_auctions_due ON auctions (ends_at ASC) WHERE is_open = TRUE;

CREATE TABLE direct_swaps (
    id              UUID PRIMARY KEY,
    proposer_id     BIGINT NOT NULL,
    counterparty_id BIGINT NOT NULL,
    is_pending      BOOLEAN NOT NULL DEFAULT TRUE,
    expires_at      TIMESTAMPTZ NOT NULL,
    state_json      JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_direct_swaps_expiring ON direct_swaps (expires_at ASC) WHERE is_pending = TRUE;

CREATE TABLE categories (
    id             UUID PRIMARY KEY,
    name           TEXT NOT NULL CHECK (char_length(trim(name)) > 0),
    chromo_icon_id UUID,
    created_at     TIMESTAMPTZ NOT NULL,
    changed_at     TIMESTAMPTZ NOT NULL
);

CREATE TABLE blueprints (
    id         UUID PRIMARY KEY,
    name       TEXT NOT NULL,
    rarity     SMALLINT NOT NULL DEFAULT 0,
    state_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE inventory_items (
    owner_id       BIGINT NOT NULL,
    blueprint_id   UUID NOT NULL REFERENCES blueprints (id),
    available_json JSONB NOT NULL,
    held_json      JSONB NOT NULL,
    owned_since    TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (owner_id, blueprint_id)
);
CREATE INDEX idx_inventory_blueprint ON inventory_items (blueprint_id);

CREATE TABLE item_instances (
    id             UUID PRIMARY KEY,
    blueprint_id   UUID NOT NULL REFERENCES blueprints (id),
    owner_id       BIGINT NOT NULL,
    creator_id     BIGINT NOT NULL,
    current_health INT NOT NULL CHECK (current_health >= 0),
    max_health     INT NOT NULL CHECK (max_health > 0),
    hold_id        UUID REFERENCES holds (id),
    serial_number  TEXT,
    created_at     TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_item_instances_owner ON item_instances (owner_id);

CREATE TABLE resource_nodes (
    id                    UUID PRIMARY KEY,
    jurisdiction_state_id BIGINT NOT NULL,
    resource_blueprint_id UUID NOT NULL REFERENCES blueprints (id),
    name                  TEXT NOT NULL,
    state_json            JSONB NOT NULL,
    created_at            TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_resource_nodes_state ON resource_nodes (jurisdiction_state_id);

CREATE TABLE craft_jobs (
    id           UUID PRIMARY KEY,
    producer_id  BIGINT NOT NULL,
    blueprint_id UUID NOT NULL REFERENCES blueprints (id),
    status_kind  TEXT NOT NULL CHECK (status_kind IN ('in_progress', 'completed', 'cancelled')),
    completes_at TIMESTAMPTZ NOT NULL,
    state_json   JSONB NOT NULL,
    started_at   TIMESTAMPTZ NOT NULL
);
-- Hot partial index for membank-worker FOR UPDATE SKIP LOCKED sweeper
CREATE INDEX idx_craft_jobs_due
    ON craft_jobs (completes_at ASC)
    WHERE status_kind = 'in_progress';
CREATE INDEX idx_craft_jobs_producer ON craft_jobs (producer_id, started_at DESC);

CREATE TABLE service_contracts (
    id            UUID PRIMARY KEY,
    client_id     BIGINT NOT NULL,
    contractor_id BIGINT NOT NULL,
    arbiter_id    BIGINT,
    deadline_at   TIMESTAMPTZ NOT NULL,
    state_json    JSONB NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_service_contracts_parties ON service_contracts (client_id, contractor_id);

CREATE TABLE subscriptions (
    id             UUID PRIMARY KEY,
    payer_id       BIGINT NOT NULL,
    payee_id       BIGINT NOT NULL,
    is_chargeable  BOOLEAN NOT NULL DEFAULT TRUE,
    next_charge_at TIMESTAMPTZ NOT NULL,
    state_json     JSONB NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_subscriptions_due
    ON subscriptions (next_charge_at ASC)
    WHERE is_chargeable = TRUE;
