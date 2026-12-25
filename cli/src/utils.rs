use crate::error::Error;
use crate::result::Result;
use kaspa_wallet_core::utils::try_kaspa_str_to_sompi;
use std::fmt::Display;

/// Parses a non-negative Kaspa amount into sompi, exactly (without going through floating point)
fn parse_kaspa_as_sompi<S: ToString + Display>(kaspa_amount: S) -> Result<u64> {
    try_kaspa_str_to_sompi(kaspa_amount.to_string())
        .ok()
        .flatten()
        .ok_or_else(|| Error::custom(format!("Supplied Kaspa amount is not valid: '{kaspa_amount}'")))
}

pub fn try_parse_required_nonzero_kaspa_as_sompi_u64<S: ToString + Display>(kaspa_amount: Option<S>) -> Result<u64> {
    let kaspa_amount = kaspa_amount.ok_or_else(|| Error::custom("Missing Kaspa amount"))?;
    match parse_kaspa_as_sompi(&kaspa_amount)? {
        0 => Err(Error::custom(format!("Supplied required kaspa amount must not be a zero: '{kaspa_amount}'"))),
        sompi_amount => Ok(sompi_amount),
    }
}

pub fn try_parse_required_kaspa_as_sompi_u64<S: ToString + Display>(kaspa_amount: Option<S>) -> Result<u64> {
    parse_kaspa_as_sompi(kaspa_amount.ok_or_else(|| Error::custom("Missing Kaspa amount"))?)
}

pub fn try_parse_optional_kaspa_as_sompi_i64<S: ToString + Display>(kaspa_amount: Option<S>) -> Result<Option<i64>> {
    kaspa_amount
        .map(|kaspa_amount| {
            i64::try_from(parse_kaspa_as_sompi(&kaspa_amount)?)
                .map_err(|_| Error::custom(format!("Supplied Kaspa amount is not valid: '{kaspa_amount}'")))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_kaspa_amounts_exactly() {
        // Each of these amounts is not exactly representable as f64, and lost a sompi when converted through it
        for (kaspa, sompi) in
            [("0.29", 29_000_000), ("0.57", 57_000_000), ("1.15", 115_000_000), ("2.01", 201_000_000), ("4.35", 435_000_000)]
        {
            assert_eq!(try_parse_required_nonzero_kaspa_as_sompi_u64(Some(kaspa)).unwrap(), sompi, "{kaspa}");
            assert_eq!(try_parse_required_kaspa_as_sompi_u64(Some(kaspa)).unwrap(), sompi, "{kaspa}");
            assert_eq!(try_parse_optional_kaspa_as_sompi_i64(Some(kaspa)).unwrap(), Some(sompi as i64), "{kaspa}");
        }
        assert_eq!(try_parse_required_nonzero_kaspa_as_sompi_u64(Some("0.00000001")).unwrap(), 1);
        assert_eq!(try_parse_required_nonzero_kaspa_as_sompi_u64(Some(".5")).unwrap(), 50_000_000);
        assert_eq!(try_parse_required_kaspa_as_sompi_u64(Some("0")).unwrap(), 0);
        assert_eq!(try_parse_optional_kaspa_as_sompi_i64::<&str>(None).unwrap(), None);
    }

    #[test]
    fn test_parse_invalid_kaspa_amounts() {
        for kaspa in ["", "-1", "abc", "1.2.3", "1.-5", "1e3", "184467440737.09551616"] {
            let err = try_parse_required_kaspa_as_sompi_u64(Some(kaspa)).unwrap_err().to_string();
            assert!(err.contains(&format!("'{kaspa}'")), "{kaspa}: {err}");
            assert!(try_parse_optional_kaspa_as_sompi_i64(Some(kaspa)).is_err(), "{kaspa}");
        }
        assert!(try_parse_required_nonzero_kaspa_as_sompi_u64(Some("0")).unwrap_err().to_string().contains("'0'"));
        assert!(try_parse_required_kaspa_as_sompi_u64::<&str>(None).is_err());
        // Fits in u64 but not in i64
        assert!(try_parse_optional_kaspa_as_sompi_i64(Some("92233720368.54775808")).is_err());
    }
}
