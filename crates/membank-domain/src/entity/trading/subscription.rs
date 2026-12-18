use chrono::{
  DateTime,
  Duration,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::value::{
  account_id::AccountId,
  money::Money,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SubscriptionId(pub Uuid);

impl From<Uuid> for SubscriptionId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<SubscriptionId> for Uuid
{
  fn from(value: SubscriptionId) -> Self { value.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubscriptionStatus
{
  Active,
  PastDue
  {
    failed_attempts: u32, since: DateTime<Utc>
  },
  Paused
  {
    paused_at: DateTime<Utc>
  },
  Cancelled
  {
    cancelled_at: DateTime<Utc>
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionError
{
  #[error("Payer and payee must be distinct accounts")]
  SameParties,
  #[error("Subscription amount must be positive")]
  InvalidAmount,
  #[error("Subscription period and max failed attempts must be positive")]
  InvalidSchedule,
  #[error("Subscription {0:?} is not chargeable in its current state")]
  NotChargeable(SubscriptionId),
  #[error("Only payer or payee can cancel this subscription")]
  Unauthorized,
}

/// Регулярный платёжный мандат (аренда, членские взносы, платные блоги, обслуживание).
/// По умолчанию списывается раз в `1` реальный день (`1 игровой месяц`) или `12` дней (`1 игровой год`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription
{
  pub id: SubscriptionId,
  pub payer_id: AccountId,
  pub payee_id: AccountId,
  pub amount: Money,
  pub period_days: u32,
  pub max_failed_attempts: u32,
  pub next_charge_at: DateTime<Utc>,
  pub status: SubscriptionStatus,
  pub description: Option<String>,
  pub created_at: DateTime<Utc>,
}

impl Subscription
{
  pub fn new(payer_id: AccountId,
             payee_id: AccountId,
             amount: Money,
             period_days: u32,
             max_failed_attempts: u32,
             description: Option<String>)
             -> Result<Self, SubscriptionError>
  {
    if payer_id == payee_id
    {
      return Err(SubscriptionError::SameParties);
    }
    if !amount.is_positive()
    {
      return Err(SubscriptionError::InvalidAmount);
    }
    if period_days == 0 || max_failed_attempts == 0
    {
      return Err(SubscriptionError::InvalidSchedule);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    let next_charge_at = uuid_with_utc.1 + Duration::days(i64::from(period_days));

    Ok(Self { id: SubscriptionId(uuid_with_utc.0),
              payer_id,
              payee_id,
              amount,
              period_days,
              max_failed_attempts,
              next_charge_at,
              status: SubscriptionStatus::Active,
              description,
              created_at: uuid_with_utc.1 })
  }

  pub fn is_due(&self, now: DateTime<Utc>) -> bool
  {
    matches!(self.status,
             SubscriptionStatus::Active | SubscriptionStatus::PastDue { .. })
    && now >= self.next_charge_at
  }

  /// Зафиксировать успешное списание и перенести дату следующего списания.
  pub fn record_successful_charge(&mut self, now: DateTime<Utc>) -> Result<(), SubscriptionError>
  {
    if !matches!(self.status,
                 SubscriptionStatus::Active | SubscriptionStatus::PastDue { .. })
    {
      return Err(SubscriptionError::NotChargeable(self.id));
    }

    self.status = SubscriptionStatus::Active;
    self.next_charge_at = now + Duration::days(i64::from(self.period_days));
    Ok(())
  }

  /// Зафиксировать неудачную попытку списания (нехватка средств):
  /// переводит в `PastDue`, а при достижении `max_failed_attempts` приостанавливает подписку (`Paused`).
  pub fn record_failed_charge(&mut self,
                              now: DateTime<Utc>)
                              -> Result<&SubscriptionStatus, SubscriptionError>
  {
    match self.status
    {
      SubscriptionStatus::Active =>
      {
        if self.max_failed_attempts == 1
        {
          self.status = SubscriptionStatus::Paused { paused_at: now };
        }
        else
        {
          self.status = SubscriptionStatus::PastDue { failed_attempts: 1,
                                                      since: now };
          self.next_charge_at = now + Duration::days(1);
        }
        Ok(&self.status)
      }
      SubscriptionStatus::PastDue { failed_attempts,
                                    since } =>
      {
        let next_attempts = failed_attempts + 1;
        if next_attempts >= self.max_failed_attempts
        {
          self.status = SubscriptionStatus::Paused { paused_at: now };
        }
        else
        {
          self.status = SubscriptionStatus::PastDue { failed_attempts: next_attempts,
                                                      since };
          self.next_charge_at = now + Duration::days(1);
        }
        Ok(&self.status)
      }
      _ => Err(SubscriptionError::NotChargeable(self.id)),
    }
  }

  pub fn cancel(&mut self,
                actor_id: AccountId,
                now: DateTime<Utc>)
                -> Result<(), SubscriptionError>
  {
    if actor_id != self.payer_id && actor_id != self.payee_id
    {
      return Err(SubscriptionError::Unauthorized);
    }
    self.status = SubscriptionStatus::Cancelled { cancelled_at: now };
    Ok(())
  }
}
