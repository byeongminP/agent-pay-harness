-- Spec §10 invariant 1. At most one approved authorization per card.
-- The partial unique index also enforces this. Any row here is a failure.
SELECT card_id::text, count(*)::text AS approved_count
FROM gateway.authorizations
WHERE approved
GROUP BY card_id
HAVING count(*) > 1;
