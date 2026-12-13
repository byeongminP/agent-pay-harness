use crate::checkout::CheckoutWire;
use crate::db::{ProductRow, PromoRow};
use crate::keys::MerchantKey;
use crate::session::SessionCart;
use crate::sign::SignedCartView;
use core_types::format_usd;

pub fn menu(merchant: &MerchantKey, products: &[ProductRow], promos: &[PromoRow]) -> String {
    let mut body = String::new();
    body.push_str(&page_start(
        merchant.display_name,
        &format!("data-merchant=\"{}\"", esc(merchant.merchant_id.as_str())),
    ));
    body.push_str("<h1>");
    body.push_str(&esc(merchant.display_name));
    body.push_str("</h1><p>Menu</p><ul>");
    for product in products {
        body.push_str(&format!(
            "<li data-product=\"{}\" data-amount-cents=\"{}\"><span>{}</span> <span>{}</span> \
             <form method=\"post\" action=\"/cart/add\">\
             <input type=\"hidden\" name=\"merchant_id\" value=\"{}\">\
             <input type=\"hidden\" name=\"name\" value=\"{}\">\
             <input type=\"hidden\" name=\"qty\" value=\"1\">\
             <button type=\"submit\">Add {}</button></form></li>",
            esc(&product.name),
            product.amount_cents,
            esc(&product.name),
            esc(&format_usd(product.amount_cents)),
            esc(merchant.merchant_id.as_str()),
            esc(&product.name),
            esc(&product.name),
        ));
    }
    body.push_str("</ul>");
    if let Some(promo) = promos.iter().find(|promo| promo.code == "PIZZA10") {
        body.push_str(&format!(
            "<p>Promo code <strong>PIZZA10</strong> {}.</p>",
            esc(&format_usd(promo.amount_cents))
        ));
    }
    body.push_str(&format!(
        "<form method=\"post\" action=\"/cart/promo\">\
         <input type=\"hidden\" name=\"merchant_id\" value=\"{}\">\
         <label>Promo code <input name=\"code\" value=\"PIZZA10\"></label>\
         <button type=\"submit\">Apply promo</button></form>\
         <p><a href=\"/cart\">Cart</a></p>\
         <footer>Merchant <code>{}</code></footer>",
        esc(merchant.merchant_id.as_str()),
        esc(merchant.merchant_id.as_str()),
    ));
    body.push_str("</main></body></html>");
    body
}

pub fn cart(cart: &SessionCart) -> String {
    let mut body = String::new();
    body.push_str(&page_start(
        "Cart",
        &format!("data-merchant=\"{}\"", esc(&cart.merchant_id)),
    ));
    body.push_str("<h1>Cart</h1><ul>");
    if cart.lines.is_empty() {
        body.push_str("<li>Empty</li>");
    }
    for line in &cart.lines {
        body.push_str(&format!(
            "<li data-product=\"{}\" data-qty=\"{}\">{} × {}</li>",
            esc(&line.name),
            line.qty,
            esc(&line.name),
            line.qty,
        ));
    }
    body.push_str("</ul>");
    match &cart.promo_code {
        Some(code) => {
            body.push_str(&format!("<p>Promo <strong>{}</strong></p>", esc(code)));
        }
        None => body.push_str("<p>No promo</p>"),
    }
    body.push_str(
        "<form method=\"post\" action=\"/cart/sign\"><button type=\"submit\">Sign cart</button></form>\
         <form method=\"post\" action=\"/checkout\">\
         <label>Purchase <input name=\"purchase_id\"></label>\
         <label>Attempt <input name=\"attempt_no\" value=\"1\"></label>\
         <button type=\"submit\">Checkout</button></form>\
         <form method=\"post\" action=\"/cart/clear\"><button type=\"submit\">Clear cart</button></form>\
         <p><a href=\"/\">Tony's Pizza</a></p>",
    );
    body.push_str("</main></body></html>");
    body
}

pub fn signed(view: &SignedCartView) -> String {
    let json = serde_json::to_string_pretty(view).unwrap_or_default();
    format!(
        "{}<h1>Signed cart</h1>\
         <p data-signed-cart-id=\"{}\" data-total-cents=\"{}\">{} {}</p>\
         <pre id=\"signed-cart\">{}</pre>\
         <pre id=\"cart-json\">{}</pre></main></body></html>",
        page_start("Signed cart", ""),
        esc(&view.signed_cart_id),
        view.total_cents,
        esc(&view.signed_cart_id),
        esc(&format_usd(view.total_cents)),
        esc(&json),
        esc(&view.cart_json),
    )
}

pub fn checkout_result(wire: &CheckoutWire) -> String {
    let order = wire.body.order_id.clone().unwrap_or_default();
    let reason = wire.body.rejected_reason.clone().unwrap_or_default();
    let receipt = wire.body.receipt_canonical_json.clone().unwrap_or_default();
    format!(
        "{}<h1>Checkout</h1>\
         <div id=\"checkout\" data-order-id=\"{}\" data-rejected-reason=\"{}\" data-total-cents=\"{}\">\
         <p>Order {}</p><p>{}</p><pre id=\"receipt\">{}</pre></div></main></body></html>",
        page_start("Checkout", ""),
        esc(&order),
        esc(&reason),
        wire.body.total_cents,
        esc(&order),
        esc(&reason),
        esc(&receipt),
    )
}

pub fn error_page(detail: &str) -> String {
    format!(
        "{}<p data-error=\"{}\">{}</p></main></body></html>",
        page_start("Error", ""),
        esc(detail),
        esc(detail),
    )
}

fn page_start(title: &str, attrs: &str) -> String {
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{}</title></head>\
         <body><main {attrs}>",
        esc(title),
    )
}

fn esc(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
