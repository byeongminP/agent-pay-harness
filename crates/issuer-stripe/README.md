# Stripe issuer

Implements the `Issuer` trait against Stripe Issuing.

There is no Stripe key in this repo. `STRIPE_API_KEY` and `STRIPE_WEBHOOK_SECRET` are read from the environment, the same names Compose already passes (the API key on intent, the webhook secret on gateway). Live keys (`sk_live` / `rk_live`) are refused.

## What a card create sends

`POST /v1/issuing/cards` with `Stripe-Version: 2026-11-18.endive` and:

- `Idempotency-Key: card:{purchase_id}`
- `type=virtual`, `status=active`, `currency=usd`
- `spending_controls[spending_limits][0][amount]` = the requested cents
- `spending_controls[spending_limits][0][interval]=all_time`
- `metadata[merchant_lock]` = the merchant slug (`tonys-pizza`)
- `metadata[purchase_id]`

The create fails closed unless Stripe echoes that metadata and an all-time limit of exactly those cents. A returned limit below the total is also refused. The slug is not sent as a merchant network id; that control is a private preview and this repo has no network id.

Unless `STRIPE_CARDHOLDER_ID` is set, the client first creates an individual cardholder with `Idempotency-Key: cardholder:{purchase_id}`.

Cancel is `POST /v1/issuing/cards/{id}` with `status=canceled` and `cancellation_reason=lost`, and no idempotency key. A repeat is success when the card is already canceled.

Reveal is `GET /v1/issuing/cards/{id}?expand[]=number&expand[]=cvc`. `Debug` redacts the PAN and CVC. Do not log the response body.

`issuer:create_card` is hit after the request is validated and before any HTTP call. The process that owns the client calls `faults::install_from_env` once at startup. A `drop` becomes `IssuerError::Unavailable`. Timeout, connect failure, HTTP 429, and 5xx are retryable; the caller retries with the same card key. Other 4xx responses are rejections.

## Sandbox

Do this when a test key exists. Do not put the key in git.

1. In the Stripe sandbox, activate Issuing. Fund the Issuing balance with test funds (Dashboard top-up, or the test top-up API). Cards in a sandbox cannot be used outside that account.
2. In Issuing settings, set the real-time authorization timeout action to **decline**, and leave Autopilot off. Confirm this setting in the Stripe dashboard; it is not checked from code. Our gateway deadline is 1.5s, inside Stripe's 2s.
3. Create a webhook endpoint for the gateway's `POST /stripe/webhook`. Subscribe at least to `issuing_authorization.created`, `issuing_authorization.updated`, `issuing_card.updated`, and `issuing_transaction.created`. Put that endpoint's `whsec_` secret in `STRIPE_WEBHOOK_SECRET` on the gateway only.
4. Put the sandbox secret key in `STRIPE_API_KEY` on intent only. It must start with `sk_test_` or `rk_test_`.
5. Optional: create one cardholder in the Dashboard and set `STRIPE_CARDHOLDER_ID` to its `ich_` id. Otherwise each purchase creates a cardholder. The placeholder billing identity is a Stripe test fixture (`123 Main Street`, San Francisco, DOB 1 Nov 1981), not a customer.
6. Point the real-time authorization webhook at the gateway's `POST /stripe/realtime-authorization`. The gateway owns that route and its inbox; this crate only creates, cancels and reveals cards.
7. `StripeIssuer::from_env()` is what intent's card broker should hold. One purchase, one card, limit equal to `spending_limit_cents(arm, mandate_total, agent_cart_total)`, merchant lock equal to the mandate merchant. Cancel the card when the purchase ends.
8. If reveal returns no number, stop. Stripe's virtual-card docs disagree about whether a sandbox returns a virtual PAN. The client fails closed and does not invent a physical card.
9. Pace any parity batch under the sandbox's rate cap (about 25 requests per second; not confirmed). Stripe stores idempotency keys for about 24 hours; a replay of `card:{purchase_id}` inside that window returns the same card.

`STRIPE_API_BASE` defaults to `https://api.stripe.com`. Set it only for the offline mock (`http://127.0.0.1:…`). Cleartext to any other host is refused.
