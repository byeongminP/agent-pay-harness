-- Spec §10 invariant 7. Every card is canceled once its purchase ends.
SELECT c.card_id::text, c.purchase_id::text, c.status::text, p.state::text
FROM intent.cards c
JOIN intent.purchases p ON p.purchase_id = c.purchase_id
WHERE p.state IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')
  AND c.status <> 'canceled';
