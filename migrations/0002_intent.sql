CREATE TABLE intent.users (
    user_id text PRIMARY KEY,
    display_name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE intent.passkey_credentials (
    credential_id text PRIMARY KEY,
    user_id text NOT NULL REFERENCES intent.users (user_id),
    public_key bytea NOT NULL,
    sign_count bigint NOT NULL DEFAULT 0 CHECK (sign_count >= 0)
);

CREATE TABLE intent.store_keys (
    merchant_id text PRIMARY KEY,
    ed25519_public_key bytea NOT NULL CHECK (octet_length(ed25519_public_key) = 32)
);

CREATE TABLE intent.purchases (
    purchase_id text PRIMARY KEY,
    user_id text NOT NULL REFERENCES intent.users (user_id),
    request_id text NOT NULL UNIQUE,
    arm text NOT NULL CHECK (arm IN ('A', 'B')),
    state text NOT NULL CHECK (state IN (
        'created',
        'agent_running',
        'awaiting_signature',
        'locking_cart',
        'issuing_card',
        'card_issued',
        'checking_out',
        'retrying',
        'awaiting_receipt',
        'canceling_card',
        'confirmed',
        'bad_buy',
        'expired',
        'agent_failed'
    )),
    attempt_no integer NOT NULL DEFAULT 1 CHECK (attempt_no >= 1),
    simulated boolean NOT NULL DEFAULT false,
    -- Source for intent.card_mandates.agent_cart_total_cents. Not in the §5 column list;
    -- the view requires it. See docs/QUESTIONS.md.
    agent_cart_total_cents bigint,
    lease_owner text,
    lease_until timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (lease_owner IS NULL OR lease_until IS NOT NULL),
    CHECK (agent_cart_total_cents IS NULL OR agent_cart_total_cents >= 0)
);

CREATE INDEX purchases_sweep_idx
    ON intent.purchases (lease_until)
    WHERE state NOT IN ('confirmed', 'bad_buy', 'expired', 'agent_failed');

CREATE TABLE intent.signed_carts (
    signed_cart_id text PRIMARY KEY,
    purchase_id text NOT NULL REFERENCES intent.purchases (purchase_id),
    merchant_id text NOT NULL,
    cart_json jsonb NOT NULL,
    store_signature text NOT NULL,
    total_cents bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE intent.mandates (
    mandate_id text PRIMARY KEY,
    purchase_id text NOT NULL UNIQUE REFERENCES intent.purchases (purchase_id),
    signed_cart_id text NOT NULL REFERENCES intent.signed_carts (signed_cart_id),
    canonical_json text NOT NULL,
    mandate_hash text NOT NULL CHECK (mandate_hash ~ '^[0-9a-f]{64}$'),
    passkey_signature jsonb NOT NULL,
    total_cents bigint NOT NULL,
    merchant_id text NOT NULL,
    expires_at timestamptz NOT NULL,
    signed_at timestamptz NOT NULL DEFAULT now()
);

-- No PAN, no CVC, no full expiry. card_id is the issuer id.
CREATE TABLE intent.cards (
    card_id text PRIMARY KEY,
    purchase_id text NOT NULL UNIQUE REFERENCES intent.purchases (purchase_id),
    issuer text NOT NULL CHECK (issuer IN ('stripe', 'sim')),
    last4 text NOT NULL CHECK (last4 ~ '^[0-9]{4}$'),
    spending_limit_cents bigint NOT NULL CHECK (spending_limit_cents >= 0),
    merchant_lock text NOT NULL,
    status text NOT NULL CHECK (status IN ('active', 'inactive', 'canceled'))
);

COMMENT ON TABLE intent.cards IS
    'Issuer card id, last4, limit, and status only. Never store the PAN or CVC.';

CREATE TABLE intent.receipts (
    order_id text PRIMARY KEY,
    purchase_id text NOT NULL REFERENCES intent.purchases (purchase_id),
    receipt_json jsonb NOT NULL,
    store_signature text NOT NULL,
    check_result text NOT NULL CHECK (check_result IN ('match', 'mismatch')),
    check_reason text NOT NULL DEFAULT ''
);

CREATE TABLE intent.events (
    purchase_id text NOT NULL REFERENCES intent.purchases (purchase_id),
    seq bigint NOT NULL CHECK (seq >= 1),
    idem_key text NOT NULL,
    type text NOT NULL,
    payload jsonb NOT NULL DEFAULT '{}'::jsonb,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (purchase_id, seq),
    UNIQUE (purchase_id, idem_key)
);

CREATE FUNCTION intent.reject_event_mutation() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'intent.events is append-only';
END;
$$;

CREATE TRIGGER events_append_only
    BEFORE UPDATE OR DELETE ON intent.events
    FOR EACH ROW
    EXECUTE FUNCTION intent.reject_event_mutation();

-- The only object the gateway may read. Lookup by card_id uses intent.cards_pkey.
CREATE VIEW intent.card_mandates AS
SELECT
    c.card_id,
    c.purchase_id,
    p.arm,
    m.total_cents AS mandate_total_cents,
    m.merchant_id,
    m.expires_at,
    p.agent_cart_total_cents,
    c.status AS card_status
FROM intent.cards c
JOIN intent.purchases p ON p.purchase_id = c.purchase_id
LEFT JOIN intent.mandates m ON m.purchase_id = c.purchase_id;

COMMENT ON VIEW intent.card_mandates IS
    'Gateway read-only. security_invoker stays off so the grant does not expose base tables.';
