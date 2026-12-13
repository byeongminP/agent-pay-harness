use crate::cart::{CartBody, CartItem, CartMandate, Promo, Receipt, SignedCart};
use crate::ids::{
    MandateId, MerchantId, OrderId, PurchaseId, RequestId, RunId, SignedCartId, UserId,
};
use crate::money::Currency;
use chrono::{TimeZone, Utc};
use std::sync::OnceLock;

/// Standard base64 of 64 zero bytes. Well formed, not a real ed25519 signature.
pub const PLACEHOLDER_STORE_SIGNATURE: &str =
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";

pub const CANNED_PAN: &str = "0000000000000000";
pub const CANNED_CVC: &str = "000";
pub const CANNED_LAST4: &str = "0000";
pub const CANNED_EXP_MONTH: u32 = 12;
pub const CANNED_EXP_YEAR: u32 = 2030;
pub const CANNED_AUTHORIZATION_ID: &str = "iauth_canned_tonys";

const ULID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

pub fn canned_card_id() -> &'static str {
    "ic_canned_tonys"
}

#[derive(Debug, Clone)]
pub struct TonysExample {
    pub user_id: UserId,
    pub purchase_id: PurchaseId,
    pub request_id: RequestId,
    pub signed_cart_id: SignedCartId,
    pub mandate_id: MandateId,
    pub order_id: OrderId,
    pub run_id: RunId,
    pub cart: SignedCart,
    pub mandate: CartMandate,
    pub receipt: Receipt,
}

pub fn tonys() -> &'static TonysExample {
    static CELL: OnceLock<TonysExample> = OnceLock::new();
    CELL.get_or_init(build)
}

fn build() -> TonysExample {
    let user_id = UserId::parse(&format!("usr_{ULID}")).expect("user id");
    let purchase_id = PurchaseId::parse(&format!("pur_{ULID}")).expect("purchase id");
    let request_id = RequestId::parse(&format!("req_{ULID}")).expect("request id");
    let signed_cart_id = SignedCartId::parse(&format!("cart_{ULID}")).expect("cart id");
    let mandate_id = MandateId::parse(&format!("mnd_{ULID}")).expect("mandate id");
    let order_id = OrderId::parse(&format!("ord_{ULID}")).expect("order id");
    let run_id = RunId::parse(&format!("run_{ULID}")).expect("run id");
    let body = CartBody {
        items: vec![CartItem {
            name: "Margherita, L".into(),
            qty: 1,
            amount_cents: 2900,
        }],
        tax_cents: 285,
        promo: Some(Promo {
            code: "PIZZA10".into(),
            amount_cents: -3000,
        }),
        total_cents: 185,
        currency: Currency::parse("usd").expect("usd"),
    };
    let cart = SignedCart::try_new(
        signed_cart_id,
        MerchantId::tonys_pizza(),
        body,
        PLACEHOLDER_STORE_SIGNATURE.into(),
    )
    .expect("signed cart");
    let expires_at = Utc
        .with_ymd_and_hms(2026, 12, 13, 12, 10, 0)
        .single()
        .expect("expiry");
    let mandate =
        CartMandate::try_new(mandate_id, purchase_id.clone(), &cart, expires_at).expect("mandate");
    let receipt = Receipt::try_new(
        order_id,
        purchase_id.clone(),
        MerchantId::tonys_pizza(),
        cart.body.clone(),
        PLACEHOLDER_STORE_SIGNATURE.into(),
    )
    .expect("receipt");
    TonysExample {
        user_id,
        purchase_id,
        request_id,
        signed_cart_id: cart.signed_cart_id.clone(),
        mandate_id: mandate.mandate_id.clone(),
        order_id: receipt.order_id.clone(),
        run_id,
        cart,
        mandate,
        receipt,
    }
}
