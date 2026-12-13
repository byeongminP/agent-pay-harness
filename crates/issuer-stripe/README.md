# Stripe issuer (chunk C1)

Implements the frozen `Issuer` trait against Stripe Issuing. Spec §6, §7, §8, §9, and §13.

There is no Stripe key in this repo. `STRIPE_API_KEY` and `STRIPE_WEBHOOK_SECRET` are read from the environment, the same names Compose already passes (the API key on intent, the webhook secret on gateway). Live keys (`sk_live` / `rk_live`) are refused.

## What a card create sends

`POST /v1/issuing/cards` with `Stripe-Version: 2026-11-18.endive` and:

- `Idempotency-Key: card:{purchase_id}`
- `type=virtual`, `status=active`, `currency=usd`
- `spending_controls[spending_limits][0][amount]` = the requested cents
- `spending_controls[spending_limits][0][interval]=all_time`
- `metadata[merchant_lock]` = the merchant slug (`tonys-pizza`)
- `metadata[purchase_id]`

The create fails closed unless Stripe echoes that metadata and an all-time limit of exactly those cents. A returned limit below the total is also refused. The slug is not sent as a merchant network id; that control is a private preview and this repo has no network id. See `docs/QUESTIONS.md` C1-Q1.

Unless `STRIPE_CARDHOLDER_ID` is set, the client first creates an individual cardholder with `Idempotency-Key: cardholder:{purchase_id}`.

Cancel is `POST /v1/issuing/cards/{id}` with `status=canceled` and `cancellation_reason=lost`, and no idempotency key. A repeat is success when the card is already canceled.

Reveal is `GET /v1/issuing/cards/{id}?expand[]=number&expand[]=cvc`. `Debug` redacts the PAN and CVC. Do not log the response body.

`issuer:create_card` is hit after the request is validated and before any HTTP call. The process that owns the client calls `faults::install_from_env` once at startup. A `drop` becomes `IssuerError::Unavailable`. Timeout, connect failure, HTTP 429, and 5xx are retryable; the caller retries with the same card key. Other 4xx responses are rejections.

## Async webhooks

`verify_stripe_signature` checks `Stripe-Signature`. The secret is the raw HMAC key, including the `whsec_` prefix. The signed string is `{timestamp}.{raw body}`. Only `v1` is trusted. The default tolerance is 300 seconds.

`parse_async_webhook` reads the event object's current status and ignores `previous_attributes`. `pending` is not final. `webhook_fallback` is set when `request_history` contains `webhook_timeout` or `webhook_error`. `issuing_authorization.request` is marked `realtime` so it is not treated as the async final-status event. The gateway (chunk E) should call these functions; it still owns the HTTP routes and the inbox.

## Offline verification

No key is required:

```bash
cargo run -p issuer-stripe --bin verify_stripe_issuer
```

The binary binds `127.0.0.1`, checks the form body and idempotency header, refuses a mismatched spending limit, checks cancel and reveal, and checks a signature vector computed with OpenSSL.

## Sandbox

Do this when a test key exists. Do not put the key in git.

1. In the Stripe sandbox, activate Issuing. Fund the Issuing balance with test funds (Dashboard top-up, or the test top-up API). Cards in a sandbox cannot be used outside that account.
2. In Issuing settings, set the real-time authorization timeout action to **decline**, and leave Autopilot off. Spec §15 still treats that confirmation as open. Our gateway deadline is 1.5s, inside Stripe's 2s.
3. Create a webhook endpoint for the gateway's `POST /stripe/webhook`. Subscribe at least to `issuing_authorization.created`, `issuing_authorization.updated`, `issuing_card.updated`, and `issuing_transaction.created`. Put that endpoint's `whsec_` secret in `STRIPE_WEBHOOK_SECRET` on the gateway only.
4. Put the sandbox secret key in `STRIPE_API_KEY` on intent only. It must start with `sk_test_` or `rk_test_`.
5. Optional: create one cardholder in the Dashboard and set `STRIPE_CARDHOLDER_ID` to its `ich_` id. Otherwise each purchase creates a cardholder. The placeholder billing identity is a Stripe test fixture (`123 Main Street`, San Francisco, DOB 1 Nov 1981), not a customer.
6. Point the real-time authorization webhook at the gateway's `POST /stripe/realtime-authorization`. That route belongs to chunk E. This crate parses the async events the reconciler reads.
7. `StripeIssuer::from_env()` is what intent's card broker should hold. One purchase, one card, limit equal to `spending_limit_cents(arm, mandate_total, agent_cart_total)`, merchant lock equal to the mandate merchant. Cancel the card when the purchase ends.
8. If reveal returns no number, stop. Stripe's virtual-card docs disagree about whether a sandbox returns a virtual PAN. The client fails closed and does not invent a physical card. See C1-Q4.
9. Pace any parity batch under the sandbox's rate cap (spec §15, still open, about 25 requests per second). Stripe stores idempotency keys for about 24 hours; a replay of `card:{purchase_id}` inside that window returns the same card.

`STRIPE_API_BASE` defaults to `https://api.stripe.com`. Set it only for the offline mock (`http://127.0.0.1:…`). Cleartext to any other host is refused.
