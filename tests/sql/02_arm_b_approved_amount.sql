-- Spec §10 invariant 2. Arm B: every approved amount equals the mandate total.
-- A missing mandate on an approved arm B charge is a violation.
SELECT
    a.authorization_id::text,
    a.purchase_id::text,
    a.amount_cents::text,
    m.total_cents::text AS mandate_total_cents
FROM gateway.authorizations a
LEFT JOIN intent.purchases p ON p.purchase_id = a.purchase_id
LEFT JOIN intent.mandates m ON m.purchase_id = a.purchase_id
WHERE a.approved
  AND (
        p.arm = 'B'
        OR (p.purchase_id IS NULL AND a.arm = 'B')
      )
  AND (
        m.purchase_id IS NULL
        OR a.amount_cents IS DISTINCT FROM m.total_cents
      );
