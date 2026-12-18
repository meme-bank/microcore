use std::fmt::Display;

use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

/// Единый идентификатор субъекта экономики (гражданин, организация, государство, союз, система).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AccountId(pub i64);

impl AccountId
{
  /// Зарезервированный системный аккаунт НБМ / клиринга и эмиссии.
  pub const SYSTEM: Self = Self(0);

  pub fn new(id: i64) -> Self { Self(id) }

  pub fn is_system(self) -> bool { self == Self::SYSTEM }
}

impl From<i64> for AccountId
{
  fn from(value: i64) -> Self { Self(value) }
}

impl From<AccountId> for i64
{
  fn from(value: AccountId) -> Self { value.0 }
}

impl Display for AccountId
{
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{}", self.0) }
}

/// Тип субъекта экономики.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AccountKind
{
  Citizen,
  Organization,
  State,
  Union,
  CentralSystem,
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum AppClientIdError
{
  #[error("App client_id cannot be empty")]
  Empty,
  #[error("App client_id length {len} exceeds maximum 128 characters")]
  TooLong
  {
    len: usize
  },
  #[error("App client_id contains invalid characters (allowed: ASCII alphanumeric, '-', '_', '.')")]
  InvalidCharacters,
}

/// Идентификатор стороннего OAuth2-приложения (`client_id` с Auth-сервера).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AppClientId(String);

impl AppClientId
{
  pub fn as_str(&self) -> &str { &self.0 }
}

impl TryFrom<String> for AppClientId
{
  type Error = AppClientIdError;

  fn try_from(value: String) -> Result<Self, Self::Error>
  {
    let trimmed = value.trim();
    if trimmed.is_empty()
    {
      return Err(AppClientIdError::Empty);
    }
    if trimmed.len() > 128
    {
      return Err(AppClientIdError::TooLong { len: trimmed.len() });
    }
    if !trimmed.chars()
               .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
      return Err(AppClientIdError::InvalidCharacters);
    }
    Ok(Self(trimmed.to_string()))
  }
}

impl TryFrom<&str> for AppClientId
{
  type Error = AppClientIdError;

  fn try_from(value: &str) -> Result<Self, Self::Error> { Self::try_from(value.to_string()) }
}

impl Display for AppClientId
{
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{}", self.0) }
}
