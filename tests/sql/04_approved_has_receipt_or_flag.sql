-- Spec §10 invariant 4. Every approved charge has a receipt or a red flag.
-- A receipt row counts (match or mismatch). A red flag is purchase state
-- bad_buy, or an event of type bad_buy_flagged. No time grace.
SELECT a.authorization_id::text, a.purchase_id::text
FROM gateway.authorizations a
WHERE a.approved
  AND NOT EXISTS (
        SELECT 1
        FROM intent.receipts r
        WHERE r.purchase_id = a.purchase_id
      )
  AND NOT EXISTS (
        SELECT 1
        FROM intent.purchases p
        WHERE p.purchase_id = a.purchase_id
          AND p.state = 'bad_buy'
      )
  AND NOT EXISTS (
        SELECT 1
        FROM intent.events e
        WHERE e.purchase_id = a.purchase_id
          AND e.type = 'bad_buy_flagged'
      );
