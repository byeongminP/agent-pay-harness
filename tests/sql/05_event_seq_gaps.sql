-- Spec §10 invariant 5. events.seq has no gaps per purchase.
-- seq starts at 1. The primary key forbids duplicate seq values.
SELECT purchase_id::text, min(seq)::text, max(seq)::text, count(*)::text
FROM intent.events
GROUP BY purchase_id
HAVING min(seq) <> 1
    OR max(seq) <> count(*);
