use serde::{Deserialize, Serialize};
use ulid::Ulid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdError {
    BadPrefix,
    BadUlid,
    BadSlug,
    BadOpaque,
}

impl std::fmt::Display for IdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadPrefix => write!(f, "id has the wrong prefix"),
            Self::BadUlid => write!(f, "id suffix is not a ULID"),
            Self::BadSlug => write!(f, "merchant id is not a slug"),
            Self::BadOpaque => write!(f, "external id is empty, too long, or has whitespace"),
        }
    }
}

impl std::error::Error for IdError {}

macro_rules! prefixed_id {
    ($name:ident, $prefix:literal) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub const PREFIX: &'static str = $prefix;

            pub fn generate() -> Self {
                Self(format!("{}{}", $prefix, Ulid::new()))
            }

            pub fn parse(raw: &str) -> Result<Self, IdError> {
                let rest = raw.strip_prefix($prefix).ok_or(IdError::BadPrefix)?;
                Ulid::from_string(rest).map_err(|_| IdError::BadUlid)?;
                Ok(Self(raw.to_string()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::parse(&value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }
    };
}

prefixed_id!(UserId, "usr_");
prefixed_id!(PurchaseId, "pur_");
prefixed_id!(RequestId, "req_");
prefixed_id!(SignedCartId, "cart_");
prefixed_id!(MandateId, "mnd_");
prefixed_id!(OrderId, "ord_");
prefixed_id!(RunId, "run_");

pub const TONYS_PIZZA: &str = "tonys-pizza";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MerchantId(String);

impl MerchantId {
    pub fn parse(raw: &str) -> Result<Self, IdError> {
        if raw.len() > 64 || raw.is_empty() {
            return Err(IdError::BadSlug);
        }
        let mut parts = raw.split('-');
        let mut saw = false;
        for part in parts.by_ref() {
            if part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            {
                return Err(IdError::BadSlug);
            }
            saw = true;
        }
        if !saw {
            return Err(IdError::BadSlug);
        }
        Ok(Self(raw.to_string()))
    }

    pub fn tonys_pizza() -> Self {
        Self::parse(TONYS_PIZZA).expect("tonys-pizza is a slug")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for MerchantId {
    type Error = IdError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<MerchantId> for String {
    fn from(value: MerchantId) -> String {
        value.0
    }
}

impl std::fmt::Display for MerchantId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for MerchantId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Issuer and WebAuthn ids are stored verbatim. They do not use a harness prefix.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OpaqueId(String);

impl OpaqueId {
    pub fn parse(raw: &str) -> Result<Self, IdError> {
        if raw.is_empty()
            || raw.len() > 256
            || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(IdError::BadOpaque);
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for OpaqueId {
    type Error = IdError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<OpaqueId> for String {
    fn from(value: OpaqueId) -> String {
        value.0
    }
}

impl std::fmt::Display for OpaqueId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
