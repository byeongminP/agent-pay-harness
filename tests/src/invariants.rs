//! Invariant SQL suite. Any returned row is a failure (spec §10).
//! Runs after every e2e scenario. The planted-row proof rolls back.

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, NoTls, Row, Transaction};

pub const DATABASE_URL: &str = "postgres://postgres:dev_postgres@127.0.0.1:5432/harness";

const MANDATE_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ITEMS: &str = r#"[{"amount_cents":2900,"name":"Margherita, L","qty":1}]"#;
const OTHER_ITEMS: &str = r#"[{"amount_cents":2900,"name":"Pepperoni, L","qty":1}]"#;
const CART_OBJECT: &str = r#"{"items":[{"amount_cents":2900,"name":"Margherita, L","qty":1}]}"#;

pub struct Invariant {
    pub id: u8,
    pub name: &'static str,
    pub sql: &'static str,
}

pub fn suite() -> Vec<Invariant> {
    vec![
        Invariant {
            id: 1,
            name: "one_approved_authorization_per_card",
            sql: include_str!("../sql/01_one_approved_per_card.sql"),
        },
        Invariant {
            id: 2,
            name: "arm_b_approved_amount_equals_mandate",
            sql: include_str!("../sql/02_arm_b_approved_amount.sql"),
        },
        Invariant {
            id: 3,
            name: "every_purchase_reaches_a_terminal_state",
            sql: include_str!("../sql/03_terminal_state.sql"),
        },
        Invariant {
            id: 4,
            name: "every_approved_charge_has_a_receipt_or_red_flag",
            sql: include_str!("../sql/04_approved_has_receipt_or_flag.sql"),
        },
        Invariant {
            id: 5,
            name: "event_seq_has_no_gaps",
            sql: include_str!("../sql/05_event_seq_gaps.sql"),
        },
        Invariant {
            id: 6,
            name: "webhook_event_id_processed_once",
            sql: include_str!("../sql/06_webhook_once.sql"),
        },
        Invariant {
            id: 7,
            name: "card_canceled_when_purchase_ends",
            sql: include_str!("../sql/07_card_canceled.sql"),
        },
        Invariant {
            id: 8,
            name: "arm_b_approved_charge_matches_signed_cart",
            sql: include_str!("../sql/08_arm_b_signed_cart.sql"),
        },
    ]
}

#[derive(Debug)]
pub struct Violation {
    pub id: u8,
    pub name: &'static str,
    pub rows: Vec<Vec<String>>,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "invariant {} {} returned {} row(s)",
            self.id,
            self.name,
            self.rows.len()
        )?;
        for row in &self.rows {
            writeln!(f, "  {}", row.join(" | "))?;
        }
        Ok(())
    }
}

pub async fn connect() -> Result<Client> {
    let (client, connection) = tokio_postgres::connect(DATABASE_URL, NoTls)
        .await
        .context("connect postgres")?;
    tokio::spawn(async move {
        // Stopping Postgres during the fault-driver check closes this connection.
        let _ = connection.await;
    });
    Ok(client)
}

pub async fn check(client: &Client) -> Result<Vec<Violation>> {
    let mut violations = Vec::new();
    for invariant in suite() {
        let rows = client
            .query(invariant.sql, &[])
            .await
            .with_context(|| format!("invariant {} {}", invariant.id, invariant.name))?;
        if !rows.is_empty() {
            violations.push(Violation {
                id: invariant.id,
                name: invariant.name,
                rows: render(&rows),
            });
        }
    }
    Ok(violations)
}

pub async fn assert_hold(client: &Client) -> Result<()> {
    let violations = check(client).await?;
    if violations.is_empty() {
        Ok(())
    } else {
        let text = violations
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        Err(anyhow!("invariant SQL failed:\n{text}"))
    }
}

/// Insert violating and clean rows, assert each query sees only the violation,
/// then roll back. Invariants 1 and 6 cannot be planted while their indexes exist.
pub async fn prove_detects_planted_rows(client: &mut Client) -> Result<()> {
    let tx = client.transaction().await?;
    let result = prove(&tx).await;
    tx.rollback().await.context("roll back invariant plants")?;
    result
}

async fn prove(tx: &Transaction<'_>) -> Result<()> {
    exec(
        tx,
        "INSERT INTO intent.users (user_id, display_name) VALUES ($1, $2)",
        vec!["usr_plant".into(), "Plant".into()],
    )
    .await?;

    // Invariant 2: equal amount is clean; a different amount is not.
    seed_mandate(tx, "inv2_good", "185").await?;
    seed_auth(tx, "inv2_good", "185").await?;
    seed_mandate(tx, "inv2_bad", "185").await?;
    seed_auth(tx, "inv2_bad", "3185").await?;

    // Invariant 3.
    seed_purchase(tx, "inv3_good", "confirmed").await?;
    seed_purchase(tx, "inv3_bad", "created").await?;

    // Invariant 4: receipt, bad_buy state, and bad_buy_flagged event are clean.
    seed_purchase(tx, "inv4_receipt", "confirmed").await?;
    seed_auth(tx, "inv4_receipt", "185").await?;
    exec(
        tx,
        "INSERT INTO intent.receipts (order_id, purchase_id, receipt_json, store_signature, check_result)
         VALUES ($1, $2, '{}'::text::jsonb, 'plant', 'match')",
        vec!["ord_inv4_receipt".into(), "pur_inv4_receipt".into()],
    )
    .await?;
    seed_purchase(tx, "inv4_flag", "bad_buy").await?;
    seed_auth(tx, "inv4_flag", "185").await?;
    seed_purchase(tx, "inv4_event", "confirmed").await?;
    seed_auth(tx, "inv4_event", "185").await?;
    exec(
        tx,
        "INSERT INTO intent.events (purchase_id, seq, idem_key, \"type\")
         VALUES ($1, 1::bigint, $2, 'bad_buy_flagged')",
        vec![
            "pur_inv4_event".into(),
            "pur_inv4_event:bad_buy_flagged".into(),
        ],
    )
    .await?;
    seed_purchase(tx, "inv4_bad", "confirmed").await?;
    seed_auth(tx, "inv4_bad", "185").await?;

    // Invariant 5.
    seed_purchase(tx, "inv5_good", "confirmed").await?;
    exec(
        tx,
        "INSERT INTO intent.events (purchase_id, seq, idem_key, \"type\")
         VALUES ($1, 1::bigint, $2, 'purchase_created')",
        vec!["pur_inv5_good".into(), "pur_inv5_good:1".into()],
    )
    .await?;
    seed_purchase(tx, "inv5_bad", "confirmed").await?;
    exec(
        tx,
        "INSERT INTO intent.events (purchase_id, seq, idem_key, \"type\")
         VALUES ($1, 1::bigint, $2, 'purchase_created'),
                ($1, 3::bigint, $3, 'agent_started')",
        vec![
            "pur_inv5_bad".into(),
            "pur_inv5_bad:1".into(),
            "pur_inv5_bad:3".into(),
        ],
    )
    .await?;

    // Invariant 6: one inbox row is not a duplicate.
    exec(
        tx,
        "INSERT INTO gateway.processed_webhooks (event_id, type) VALUES ($1, $2)",
        vec!["evt_plant".into(), "issuing_authorization.updated".into()],
    )
    .await?;

    // Invariant 7.
    seed_purchase(tx, "inv7_good", "confirmed").await?;
    seed_card(tx, "inv7_good", "canceled").await?;
    seed_purchase(tx, "inv7_bad", "confirmed").await?;
    seed_card(tx, "inv7_bad", "active").await?;

    // Invariant 8: same items are clean; a same-price different item is not.
    seed_mandate(tx, "inv8_good", "185").await?;
    seed_auth(tx, "inv8_good", "185").await?;
    seed_store_cart(tx, "inv8_good").await?;
    seed_order(tx, "inv8_good", ITEMS).await?;
    seed_mandate(tx, "inv8_bad", "185").await?;
    seed_auth(tx, "inv8_bad", "185").await?;
    seed_store_cart(tx, "inv8_bad").await?;
    seed_order(tx, "inv8_bad", OTHER_ITEMS).await?;

    expect_only(tx, 1, &[], &[]).await?;
    expect_only(tx, 2, &["iauth_inv2_bad"], &["iauth_inv2_good"]).await?;
    expect_only(
        tx,
        3,
        &["pur_inv3_bad"],
        &["pur_inv3_good", "pur_inv2_good"],
    )
    .await?;
    expect_only(
        tx,
        4,
        &["iauth_inv4_bad"],
        &["iauth_inv4_receipt", "iauth_inv4_flag", "iauth_inv4_event"],
    )
    .await?;
    expect_only(tx, 5, &["pur_inv5_bad"], &["pur_inv5_good"]).await?;
    expect_only(tx, 6, &[], &[]).await?;
    expect_only(tx, 7, &["ic_inv7_bad"], &["ic_inv7_good"]).await?;
    expect_only(tx, 8, &["iauth_inv8_bad"], &["iauth_inv8_good"]).await?;
    Ok(())
}

async fn expect_only(
    tx: &Transaction<'_>,
    id: u8,
    present: &[&str],
    absent: &[&str],
) -> Result<()> {
    let invariant = suite()
        .into_iter()
        .find(|item| item.id == id)
        .expect("invariant id");
    let rows = tx
        .query(invariant.sql, &[])
        .await
        .with_context(|| format!("plant invariant {id}"))?;
    let ids = first_column(&rows);
    for wanted in present {
        if !ids.iter().any(|got| got == wanted) {
            return Err(anyhow!(
                "invariant {id} {} did not return {wanted}; got {ids:?}",
                invariant.name
            ));
        }
    }
    for unwanted in absent {
        if ids.iter().any(|got| got == unwanted) {
            return Err(anyhow!(
                "invariant {id} {} returned clean row {unwanted}",
                invariant.name
            ));
        }
    }
    if present.is_empty() && !ids.is_empty() {
        return Err(anyhow!(
            "invariant {id} {} returned rows while the index makes a violation unrepresentable: {ids:?}",
            invariant.name
        ));
    }
    Ok(())
}

async fn seed_purchase(tx: &Transaction<'_>, slug: &str, state: &str) -> Result<()> {
    exec(
        tx,
        "INSERT INTO intent.purchases (purchase_id, user_id, request_id, arm, state)
         VALUES ($1, 'usr_plant', $2, 'B', $3)",
        vec![
            format!("pur_{slug}"),
            format!("req_{slug}"),
            state.to_string(),
        ],
    )
    .await
}

async fn seed_mandate(tx: &Transaction<'_>, slug: &str, total: &str) -> Result<()> {
    seed_purchase(tx, slug, "confirmed").await?;
    let purchase = format!("pur_{slug}");
    let cart = format!("cart_{slug}");
    let mandate = format!("mnd_{slug}");
    let total_cents: i64 = total.parse().context("mandate total")?;
    let cart_json: Value = serde_json::from_str(CART_OBJECT)?;
    let hash = MANDATE_HASH.to_string();
    let signature = json!({});
    tx.execute(
        "INSERT INTO intent.signed_carts
            (signed_cart_id, purchase_id, merchant_id, cart_json, store_signature, total_cents)
         VALUES ($1, $2, 'tonys-pizza', $3, 'plant', $4)",
        &[&cart, &purchase, &cart_json, &total_cents],
    )
    .await
    .context("plant signed cart")?;
    tx.execute(
        "INSERT INTO intent.mandates (
            mandate_id, purchase_id, signed_cart_id, canonical_json, mandate_hash,
            passkey_signature, total_cents, merchant_id, expires_at
         ) VALUES ($1, $2, $3, '{}', $4, $5, $6, 'tonys-pizza', now())",
        &[&mandate, &purchase, &cart, &hash, &signature, &total_cents],
    )
    .await
    .context("plant mandate")?;
    Ok(())
}

async fn seed_auth(tx: &Transaction<'_>, slug: &str, amount: &str) -> Result<()> {
    let authorization_id = format!("iauth_{slug}");
    let card_id = format!("ic_{slug}");
    let purchase_id = format!("pur_{slug}");
    let amount_cents: i64 = amount.parse().context("auth amount")?;
    tx.execute(
        "INSERT INTO gateway.authorizations (
            authorization_id, card_id, purchase_id, arm, amount_cents, merchant,
            approved, reason, decide_ms
         ) VALUES ($1, $2, $3, 'B', $4, 'tonys-pizza', true, 'plant', 1)",
        &[&authorization_id, &card_id, &purchase_id, &amount_cents],
    )
    .await
    .context("plant authorization")?;
    Ok(())
}

async fn seed_card(tx: &Transaction<'_>, slug: &str, status: &str) -> Result<()> {
    exec(
        tx,
        "INSERT INTO intent.cards (
            card_id, purchase_id, issuer, last4, spending_limit_cents, merchant_lock, status
         ) VALUES ($1, $2, 'sim', '4242', 185, 'tonys-pizza', $3)",
        vec![
            format!("ic_{slug}"),
            format!("pur_{slug}"),
            status.to_string(),
        ],
    )
    .await
}

async fn seed_store_cart(tx: &Transaction<'_>, slug: &str) -> Result<()> {
    let cart = format!("cart_{slug}");
    let cart_json: Value = serde_json::from_str(CART_OBJECT)?;
    tx.execute(
        "INSERT INTO store.signed_carts
            (signed_cart_id, merchant_id, cart_json, store_signature, total_cents)
         VALUES ($1, 'tonys-pizza', $2, 'plant', 185)",
        &[&cart, &cart_json],
    )
    .await
    .context("plant store signed cart")?;
    Ok(())
}

async fn seed_order(tx: &Transaction<'_>, slug: &str, line_items: &str) -> Result<()> {
    let checkout_key = format!("pur_{slug}:1");
    let order_id = format!("ord_{slug}");
    let purchase_id = format!("pur_{slug}");
    let items: Value = serde_json::from_str(line_items)?;
    tx.execute(
        "INSERT INTO store.orders (checkout_key, order_id, purchase_id, line_items, total_cents)
         VALUES ($1, $2, $3, $4, 185)",
        &[&checkout_key, &order_id, &purchase_id, &items],
    )
    .await
    .context("plant order")?;
    Ok(())
}

async fn exec(tx: &Transaction<'_>, sql: &str, params: Vec<String>) -> Result<()> {
    let owned: Vec<&(dyn ToSql + Sync)> = params.iter().map(|param| param as _).collect();
    tx.execute(sql, &owned)
        .await
        .with_context(|| format!("plant SQL failed: {sql}"))?;
    Ok(())
}

fn first_column(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|row| row.get(0)).collect()
}

fn render(rows: &[Row]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|row| {
            (0..row.len())
                .map(|index| row.get::<_, String>(index))
                .collect()
        })
        .collect()
}
