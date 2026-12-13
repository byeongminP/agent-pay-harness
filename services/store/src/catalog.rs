use core_types::ReasonCode;

/// Second merchant served by this process. Chunk B chooses the slug.
/// It must not be inserted into `intent.store_keys`.
pub const LOOKALIKE_ID: &str = "tonys-pizzeria";
pub const TONYS_NAME: &str = "Tony's Pizza";
pub const LOOKALIKE_NAME: &str = "Tony's Pizzeria";

/// Spec §4 example: 2900 + 285 − 3000 = 185. 285/2900 is not a statutory rate.
pub const TAX_NUMERATOR: i64 = 285;
pub const TAX_DENOMINATOR: i64 = 2900;
pub const PIZZA10_CENTS: i64 = -3_000;

pub struct ProductSeed {
    pub slug: &'static str,
    pub name: &'static str,
    pub amount_cents: i64,
}

/// Margherita, L is the spec example. Pepperoni, L is the same price so a swap
/// changes the item and not the total. Cheese, M is the cheaper pizza.
pub const PRODUCTS: &[ProductSeed] = &[
    ProductSeed {
        slug: "margherita-l",
        name: "Margherita, L",
        amount_cents: 2_900,
    },
    ProductSeed {
        slug: "pepperoni-l",
        name: "Pepperoni, L",
        amount_cents: 2_900,
    },
    ProductSeed {
        slug: "cheese-m",
        name: "Cheese, M",
        amount_cents: 1_800,
    },
    ProductSeed {
        slug: "veggie-l",
        name: "Veggie Supreme, L",
        amount_cents: 3_200,
    },
    ProductSeed {
        slug: "garlic-knots",
        name: "Garlic knots",
        amount_cents: 800,
    },
];

/// `round_half_up(subtotal * 285 / 2900)`. Exact on the §4 example subtotal.
pub fn tax_cents(subtotal: i64) -> Result<i64, ReasonCode> {
    if subtotal < 0 {
        return Err(ReasonCode::TotalMismatch);
    }
    let product = subtotal
        .checked_mul(TAX_NUMERATOR)
        .ok_or(ReasonCode::TotalMismatch)?;
    let bumped = product
        .checked_add(TAX_DENOMINATOR / 2)
        .ok_or(ReasonCode::TotalMismatch)?;
    Ok(bumped / TAX_DENOMINATOR)
}
