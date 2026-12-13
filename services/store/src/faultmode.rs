/// Store receipt fault modes from spec §10. Separate from `FAULT=`.
///
/// One mode at a time. Applied only after a checkout has passed the cart lock
/// and is about to be stored as a charge. Rejections are not rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreFault {
    Off,
    NoReceipt,
    WrongItem,
    Duplicate,
    Slow { delay_ms: u64 },
}

impl StoreFault {
    pub fn from_env() -> Result<Self, String> {
        let raw = std::env::var("STORE_FAULT").unwrap_or_default();
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(Self::Off);
        }
        match raw {
            "no_receipt" | "withhold_receipt" => Ok(Self::NoReceipt),
            "wrong_item" => Ok(Self::WrongItem),
            "duplicate" | "duplicate_receipt" => Ok(Self::Duplicate),
            "slow" | "slow_response" => Ok(Self::Slow { delay_ms: 3_000 }),
            other => parse_slow(other),
        }
    }
}

fn parse_slow(raw: &str) -> Result<StoreFault, String> {
    let Some(ms) = raw.strip_prefix("slow:") else {
        return Err(format!(
            "bad STORE_FAULT {raw}; expected no_receipt, wrong_item, duplicate, slow, or slow:<ms>"
        ));
    };
    if ms.is_empty() || !ms.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad STORE_FAULT delay {raw}"));
    }
    let delay_ms: u64 = ms
        .parse()
        .map_err(|_| format!("bad STORE_FAULT delay {raw}"))?;
    if delay_ms == 0 || delay_ms > 60_000 {
        return Err("STORE_FAULT slow delay must be 1..=60000 ms".into());
    }
    Ok(StoreFault::Slow { delay_ms })
}
