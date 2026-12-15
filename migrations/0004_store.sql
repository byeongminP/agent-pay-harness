CREATE TABLE store.products (
    product_id text PRIMARY KEY,
    merchant_id text NOT NULL,
    name text NOT NULL,
    amount_cents bigint NOT NULL CHECK (amount_cents >= 0),
    UNIQUE (merchant_id, name)
);

CREATE TABLE store.promo_codes (
    merchant_id text NOT NULL,
    code text NOT NULL,
    amount_cents bigint NOT NULL,
    PRIMARY KEY (merchant_id, code)
);

-- Immutable after insert. The store service must not UPDATE this table.
CREATE TABLE store.signed_carts (
    signed_cart_id text PRIMARY KEY,
    merchant_id text NOT NULL,
    cart_json jsonb NOT NULL,
    store_signature text NOT NULL,
    total_cents bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE FUNCTION store.reject_signed_cart_mutation() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'store.signed_carts is immutable after signing';
END;
$$;

CREATE TRIGGER signed_carts_immutable
    BEFORE UPDATE OR DELETE ON store.signed_carts
    FOR EACH ROW
    EXECUTE FUNCTION store.reject_signed_cart_mutation();

-- Arm B locks signed_cart_id. Arm A stores an empty signed_cart_id and no lock.
CREATE TABLE store.cart_locks (
    purchase_id text PRIMARY KEY,
    arm text NOT NULL CHECK (arm IN ('A', 'B')),
    signed_cart_id text NOT NULL DEFAULT '',
    locked_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        (arm = 'B' AND signed_cart_id <> '')
        OR (arm = 'A' AND signed_cart_id = '')
    )
);

-- checkout_key is {purchase_id}:{attempt_no}. A rejection is stored on the same row.
CREATE TABLE store.orders (
    checkout_key text PRIMARY KEY,
    order_id text,
    purchase_id text NOT NULL,
    line_items jsonb NOT NULL,
    total_cents bigint NOT NULL,
    rejected_reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        rejected_reason IS NULL
        OR rejected_reason IN ('cart_mismatch', 'missing_lock')
    ),
    CHECK (
        (rejected_reason IS NULL AND order_id IS NOT NULL)
        OR rejected_reason IS NOT NULL
    )
);

CREATE UNIQUE INDEX orders_order_id_unique
    ON store.orders (order_id)
    WHERE order_id IS NOT NULL;

CREATE INDEX orders_purchase_idx
    ON store.orders (purchase_id);
