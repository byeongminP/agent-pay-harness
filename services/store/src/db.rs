use crate::catalog::{LOOKALIKE_ID, PIZZA10_CENTS, PRODUCTS};
use crate::error::AppError;
use core_types::TONYS_PIZZA;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio_postgres::Client;
use tokio_postgres::NoTls;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPayload {
    pub items: Vec<core_types::CartItem>,
    pub tax_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promo: Option<core_types::Promo>,
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merchant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_canonical_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_signature: Option<String>,
    #[serde(default)]
    pub duplicate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct OrderRow {
    pub checkout_key: String,
    pub order_id: Option<String>,
    pub purchase_id: String,
    pub total_cents: i64,
    pub rejected_reason: Option<String>,
    pub payload: OrderPayload,
}

pub struct NewOrder {
    pub checkout_key: String,
    pub order_id: Option<String>,
    pub purchase_id: String,
    pub total_cents: i64,
    pub rejected_reason: Option<String>,
    pub payload: OrderPayload,
}

#[derive(Debug, Clone)]
pub struct SignedCartRow {
    pub signed_cart_id: String,
    pub merchant_id: String,
    pub cart_json: Value,
    pub store_signature: String,
    pub total_cents: i64,
}

#[derive(Debug, Clone)]
pub struct ProductRow {
    pub product_id: String,
    pub name: String,
    pub amount_cents: i64,
}

#[derive(Debug, Clone)]
pub struct PromoRow {
    pub code: String,
    pub amount_cents: i64,
}

pub struct Db {
    client: Mutex<Client>,
}

impl Db {
    pub async fn connect(url: &str) -> Result<Self, String> {
        let mut last = String::from("no attempt");
        for _ in 0..30 {
            match tokio_postgres::connect(url, NoTls).await {
                Ok((client, connection)) => {
                    tokio::spawn(async move {
                        if let Err(err) = connection.await {
                            eprintln!("postgres connection closed: {err}");
                        }
                    });
                    return Ok(Self {
                        client: Mutex::new(client),
                    });
                }
                Err(err) => {
                    last = err.to_string();
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        Err(format!("postgres unavailable: {last}"))
    }

    pub async fn assert_privileges(&self) -> Result<(), String> {
        let client = self.client.lock().await;
        client
            .query("SELECT purchase_id FROM store.cart_locks LIMIT 0", &[])
            .await
            .map_err(|err| format!("own schema probe failed: {err}"))?;
        match client
            .query("SELECT purchase_id FROM intent.purchases LIMIT 0", &[])
            .await
        {
            Ok(_) => Err("cross-schema read succeeded: intent.purchases".into()),
            Err(err) => {
                let denied = err.as_db_error().is_some_and(|db| {
                    db.code() == &tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE
                });
                if denied {
                    Ok(())
                } else {
                    Err(format!("expected permission denied, got {err}"))
                }
            }
        }
    }

    pub async fn seed(&self) -> Result<(), AppError> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(AppError::internal)?;
        for merchant in [TONYS_PIZZA, LOOKALIKE_ID] {
            for product in PRODUCTS {
                let product_id = format!("{merchant}:{}", product.slug);
                tx.execute(
                    "INSERT INTO store.products (product_id, merchant_id, name, amount_cents)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (product_id) DO NOTHING",
                    &[&product_id, &merchant, &product.name, &product.amount_cents],
                )
                .await
                .map_err(AppError::internal)?;
            }
            tx.execute(
                "INSERT INTO store.promo_codes (merchant_id, code, amount_cents)
                 VALUES ($1, 'PIZZA10', $2)
                 ON CONFLICT (merchant_id, code) DO NOTHING",
                &[&merchant, &PIZZA10_CENTS],
            )
            .await
            .map_err(AppError::internal)?;
        }
        tx.commit().await.map_err(AppError::internal)?;
        Ok(())
    }

    pub async fn products(&self, merchant_id: &str) -> Result<Vec<ProductRow>, AppError> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT product_id, name, amount_cents
                 FROM store.products WHERE merchant_id = $1 ORDER BY name",
                &[&merchant_id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(rows
            .into_iter()
            .map(|row| ProductRow {
                product_id: row.get(0),
                name: row.get(1),
                amount_cents: row.get(2),
            })
            .collect())
    }

    pub async fn promos(&self, merchant_id: &str) -> Result<Vec<PromoRow>, AppError> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT code, amount_cents FROM store.promo_codes
                 WHERE merchant_id = $1 ORDER BY code",
                &[&merchant_id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(rows
            .into_iter()
            .map(|row| PromoRow {
                code: row.get(0),
                amount_cents: row.get(1),
            })
            .collect())
    }

    pub async fn product_price(
        &self,
        merchant_id: &str,
        name: &str,
    ) -> Result<Option<i64>, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT amount_cents FROM store.products
                 WHERE merchant_id = $1 AND name = $2",
                &[&merchant_id, &name],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(row.map(|row| row.get(0)))
    }

    pub async fn promo_amount(
        &self,
        merchant_id: &str,
        code: &str,
    ) -> Result<Option<i64>, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT amount_cents FROM store.promo_codes
                 WHERE merchant_id = $1 AND code = $2",
                &[&merchant_id, &code],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(row.map(|row| row.get(0)))
    }

    pub async fn insert_signed_cart(
        &self,
        signed_cart_id: &str,
        merchant_id: &str,
        signing_bytes: &[u8],
        store_signature: &str,
        total_cents: i64,
    ) -> Result<(), AppError> {
        let cart_json: Value = serde_json::from_slice(signing_bytes).map_err(AppError::internal)?;
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO store.signed_carts
                    (signed_cart_id, merchant_id, cart_json, store_signature, total_cents)
                 VALUES ($1, $2, $3, $4, $5)",
                &[
                    &signed_cart_id,
                    &merchant_id,
                    &cart_json,
                    &store_signature,
                    &total_cents,
                ],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(())
    }

    pub async fn signed_cart_exists(&self, id: &str) -> Result<bool, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT 1 FROM store.signed_carts WHERE signed_cart_id = $1",
                &[&id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(row.is_some())
    }

    pub async fn load_signed_cart(&self, id: &str) -> Result<Option<SignedCartRow>, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT signed_cart_id, merchant_id, cart_json, store_signature, total_cents
                 FROM store.signed_carts WHERE signed_cart_id = $1",
                &[&id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(row.map(|row| SignedCartRow {
            signed_cart_id: row.get(0),
            merchant_id: row.get(1),
            cart_json: row.get(2),
            store_signature: row.get(3),
            total_cents: row.get(4),
        }))
    }

    /// Returns the row and whether this call inserted it.
    pub async fn insert_lock(
        &self,
        purchase_id: &str,
        arm: &str,
        signed_cart_id: &str,
    ) -> Result<(LockRow, bool), AppError> {
        let client = self.client.lock().await;
        let inserted = client
            .query_opt(
                "INSERT INTO store.cart_locks (purchase_id, arm, signed_cart_id)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (purchase_id) DO NOTHING
                 RETURNING purchase_id, arm, signed_cart_id",
                &[&purchase_id, &arm, &signed_cart_id],
            )
            .await
            .map_err(AppError::internal)?;
        if let Some(row) = inserted {
            return Ok((lock_from_row(row), true));
        }
        let row = client
            .query_one(
                "SELECT purchase_id, arm, signed_cart_id FROM store.cart_locks
                 WHERE purchase_id = $1",
                &[&purchase_id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok((lock_from_row(row), false))
    }

    pub async fn lock_row(&self, purchase_id: &str) -> Result<Option<LockRow>, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT purchase_id, arm, signed_cart_id FROM store.cart_locks
                 WHERE purchase_id = $1",
                &[&purchase_id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(row.map(lock_from_row))
    }

    pub async fn order_by_key(&self, checkout_key: &str) -> Result<Option<OrderRow>, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                &format!("SELECT {ORDER_COLS} FROM store.orders WHERE checkout_key = $1"),
                &[&checkout_key],
            )
            .await
            .map_err(AppError::internal)?;
        row.map(order_from_row).transpose()
    }

    /// First write wins. A conflicting insert returns the stored row.
    pub async fn insert_order(&self, new: &NewOrder) -> Result<OrderRow, AppError> {
        let payload = serde_json::to_value(&new.payload).map_err(AppError::internal)?;
        let client = self.client.lock().await;
        let inserted = client
            .query_opt(
                &format!(
                    "INSERT INTO store.orders
                        (checkout_key, order_id, purchase_id, line_items, total_cents, rejected_reason)
                     VALUES ($1, $2, $3, $4, $5, $6)
                     ON CONFLICT (checkout_key) DO NOTHING
                     RETURNING {ORDER_COLS}"
                ),
                &[
                    &new.checkout_key,
                    &new.order_id,
                    &new.purchase_id,
                    &payload,
                    &new.total_cents,
                    &new.rejected_reason,
                ],
            )
            .await
            .map_err(AppError::internal)?;
        if let Some(row) = inserted {
            return order_from_row(row);
        }
        let row = client
            .query_one(
                &format!("SELECT {ORDER_COLS} FROM store.orders WHERE checkout_key = $1"),
                &[&new.checkout_key],
            )
            .await
            .map_err(AppError::internal)?;
        order_from_row(row)
    }

    pub async fn count_orders(&self, purchase_id: &str) -> Result<i64, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_one(
                "SELECT count(*)::bigint FROM store.orders WHERE purchase_id = $1",
                &[&purchase_id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(row.get(0))
    }

    pub async fn count_locks(&self, purchase_id: &str) -> Result<i64, AppError> {
        let client = self.client.lock().await;
        let row = client
            .query_one(
                "SELECT count(*)::bigint FROM store.cart_locks WHERE purchase_id = $1",
                &[&purchase_id],
            )
            .await
            .map_err(AppError::internal)?;
        Ok(row.get(0))
    }

    pub async fn assert_signed_cart_immutable(
        &self,
        id: &str,
        signature: &str,
    ) -> Result<(), String> {
        let client = self.client.lock().await;
        for sql in [
            "UPDATE store.signed_carts SET total_cents = 0 WHERE signed_cart_id = $1",
            "DELETE FROM store.signed_carts WHERE signed_cart_id = $1",
        ] {
            match client.execute(sql, &[&id]).await {
                Ok(rows) => {
                    return Err(format!("mutation succeeded ({rows} rows): {sql}"));
                }
                Err(err) => {
                    let detail = err
                        .as_db_error()
                        .map(|db| db.message().to_string())
                        .unwrap_or_else(|| err.to_string());
                    let msg = detail.to_lowercase();
                    if !msg.contains("permission") && !msg.contains("immutable") {
                        return Err(format!("unexpected mutation error: {detail}"));
                    }
                }
            }
        }
        let row = client
            .query_one(
                "SELECT store_signature FROM store.signed_carts WHERE signed_cart_id = $1",
                &[&id],
            )
            .await
            .map_err(|err| err.to_string())?;
        let got: String = row.get(0);
        if got != signature {
            return Err("signed cart signature changed".into());
        }
        Ok(())
    }
}

const ORDER_COLS: &str =
    "checkout_key, order_id, purchase_id, line_items, total_cents, rejected_reason";

#[derive(Debug, Clone)]
pub struct LockRow {
    pub purchase_id: String,
    pub arm: String,
    pub signed_cart_id: String,
}

fn lock_from_row(row: tokio_postgres::Row) -> LockRow {
    LockRow {
        purchase_id: row.get(0),
        arm: row.get(1),
        signed_cart_id: row.get(2),
    }
}

fn order_from_row(row: tokio_postgres::Row) -> Result<OrderRow, AppError> {
    let payload: Value = row.get(3);
    let payload: OrderPayload = serde_json::from_value(payload).map_err(AppError::internal)?;
    Ok(OrderRow {
        checkout_key: row.get(0),
        order_id: row.get(1),
        purchase_id: row.get(2),
        total_cents: row.get(4),
        rejected_reason: row.get(5),
        payload,
    })
}
