//! Canonical, numerically ordered identities for target release labels.

use crate::error::{ErrorCode, Refused, Result};
use serde_json::Value;
use std::fmt;

/// Parsed release target such as `1`, `2.1`, or `2.10` with trailing zero components stripped.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReleaseId(Vec<u64>);

impl ReleaseId {
    /// Parses an integer (`>= 1`) or dotted numeric string (`"2.10"`).
    pub fn parse(value: &Value) -> Result<Self> {
        match value {
            Value::Number(n) => {
                if let Some(i) = n.as_u64() {
                    if i >= 1 {
                        return Ok(Self(vec![i]));
                    }
                }
                Err(Refused::new(
                    ErrorCode::Validation,
                    "release must begin with a positive component",
                ))
            }
            Value::String(s) => Self::parse_str(s),
            _ => Err(Refused::new(
                ErrorCode::Validation,
                "release must be a positive integer or dotted numeric label",
            )),
        }
    }

    pub fn parse_str(text: &str) -> Result<Self> {
        if text.is_empty() {
            return Err(Refused::new(
                ErrorCode::Validation,
                "release must be a positive integer or dotted numeric label",
            ));
        }
        let mut parts = Vec::new();
        for seg in text.split('.') {
            if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Refused::new(
                    ErrorCode::Validation,
                    "release must be a positive integer or dotted numeric label",
                ));
            }
            let num = seg.parse::<u64>().map_err(|_| {
                Refused::new(ErrorCode::Validation, "release component is too large")
            })?;
            parts.push(num);
        }
        if parts[0] < 1 {
            return Err(Refused::new(
                ErrorCode::Validation,
                "release must begin with a positive component",
            ));
        }
        while parts.len() > 1 && parts.last() == Some(&0) {
            parts.pop();
        }
        Ok(Self(parts))
    }

    pub fn components(&self) -> &[u64] {
        &self.0
    }

    /// Integer for single-component releases, canonical dotted string otherwise.
    pub fn to_json_value(&self) -> Value {
        if self.0.len() == 1 {
            Value::Number(self.0[0].into())
        } else {
            Value::String(self.to_string())
        }
    }
}

impl fmt::Display for ReleaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (idx, part) in self.0.iter().enumerate() {
            if idx > 0 {
                f.write_str(".")?;
            }
            write!(f, "{part}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_order_and_trailing_zero_normalization() {
        let r2 = ReleaseId::parse(&json!(2)).unwrap();
        let r2_0 = ReleaseId::parse(&json!("2.0")).unwrap();
        let r2_1 = ReleaseId::parse(&json!("2.1")).unwrap();
        let r2_10 = ReleaseId::parse(&json!("2.10")).unwrap();

        assert_eq!(r2, r2_0);
        assert_eq!(r2_0.to_json_value(), json!(2));
        assert!(r2 < r2_1);
        assert!(r2_1 < r2_10);
        assert_eq!(r2_10.to_string(), "2.10");
    }

    #[test]
    fn rejects_zero_negative_and_non_numeric() {
        assert!(ReleaseId::parse(&json!(0)).is_err());
        assert!(ReleaseId::parse(&json!("0.1")).is_err());
        assert!(ReleaseId::parse(&json!("v1.0")).is_err());
        assert!(ReleaseId::parse(&json!(true)).is_err());
    }
}
