CREATE TABLE gateway.authorizations (
    authorization_id text PRIMARY KEY,
    card_id text NOT NULL,
    purchase_id text NOT NULL,
    arm text NOT NULL CHECK (arm IN ('A', 'B')),
    amount_cents bigint NOT NULL,
    merchant text NOT NULL,
    approved boolean NOT NULL,
    reason text NOT NULL,
    decide_ms integer NOT NULL CHECK (decide_ms >= 0),
    deadline_hit boolean NOT NULL DEFAULT false,
    final_status text,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- Second approval for the same card fails the insert and the gateway declines.
CREATE UNIQUE INDEX authorizations_one_approved_per_card
    ON gateway.authorizations (card_id)
    WHERE approved;

CREATE INDEX authorizations_purchase_idx
    ON gateway.authorizations (purchase_id);

CREATE TABLE gateway.processed_webhooks (
    event_id text PRIMARY KEY,
    type text NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now()
);
