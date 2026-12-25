//!
//! Kaspa value formatting and parsing utilities.
//!

use crate::error::Error;
use crate::result::Result;
use kaspa_addresses::Address;
use kaspa_consensus_core::constants::*;
use kaspa_consensus_core::network::NetworkType;
use separator::{Separatable, separated_float, separated_int, separated_uint_with_output};
use workflow_log::style;

pub fn try_kaspa_str_to_sompi<S: Into<String>>(s: S) -> Result<Option<u64>> {
    let s: String = s.into();
    let amount = s.trim();
    if amount.is_empty() {
        return Ok(None);
    }

    Ok(Some(str_to_sompi(amount)?))
}

pub fn try_kaspa_str_to_sompi_i64<S: Into<String>>(s: S) -> Result<Option<i64>> {
    let s: String = s.into();
    let amount = s.trim();
    if amount.is_empty() {
        return Ok(None);
    }

    let (negative, abs_amount) = match amount.strip_prefix('-') {
        Some(abs_amount) => (true, abs_amount),
        None => (false, amount),
    };
    let sompi =
        i64::try_from(str_to_sompi(abs_amount)?).map_err(|_| Error::custom(format!("Kaspa amount is too large: '{amount}'")))?;
    Ok(Some(if negative { -sompi } else { sompi }))
}

#[inline]
pub fn sompi_to_kaspa(sompi: u64) -> f64 {
    sompi as f64 / SOMPI_PER_KASPA as f64
}

#[inline]
pub fn kaspa_to_sompi(kaspa: f64) -> u64 {
    (kaspa * SOMPI_PER_KASPA as f64) as u64
}

#[inline]
pub fn sompi_to_kaspa_string(sompi: u64) -> String {
    sompi_to_kaspa(sompi).separated_string()
}

#[inline]
pub fn sompi_to_kaspa_string_with_trailing_zeroes(sompi: u64) -> String {
    separated_float!(format!("{:.8}", sompi_to_kaspa(sompi)))
}

pub fn kaspa_suffix(network_type: &NetworkType) -> &'static str {
    match network_type {
        NetworkType::Mainnet => "KAS",
        NetworkType::Testnet => "TKAS",
        NetworkType::Simnet => "SKAS",
        NetworkType::Devnet => "DKAS",
    }
}

#[inline]
pub fn sompi_to_kaspa_string_with_suffix(sompi: u64, network_type: &NetworkType) -> String {
    let kas = sompi_to_kaspa_string(sompi);
    let suffix = kaspa_suffix(network_type);
    format!("{kas} {suffix}")
}

#[inline]
pub fn sompi_to_kaspa_string_with_trailing_zeroes_and_suffix(sompi: u64, network_type: &NetworkType) -> String {
    let kas = sompi_to_kaspa_string_with_trailing_zeroes(sompi);
    let suffix = kaspa_suffix(network_type);
    format!("{kas} {suffix}")
}

pub fn format_address_colors(address: &Address, range: Option<usize>) -> String {
    let address = address.to_string();

    let parts = address.split(':').collect::<Vec<&str>>();
    let prefix = style(parts[0]).dim();
    let payload = parts[1];
    let range = range.unwrap_or(6);
    let start = range;
    let finish = payload.len() - range;

    let left = &payload[0..start];
    let center = style(&payload[start..finish]).dim();
    let right = &payload[finish..];

    format!("{prefix}:{left}:{center}:{right}")
}

/// Parses a decimal Kaspa amount (e.g. `1`, `0.29` or `.5`) into sompi without going through floating point,
/// which cannot represent most decimal amounts exactly
fn str_to_sompi(amount: &str) -> Result<u64> {
    let (integer, decimal) = amount.split_once('.').unwrap_or((amount, ""));
    // Digits only: `u64` parsing would accept a sign, and slicing the decimal part below must not split a character
    if !integer.bytes().chain(decimal.bytes()).all(|b| b.is_ascii_digit()) {
        return Err(Error::custom(format!("Invalid Kaspa amount: '{amount}'")));
    }
    let integer = if integer.is_empty() && !decimal.is_empty() { 0 } else { integer.parse::<u64>()? };
    let decimal_len = decimal.len();
    let decimal = if decimal_len == 0 {
        0
    } else if decimal_len <= 8 {
        decimal.parse::<u64>()? * 10u64.pow(8 - decimal_len as u32)
    } else {
        // TODO - discuss how to handle values longer than 8 decimal places
        // (reject, truncate, ceil(), etc.)
        decimal[..8].parse::<u64>()?
    };
    integer
        .checked_mul(SOMPI_PER_KASPA)
        .and_then(|sompi| sompi.checked_add(decimal))
        .ok_or_else(|| Error::custom(format!("Kaspa amount is too large: '{amount}'")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_kaspa_str_to_sompi() {
        for (kaspa, sompi) in [
            ("1", 100_000_000),
            ("1.", 100_000_000),
            (".5", 50_000_000),
            ("0.29", 29_000_000),
            ("4.35", 435_000_000),
            ("0.00000001", 1),
            (" 2.01 ", 201_000_000),
            ("184467440737.09551615", u64::MAX),
        ] {
            assert_eq!(try_kaspa_str_to_sompi(kaspa).unwrap(), Some(sompi), "{kaspa}");
        }
        assert_eq!(try_kaspa_str_to_sompi("").unwrap(), None);
        for kaspa in [".", "-1", "+1", "1.+5", "1.-5", "1.2.3", "1e3", "1.1234567é", "184467440738", "184467440737.09551616"] {
            assert!(try_kaspa_str_to_sompi(kaspa).is_err(), "{kaspa}");
        }
    }

    #[test]
    fn test_kaspa_str_to_sompi_i64() {
        for (kaspa, sompi) in [("0.29", 29_000_000), ("-0.29", -29_000_000), ("-.5", -50_000_000), ("92233720368.54775807", i64::MAX)]
        {
            assert_eq!(try_kaspa_str_to_sompi_i64(kaspa).unwrap(), Some(sompi), "{kaspa}");
        }
        assert_eq!(try_kaspa_str_to_sompi_i64("").unwrap(), None);
        for kaspa in ["--1", "-", "92233720368.54775808", "-+1"] {
            assert!(try_kaspa_str_to_sompi_i64(kaspa).is_err(), "{kaspa}");
        }
    }
}
