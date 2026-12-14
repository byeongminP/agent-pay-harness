-- Spec §10 invariant 3. Every purchase reaches a terminal state.
SELECT purchase_id::text, state::text
FROM intent.purchases
WHERE state NOT IN ('confirmed', 'bad_buy', 'expired', 'agent_failed');
