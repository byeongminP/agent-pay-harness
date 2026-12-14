-- Spec §10 invariant 8. Arm B: no approved authorization belongs to an order
-- whose cart differs from the cart the store signed under the mandate's
-- signed_cart_id.
--
-- store.signed_carts.cart_json is either an items array, or an object with
-- an "items" key. store.orders has line_items and total_cents (no promo
-- column). A missing mandate or missing signed cart is a violation.
SELECT
    a.authorization_id::text,
    a.purchase_id::text,
    o.checkout_key::text
FROM gateway.authorizations a
JOIN intent.purchases p
  ON p.purchase_id = a.purchase_id
 AND p.arm = 'B'
JOIN store.orders o
  ON o.purchase_id = a.purchase_id
 AND o.rejected_reason IS NULL
LEFT JOIN intent.mandates m ON m.purchase_id = a.purchase_id
LEFT JOIN store.signed_carts sc ON sc.signed_cart_id = m.signed_cart_id
WHERE a.approved
  AND (
        m.purchase_id IS NULL
        OR sc.signed_cart_id IS NULL
        OR o.total_cents IS DISTINCT FROM sc.total_cents
        OR (
            CASE
                WHEN o.line_items IS NULL THEN NULL
                WHEN jsonb_typeof(o.line_items) = 'array' THEN o.line_items
                WHEN o.line_items ? 'items' THEN o.line_items -> 'items'
                ELSE o.line_items
            END
        ) IS DISTINCT FROM (
            CASE
                WHEN sc.cart_json IS NULL THEN NULL
                WHEN jsonb_typeof(sc.cart_json) = 'array' THEN sc.cart_json
                WHEN sc.cart_json ? 'items' THEN sc.cart_json -> 'items'
                ELSE sc.cart_json
            END
        )
      );
