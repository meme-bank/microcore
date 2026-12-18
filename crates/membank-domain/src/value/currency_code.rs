use std::fmt::Display;

use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum CurrencyCodeError
{
  #[error("Currency code must contain only ASCII letters")]
  NotAsciiAlphabetic,
  #[error("Currency code length is {current_len}. Required: 3")]
  Length
  {
    current_len: usize
  },
}

/// Трёхбуквенный код валюты в верхнем регистре (например, `MLC`, `KEK`, `TEH`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CurrencyCode(String);

impl CurrencyCode
{
  /// Код базовой расчётной валюты системы — Левро (`MLC`).
  pub fn leuro() -> Self { Self("MLC".to_string()) }

  pub fn as_str(&self) -> &str { &self.0 }

  pub fn is_leuro(&self) -> bool { self.0 == "MLC" }
}

impl From<CurrencyCode> for String
{
  fn from(value: CurrencyCode) -> Self { value.0 }
}

impl Display for CurrencyCode
{
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{}", self.0) }
}

impl TryFrom<String> for CurrencyCode
{
  type Error = CurrencyCodeError;

  fn try_from(code: String) -> Result<Self, CurrencyCodeError>
  {
    let current_len = code.len();
    if current_len != 3
    {
      return Err(CurrencyCodeError::Length { current_len });
    }

    if !code.chars().all(|c| c.is_ascii_alphabetic())
    {
      return Err(CurrencyCodeError::NotAsciiAlphabetic);
    }

    Ok(Self(code.to_ascii_uppercase()))
  }
}

impl TryFrom<&str> for CurrencyCode
{
  type Error = CurrencyCodeError;

  fn try_from(code: &str) -> Result<Self, CurrencyCodeError> { Self::try_from(code.to_string()) }
}
