use std::collections::BTreeMap;

use chrono::{
  DateTime,
  Duration,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use rust_decimal::{
  Decimal,
  RoundingStrategy,
};
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

use crate::value::{
  account_id::AccountId,
  asset::{
    AssetId,
    Exchangeable,
    SecurityId,
  },
  money::{
    Money,
    MoneyError,
  },
  rate::{
    AnnualPercentageRate,
    BasisPoints,
  },
};

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum SecurityError
{
  #[error("Ticker must be 2..=12 ASCII uppercase alphanumeric characters")]
  InvalidTicker,
  #[error("Share or bond count must be positive")]
  InvalidQuantity,
  #[error("Insufficient shares for account {account}: available {available}, requested {requested}")]
  InsufficientShares
  {
    account: AccountId,
    available: u64,
    requested: u64,
  },
  #[error("Dividend per share or face value must be positive")]
  InvalidAmount,
  #[error("Bond maturity and coupon period must be positive")]
  InvalidSchedule,
  #[error("Bond {0:?} is not active")]
  BondNotActive(SecurityId),
  #[error("Money error: {0}")]
  Money(#[from] MoneyError),
  #[error("Arithmetic overflow")]
  Overflow,
}

fn validate_ticker(ticker: &str) -> Result<String, SecurityError>
{
  let trimmed = ticker.trim();
  if !(2..=12).contains(&trimmed.len()) || !trimmed.chars().all(|c| c.is_ascii_alphanumeric())
  {
    return Err(SecurityError::InvalidTicker);
  }
  Ok(trimmed.to_ascii_uppercase())
}

/// Выпуск акций акционерного общества (`Fungible`, неделимые `u64` штуки).
/// Торгуется на общем `OrderBook`, участвует в `DirectSwap` и принимается в залог.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EquityShare
{
  pub id: SecurityId,
  pub issuer_org_id: AccountId,
  pub ticker: String,
  pub name: String,
  pub voting_rights: bool,
  pub total_shares: u64,
  pub holdings: BTreeMap<AccountId, u64>,
  pub created_at: DateTime<Utc>,
}

impl EquityShare
{
  /// Первичный выпуск (IPO / учреждение АО) с зачислением акций учредителям.
  pub fn new_ipo(issuer_org_id: AccountId,
                 ticker: String,
                 name: String,
                 voting_rights: bool,
                 initial_allocations: BTreeMap<AccountId, u64>)
                 -> Result<Self, SecurityError>
  {
    let normalized_ticker = validate_ticker(&ticker)?;
    let mut total_shares: u64 = 0;
    let mut holdings = BTreeMap::new();

    for (holder, qty) in initial_allocations
    {
      if qty == 0
      {
        continue;
      }
      total_shares = total_shares.checked_add(qty)
                                 .ok_or(SecurityError::Overflow)?;
      *holdings.entry(holder).or_insert(0) += qty;
    }

    if total_shares == 0
    {
      return Err(SecurityError::InvalidQuantity);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    Ok(Self { id: SecurityId(uuid_with_utc.0),
              issuer_org_id,
              ticker: normalized_ticker,
              name,
              voting_rights,
              total_shares,
              holdings,
              created_at: uuid_with_utc.1 })
  }

  pub fn shares_of(&self, account_id: AccountId) -> u64
  {
    self.holdings.get(&account_id).copied().unwrap_or(0)
  }

  /// Доля владения акционера в базисных пунктах (`10_000 bps` = 100%).
  pub fn ownership_bps(&self, account_id: AccountId) -> u32
  {
    if self.total_shares == 0
    {
      return 0;
    }
    let shares = self.shares_of(account_id);
    let bps = (u128::from(shares) * u128::from(BasisPoints::MAX)) / u128::from(self.total_shares);
    bps as u32
  }

  pub fn transfer_shares(&mut self,
                         from: AccountId,
                         to: AccountId,
                         qty: u64)
                         -> Result<(), SecurityError>
  {
    if qty == 0
    {
      return Err(SecurityError::InvalidQuantity);
    }
    let available = self.shares_of(from);
    if available < qty
    {
      return Err(SecurityError::InsufficientShares { account: from,
                                                     available,
                                                     requested: qty });
    }

    let remaining = available - qty;
    if remaining == 0
    {
      self.holdings.remove(&from);
    }
    else
    {
      self.holdings.insert(from, remaining);
    }

    let dest = self.holdings.entry(to).or_insert(0);
    *dest = dest.checked_add(qty).ok_or(SecurityError::Overflow)?;
    Ok(())
  }

  /// Допэмиссия новых акций (после одобрения собранием акционеров — размывает доли).
  pub fn issue_additional_shares(&mut self,
                                 recipient: AccountId,
                                 qty: u64)
                                 -> Result<(), SecurityError>
  {
    if qty == 0
    {
      return Err(SecurityError::InvalidQuantity);
    }
    self.total_shares = self.total_shares
                            .checked_add(qty)
                            .ok_or(SecurityError::Overflow)?;
    let entry = self.holdings.entry(recipient).or_insert(0);
    *entry = entry.checked_add(qty).ok_or(SecurityError::Overflow)?;
    Ok(())
  }

  /// Обратный выкуп и гашение акций (`Buyback`): уменьшает `total_shares`, повышая долю оставшихся.
  pub fn buyback_and_burn(&mut self, holder: AccountId, qty: u64) -> Result<(), SecurityError>
  {
    if qty == 0
    {
      return Err(SecurityError::InvalidQuantity);
    }
    let available = self.shares_of(holder);
    if available < qty
    {
      return Err(SecurityError::InsufficientShares { account: holder,
                                                     available,
                                                     requested: qty });
    }

    let remaining = available - qty;
    if remaining == 0
    {
      self.holdings.remove(&holder);
    }
    else
    {
      self.holdings.insert(holder, remaining);
    }
    self.total_shares -= qty;
    Ok(())
  }

  /// Рассчитать распределение дивидендов всем текущим акционерам из реального баланса компании.
  pub fn calculate_dividend_payouts(&self,
                                    dividend_per_share: &Money)
                                    -> Result<(Money, Vec<(AccountId, Money)>), SecurityError>
  {
    if !dividend_per_share.is_positive()
    {
      return Err(SecurityError::InvalidAmount);
    }

    let mut payouts = Vec::with_capacity(self.holdings.len());
    let mut total = Money::zero(dividend_per_share.currency_code.clone());

    for (&holder, &qty) in &self.holdings
    {
      if qty == 0
      {
        continue;
      }
      let amount = dividend_per_share.try_mul(Decimal::from(qty))?;
      total = total.try_add(&amount)?;
      payouts.push((holder, amount));
    }

    Ok((total, payouts))
  }
}

impl Exchangeable for EquityShare
{
  fn asset_id(&self) -> AssetId { AssetId::Security(self.id) }

  fn is_fungible(&self) -> bool { true }

  fn is_divisible(&self) -> bool { false }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BondStatus
{
  Active,
  Matured
  {
    matured_at: DateTime<Utc>,
  },
  Defaulted
  {
    defaulted_at: DateTime<Utc>,
  },
}

/// Государственная (ОФЗ / евробонд союза) или корпоративная облигация.
/// Инструмент финансирования бюджета и бизнеса без инфляционной печати валюты (`mint`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bond
{
  pub id: SecurityId,
  pub issuer_id: AccountId,
  pub ticker: String,
  pub name: String,
  pub face_value: Money,
  pub coupon_apr: AnnualPercentageRate,
  /// Периодичность купона в игровых месяцах (реальных днях), например `3` или `12`.
  pub coupon_period_months: u32,
  pub total_issued: u64,
  pub issued_at: DateTime<Utc>,
  pub maturity_at: DateTime<Utc>,
  pub status: BondStatus,
}

impl Bond
{
  #[allow(clippy::too_many_arguments)]
  pub fn new(issuer_id: AccountId,
             ticker: String,
             name: String,
             face_value: Money,
             coupon_apr: AnnualPercentageRate,
             coupon_period_months: u32,
             maturity_game_months: u32,
             total_issued: u64)
             -> Result<Self, SecurityError>
  {
    let normalized_ticker = validate_ticker(&ticker)?;
    if !face_value.is_positive()
    {
      return Err(SecurityError::InvalidAmount);
    }
    if coupon_period_months == 0 || maturity_game_months == 0
    {
      return Err(SecurityError::InvalidSchedule);
    }
    if total_issued == 0
    {
      return Err(SecurityError::InvalidQuantity);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    let maturity_at = uuid_with_utc.1 + Duration::days(i64::from(maturity_game_months));

    Ok(Self { id: SecurityId(uuid_with_utc.0),
              issuer_id,
              ticker: normalized_ticker,
              name,
              face_value,
              coupon_apr,
              coupon_period_months,
              total_issued,
              issued_at: uuid_with_utc.1,
              maturity_at,
              status: BondStatus::Active })
  }

  /// Купонная выплата на 1 облигацию за один купонный период.
  pub fn coupon_per_bond(&self) -> Result<Money, SecurityError>
  {
    let rate = self.coupon_apr.monthly_rate() * Decimal::from(self.coupon_period_months);
    let raw = self.face_value.try_mul(rate)?;
    Ok(Money::new(raw.amount
                     .round_dp_with_strategy(8, RoundingStrategy::ToZero),
                  self.face_value.currency_code.clone()))
  }

  /// Общая сумма погашения номинала всех выпущенных облигаций.
  pub fn total_redemption_value(&self) -> Result<Money, SecurityError>
  {
    Ok(self.face_value.try_mul(Decimal::from(self.total_issued))?)
  }

  pub fn mark_matured(&mut self, now: DateTime<Utc>) -> Result<(), SecurityError>
  {
    if !matches!(self.status, BondStatus::Active)
    {
      return Err(SecurityError::BondNotActive(self.id));
    }
    self.status = BondStatus::Matured { matured_at: now };
    Ok(())
  }

  pub fn mark_defaulted(&mut self, now: DateTime<Utc>) -> Result<(), SecurityError>
  {
    if !matches!(self.status, BondStatus::Active)
    {
      return Err(SecurityError::BondNotActive(self.id));
    }
    self.status = BondStatus::Defaulted { defaulted_at: now };
    Ok(())
  }
}

impl Exchangeable for Bond
{
  fn asset_id(&self) -> AssetId { AssetId::Security(self.id) }

  fn is_fungible(&self) -> bool { true }

  fn is_divisible(&self) -> bool { false }
}
