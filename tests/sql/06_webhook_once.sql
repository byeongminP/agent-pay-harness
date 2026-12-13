-- Spec §10 invariant 6. Every webhook event id is processed exactly once.
-- processed_webhooks.event_id is the primary key, so a duplicate cannot be
-- stored. This query is the backstop if that key is ever dropped.
SELECT event_id::text, count(*)::text
FROM gateway.processed_webhooks
GROUP BY event_id
HAVING count(*) > 1;
