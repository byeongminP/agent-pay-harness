-- Local compose credentials only. These are not production secrets.
-- Stripe keys are never created here.

CREATE SCHEMA intent;
CREATE SCHEMA gateway;
CREATE SCHEMA runner;
CREATE SCHEMA store;

CREATE ROLE intent_app LOGIN PASSWORD 'dev_intent';
CREATE ROLE gateway_app LOGIN PASSWORD 'dev_gateway';
CREATE ROLE runner_app LOGIN PASSWORD 'dev_runner';
CREATE ROLE store_app LOGIN PASSWORD 'dev_store';
