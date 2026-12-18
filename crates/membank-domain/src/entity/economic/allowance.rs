use chrono::{
  DateTime,
  Duration,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::{
  entity::economic::wallet::{
    Wallet,
    WalletError,
    WalletId,
  },
  value::{
    account_id::{
      AccountId,
      AppClientId,
    },
    currency_code::CurrencyCode,
    money::Money,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AllowanceId(pub Uuid);

impl From<Uuid> for AllowanceId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<AllowanceId> for Uuid
{
  fn from(value: AllowanceId) -> Self { value.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AllowanceStatus
{
  Active,
  Revoked
  {
    revoked_at: DateTime<Utc>,
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum AllowanceError
{
  #[error("Wallet error: {0}")]
  Wallet(#[from] WalletError),
  #[error("Limits and period must be positive")]
  InvalidLimits,
  #[error("Per-transaction limit ({max_per_tx}) cannot exceed period limit ({max_per_period})")]
  PerTxExceedsPerPeriod
  {
    max_per_tx: Decimal,
    max_per_period: Decimal,
  },
  #[error("Expiration timestamp must be in the future")]
  InvalidExpiration,
  #[error("Allowance {0:?} is revoked")]
  Revoked(AllowanceId),
  #[error("Allowance {0:?} has expired")]
  Expired(AllowanceId),
  #[error("Currency mismatch: allowance uses {expected}, got {actual}")]
  CurrencyMismatch
  {
    expected: CurrencyCode,
    actual: CurrencyCode,
  },
  #[error("Amount must be positive")]
  InvalidAmount,
  #[error("Recipient {actual} is not allowed; allowance restricts transfers to {expected}")]
  RecipientNotAllowed
  {
    expected: AccountId,
    actual: AccountId,
  },
  #[error("Amount {requested} exceeds per-transaction limit {limit}")]
  ExceedsPerTxLimit
  {
    requested: Decimal, limit: Decimal
  },
  #[error("Amount {requested} exceeds remaining period limit {remaining}")]
  ExceedsPeriodLimit
  {
    requested: Decimal,
    remaining: Decimal,
  },
  #[error("Amount {requested} exceeds remaining total cap {remaining}")]
  ExceedsTotalCap
  {
    requested: Decimal,
    remaining: Decimal,
  },
  #[error("This allowance does not permit creating holds")]
  HoldNotPermitted,
  #[error("Only wallet owner {owner} can revoke this allowance")]
  NotOwner
  {
    owner: AccountId
  },
}

/// Лимитированный мандат на делегированные списания и удержания с «автокошелька»
/// для конкретного стороннего приложения/бота (`AppClientId`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendingAllowance
{
  pub id: AllowanceId,
  pub wallet_id: WalletId,
  pub owner_id: AccountId,
  pub app_id: AppClientId,
  pub currency_code: CurrencyCode,
  pub allowed_recipient: Option<AccountId>,
  pub max_per_tx: Decimal,
  pub max_per_period: Decimal,
  pub period_days: u32,
  pub period_window_start: DateTime<Utc>,
  pub spent_in_period: Decimal,
  pub total_cap: Option<Decimal>,
  pub spent_total: Decimal,
  pub can_hold: bool,
  pub created_at: DateTime<Utc>,
  pub expires_at: Option<DateTime<Utc>>,
  pub status: AllowanceStatus,
}

impl SpendingAllowance
{
  #[allow(clippy::too_many_arguments)]
  pub fn new(wallet: &Wallet,
             app_id: AppClientId,
             allowed_recipient: Option<AccountId>,
             max_per_tx: Decimal,
             max_per_period: Decimal,
             period_days: u32,
             total_cap: Option<Decimal>,
             can_hold: bool,
             expires_at: Option<DateTime<Utc>>)
             -> Result<Self, AllowanceError>
  {
    wallet.ensure_delegated_debit_allowed()?;

    if max_per_tx <= Decimal::ZERO || max_per_period <= Decimal::ZERO || period_days == 0
    {
      return Err(AllowanceError::InvalidLimits);
    }
    if max_per_tx > max_per_period
    {
      return Err(AllowanceError::PerTxExceedsPerPeriod { max_per_tx,
                                                         max_per_period });
    }
    if let Some(cap) = total_cap
       && cap <= Decimal::ZERO
    {
      return Err(AllowanceError::InvalidLimits);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    if let Some(exp) = expires_at
       && exp <= uuid_with_utc.1
    {
      return Err(AllowanceError::InvalidExpiration);
    }

    Ok(Self { id: AllowanceId(uuid_with_utc.0),
              wallet_id: wallet.id,
              owner_id: wallet.owner_id,
              app_id,
              currency_code: wallet.currency_code().clone(),
              allowed_recipient,
              max_per_tx,
              max_per_period,
              period_days,
              period_window_start: uuid_with_utc.1,
              spent_in_period: Decimal::ZERO,
              total_cap,
              spent_total: Decimal::ZERO,
              can_hold,
              created_at: uuid_with_utc.1,
              expires_at,
              status: AllowanceStatus::Active })
  }

  pub fn is_active(&self, now: DateTime<Utc>) -> bool
  {
    matches!(self.status, AllowanceStatus::Active) && !self.expires_at.is_some_and(|exp| now >= exp)
  }

  fn period_duration(&self) -> Duration { Duration::days(i64::from(self.period_days)) }

  /// Сдвинуть окно лимита, если текущий период уже закончился.
  fn rollover_period_if_needed(&mut self, now: DateTime<Utc>)
  {
    let period = self.period_duration();
    if now >= self.period_window_start + period
    {
      let elapsed = now - self.period_window_start;
      let completed_periods = elapsed.num_seconds() / period.num_seconds();
      self.period_window_start += period * (completed_periods as i32);
      self.spent_in_period = Decimal::ZERO;
    }
  }

  /// Доступный остаток лимита в текущем периоде.
  pub fn remaining_in_period(&self, now: DateTime<Utc>) -> Decimal
  {
    let period = self.period_duration();
    if now >= self.period_window_start + period
    {
      self.max_per_period
    }
    else
    {
      (self.max_per_period - self.spent_in_period).max(Decimal::ZERO)
    }
  }

  fn validate_common(&self, amount: &Money, now: DateTime<Utc>) -> Result<(), AllowanceError>
  {
    if !matches!(self.status, AllowanceStatus::Active)
    {
      return Err(AllowanceError::Revoked(self.id));
    }
    if self.expires_at.is_some_and(|exp| now >= exp)
    {
      return Err(AllowanceError::Expired(self.id));
    }
    if amount.currency_code != self.currency_code
    {
      return Err(AllowanceError::CurrencyMismatch { expected: self.currency_code.clone(),
                                                    actual: amount.currency_code.clone() });
    }
    if !amount.is_positive()
    {
      return Err(AllowanceError::InvalidAmount);
    }
    if amount.amount > self.max_per_tx
    {
      return Err(AllowanceError::ExceedsPerTxLimit { requested: amount.amount,
                                                     limit: self.max_per_tx });
    }
    Ok(())
  }

  /// Проверить и учесть делегированное списание средств ботом/сервисом.
  pub fn authorize_debit(&mut self,
                         amount: &Money,
                         recipient: AccountId,
                         now: DateTime<Utc>)
                         -> Result<(), AllowanceError>
  {
    self.validate_common(amount, now)?;

    if let Some(expected) = self.allowed_recipient
       && expected != recipient
    {
      return Err(AllowanceError::RecipientNotAllowed { expected,
                                                       actual: recipient });
    }

    self.rollover_period_if_needed(now);

    let remaining_period = (self.max_per_period - self.spent_in_period).max(Decimal::ZERO);
    if amount.amount > remaining_period
    {
      return Err(AllowanceError::ExceedsPeriodLimit { requested: amount.amount,
                                                      remaining: remaining_period });
    }

    if let Some(cap) = self.total_cap
    {
      let remaining_total = (cap - self.spent_total).max(Decimal::ZERO);
      if amount.amount > remaining_total
      {
        return Err(AllowanceError::ExceedsTotalCap { requested: amount.amount,
                                                     remaining: remaining_total });
      }
    }

    self.spent_in_period += amount.amount;
    self.spent_total += amount.amount;
    Ok(())
  }

  /// Проверить право приложения заморозить средства в `Hold` (без списания лимита до `capture`).
  pub fn authorize_hold(&self, amount: &Money, now: DateTime<Utc>) -> Result<(), AllowanceError>
  {
    if !self.can_hold
    {
      return Err(AllowanceError::HoldNotPermitted);
    }
    self.validate_common(amount, now)?;

    let remaining_period = self.remaining_in_period(now);
    if amount.amount > remaining_period
    {
      return Err(AllowanceError::ExceedsPeriodLimit { requested: amount.amount,
                                                      remaining: remaining_period });
    }

    if let Some(cap) = self.total_cap
    {
      let remaining_total = (cap - self.spent_total).max(Decimal::ZERO);
      if amount.amount > remaining_total
      {
        return Err(AllowanceError::ExceedsTotalCap { requested: amount.amount,
                                                     remaining: remaining_total });
      }
    }

    Ok(())
  }

  /// Мгновенно отозвать мандат владельцем кошелька.
  pub fn revoke(&mut self, actor_id: AccountId, now: DateTime<Utc>) -> Result<(), AllowanceError>
  {
    if actor_id != self.owner_id
    {
      return Err(AllowanceError::NotOwner { owner: self.owner_id });
    }
    if !matches!(self.status, AllowanceStatus::Active)
    {
      return Err(AllowanceError::Revoked(self.id));
    }
    self.status = AllowanceStatus::Revoked { revoked_at: now };
    Ok(())
  }
}
