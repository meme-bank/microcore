use std::fmt::Display;

use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

use crate::value::currency_code::CurrencyCode;

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum MoneyError
{
  #[error("Currency mismatch: expected {expected}, got {actual}")]
  CurrencyMismatch
  {
    expected: CurrencyCode,
    actual: CurrencyCode,
  },
  #[error("Amount must be positive, got {0}")]
  MustBePositive(Decimal),
  #[error("Amount cannot be negative, got {0}")]
  CannotBeNegative(Decimal),
  #[error("Division by zero")]
  DivisionByZero,
  #[error("Arithmetic overflow")]
  Overflow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Money
{
  pub amount: Decimal,
  pub currency_code: CurrencyCode,
}

impl Money
{
  pub fn new(amount: Decimal, currency_code: CurrencyCode) -> Self
  {
    Self { amount,
           currency_code }
  }

  pub fn new_positive(amount: Decimal, currency_code: CurrencyCode) -> Result<Self, MoneyError>
  {
    if amount <= Decimal::ZERO
    {
      return Err(MoneyError::MustBePositive(amount));
    }
    Ok(Self::new(amount, currency_code))
  }

  pub fn new_non_negative(amount: Decimal, currency_code: CurrencyCode)
                          -> Result<Self, MoneyError>
  {
    if amount < Decimal::ZERO
    {
      return Err(MoneyError::CannotBeNegative(amount));
    }
    Ok(Self::new(amount, currency_code))
  }

  pub fn zero(currency_code: CurrencyCode) -> Self
  {
    Self { amount: Decimal::ZERO,
           currency_code }
  }

  pub fn is_zero(&self) -> bool { self.amount.is_zero() }

  pub fn is_positive(&self) -> bool { self.amount > Decimal::ZERO }

  pub fn is_negative(&self) -> bool { self.amount < Decimal::ZERO }

  pub fn ensure_same_currency(&self, other: &CurrencyCode) -> Result<(), MoneyError>
  {
    if &self.currency_code != other
    {
      return Err(MoneyError::CurrencyMismatch { expected: self.currency_code.clone(),
                                                actual: other.clone() });
    }
    Ok(())
  }

  pub fn try_add(&self, other: &Self) -> Result<Self, MoneyError>
  {
    self.ensure_same_currency(&other.currency_code)?;
    let sum = self.amount
                  .checked_add(other.amount)
                  .ok_or(MoneyError::Overflow)?;
    Ok(Self::new(sum, self.currency_code.clone()))
  }

  pub fn try_sub(&self, other: &Self) -> Result<Self, MoneyError>
  {
    self.ensure_same_currency(&other.currency_code)?;
    let diff = self.amount
                   .checked_sub(other.amount)
                   .ok_or(MoneyError::Overflow)?;
    Ok(Self::new(diff, self.currency_code.clone()))
  }

  pub fn try_mul(&self, factor: Decimal) -> Result<Self, MoneyError>
  {
    let product = self.amount
                      .checked_mul(factor)
                      .ok_or(MoneyError::Overflow)?;
    Ok(Self::new(product, self.currency_code.clone()))
  }

  pub fn try_div(&self, divisor: Decimal) -> Result<Self, MoneyError>
  {
    if divisor.is_zero()
    {
      return Err(MoneyError::DivisionByZero);
    }
    let quotient = self.amount
                       .checked_div(divisor)
                       .ok_or(MoneyError::Overflow)?;
    Ok(Self::new(quotient, self.currency_code.clone()))
  }
}

impl Display for Money
{
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result
  {
    write!(f, "{} {}", self.amount, self.currency_code)
  }
}
