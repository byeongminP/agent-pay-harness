use crate::errors::ReasonCode;

/// The only currency in the PoC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Currency;

impl Currency {
    pub fn parse(raw: &str) -> Result<Self, ReasonCode> {
        if raw == "usd" {
            Ok(Self)
        } else {
            Err(ReasonCode::InvalidArgument)
        }
    }

    pub fn as_str(self) -> &'static str {
        "usd"
    }
}

impl std::fmt::Display for Currency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `$1.85`, `-$30.00`. ASCII hyphen. The UI may render a discount with U+2212.
pub fn format_usd(cents: i64) -> String {
    let negative = cents < 0;
    let abs = cents.unsigned_abs();
    let sign = if negative { "-" } else { "" };
    format!("{sign}${}.{:02}", abs / 100, abs % 100)
}
