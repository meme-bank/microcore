use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum RateError
{
  #[error("Rate cannot be negative, got {0}")]
  NegativeRate(Decimal),
  #[error("Basis points {0} exceed maximum 10000 (100%)")]
  BasisPointsOutOfRange(u32),
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Годовая процентная ставка (APR) в виде доли (`0.12` = 12% годовых).
/// В игровом календаре 1 игровой год = 12 реальных дней (1 игровой месяц = 1 реальный день).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AnnualPercentageRate(Decimal);

impl AnnualPercentageRate
{
  pub const MONTHS_PER_GAME_YEAR: u32 = 12;

  pub fn zero() -> Self { Self(Decimal::ZERO) }

  /// Создать из доли (`0.12` -> 12% годовых).
  pub fn from_ratio(ratio: Decimal) -> Result<Self, RateError>
  {
    if ratio < Decimal::ZERO
    {
      return Err(RateError::NegativeRate(ratio));
    }
    Ok(Self(ratio))
  }

  /// Создать из процентов (`12` -> 12% годовых = `0.12`).
  pub fn from_percent(percent: Decimal) -> Result<Self, RateError>
  {
    if percent < Decimal::ZERO
    {
      return Err(RateError::NegativeRate(percent));
    }
    Ok(Self(percent / Decimal::from(100)))
  }

  pub fn as_ratio(self) -> Decimal { self.0 }

  /// Месячная ставка (начисление за 1 игровой месяц = 1 реальный день).
  pub fn monthly_rate(self) -> Decimal { self.0 / Decimal::from(Self::MONTHS_PER_GAME_YEAR) }
}

/// Базисные пункты (`100 bps = 1%`, `30 bps = 0.3%`, максимум `10000 bps = 100%`).
/// Используется для налогов, комиссий AMM/биржи, роялти и LTV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BasisPoints(u32);

impl BasisPoints
{
  pub const ZERO: Self = Self(0);
  pub const MAX: u32 = 10_000;

  pub fn new(bps: u32) -> Result<Self, RateError>
  {
    if bps > Self::MAX
    {
      return Err(RateError::BasisPointsOutOfRange(bps));
    }
    Ok(Self(bps))
  }

  pub fn value(self) -> u32 { self.0 }

  pub fn as_ratio(self) -> Decimal { Decimal::from(self.0) / Decimal::from(Self::MAX) }

  /// Вычислить долю от суммы `amount * (bps / 10_000)`.
  pub fn apply_to(self, amount: Decimal) -> Result<Decimal, RateError>
  {
    amount.checked_mul(Decimal::from(self.0))
          .map(|v| v / Decimal::from(Self::MAX))
          .ok_or(RateError::Overflow)
  }
}
