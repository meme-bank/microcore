use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum QuantityTypeError
{
  #[error("Mismatched quantity types")]
  MismatchedQuantityTypes,
  #[error("Not enough items in inventory. Available: {available:?}, requested: {requested:?}")]
  InsufficientQuantity
  {
    available: QuantityType, requested: QuantityType
  },
  #[error("Quantity delta must be positive")]
  InvalidDelta,
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Измерение количества товара (штуки, вес в кг, объём в литрах).
/// Для веса и объёма используется `Decimal`, исключающий ошибки округления `f64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum QuantityType
{
  Pieces(i64),
  Weight(Decimal),
  Volume(Decimal),
}

impl QuantityType
{
  pub fn is_positive(self) -> bool
  {
    match self
    {
      Self::Pieces(v) => v > 0,
      Self::Weight(v) | Self::Volume(v) => v > Decimal::ZERO,
    }
  }

  pub fn is_zero(self) -> bool
  {
    match self
    {
      Self::Pieces(v) => v == 0,
      Self::Weight(v) | Self::Volume(v) => v.is_zero(),
    }
  }

  pub fn is_non_negative(self) -> bool
  {
    match self
    {
      Self::Pieces(v) => v >= 0,
      Self::Weight(v) | Self::Volume(v) => v >= Decimal::ZERO,
    }
  }

  pub fn zero_like(self) -> Self
  {
    match self
    {
      Self::Pieces(_) => Self::Pieces(0),
      Self::Weight(_) => Self::Weight(Decimal::ZERO),
      Self::Volume(_) => Self::Volume(Decimal::ZERO),
    }
  }

  pub fn same_kind(self, other: Self) -> bool
  {
    matches!((self, other),
             (Self::Pieces(_), Self::Pieces(_))
             | (Self::Weight(_), Self::Weight(_))
             | (Self::Volume(_), Self::Volume(_)))
  }

  pub fn try_add(self, delta: Self) -> Result<Self, QuantityTypeError>
  {
    if !delta.is_positive()
    {
      return Err(QuantityTypeError::InvalidDelta);
    }

    match (self, delta)
    {
      (Self::Pieces(current), Self::Pieces(amount)) => current.checked_add(amount)
                                                              .map(Self::Pieces)
                                                              .ok_or(QuantityTypeError::Overflow),
      (Self::Weight(current), Self::Weight(amount)) => current.checked_add(amount)
                                                              .map(Self::Weight)
                                                              .ok_or(QuantityTypeError::Overflow),
      (Self::Volume(current), Self::Volume(amount)) => current.checked_add(amount)
                                                              .map(Self::Volume)
                                                              .ok_or(QuantityTypeError::Overflow),
      _ => Err(QuantityTypeError::MismatchedQuantityTypes),
    }
  }

  pub fn try_sub(self, delta: Self) -> Result<Self, QuantityTypeError>
  {
    if !delta.is_positive()
    {
      return Err(QuantityTypeError::InvalidDelta);
    }

    match (self, delta)
    {
      (Self::Pieces(current), Self::Pieces(amount)) =>
      {
        if current < amount
        {
          return Err(QuantityTypeError::InsufficientQuantity { available: self,
                                                               requested: delta });
        }
        Ok(Self::Pieces(current - amount))
      }
      (Self::Weight(current), Self::Weight(amount)) =>
      {
        if current < amount
        {
          return Err(QuantityTypeError::InsufficientQuantity { available: self,
                                                               requested: delta });
        }
        Ok(Self::Weight(current - amount))
      }
      (Self::Volume(current), Self::Volume(amount)) =>
      {
        if current < amount
        {
          return Err(QuantityTypeError::InsufficientQuantity { available: self,
                                                               requested: delta });
        }
        Ok(Self::Volume(current - amount))
      }
      _ => Err(QuantityTypeError::MismatchedQuantityTypes),
    }
  }
}
