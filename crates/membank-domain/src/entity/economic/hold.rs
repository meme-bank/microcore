use chrono::{
  DateTime,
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
  account_id::{
    AccountId,
    AppClientId,
  },
  asset::AssetLot,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HoldId(pub Uuid);

impl From<Uuid> for HoldId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<HoldId> for Uuid
{
  fn from(value: HoldId) -> Self { value.0 }
}

/// Причина блокировки актива в эскроу.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldReason
{
  OrderBook
  {
    order_id: Uuid,
  },
  DirectSwap
  {
    swap_id: Uuid,
  },
  ServiceEscrow
  {
    contract_id: Uuid,
  },
  LoanCollateral
  {
    loan_id: Uuid,
  },
  BankReserve
  {
    bank_id: AccountId,
  },
  PaymentIntent
  {
    intent_id: Uuid,
  },
  DelegatedBotHold
  {
    app_id: AppClientId,
    allowance_id: Uuid,
  },
  AuctionBid
  {
    auction_id: Uuid,
  },
  TaxReserve,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldStatus
{
  Active,
  Released
  {
    released_at: DateTime<Utc>,
  },
  Captured
  {
    captured_at: DateTime<Utc>,
    recipient_id: AccountId,
  },
  Expired
  {
    expired_at: DateTime<Utc>,
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum HoldError
{
  #[error("Hold {0:?} is not active")]
  NotActive(HoldId),
  #[error("Hold {0:?} has already expired")]
  AlreadyExpired(HoldId),
  #[error("Hold expiration time must be in the future")]
  InvalidExpiration,
}

/// Запись об удержании (эскроу) любого обмениваемого актива (`AssetLot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold
{
  pub id: HoldId,
  pub owner_id: AccountId,
  pub lot: AssetLot,
  pub reason: HoldReason,
  pub status: HoldStatus,
  pub created_at: DateTime<Utc>,
  pub expires_at: Option<DateTime<Utc>>,
}

impl Hold
{
  pub fn new(owner_id: AccountId,
             lot: AssetLot,
             reason: HoldReason,
             expires_at: Option<DateTime<Utc>>)
             -> Result<Self, HoldError>
  {
    let uuid_with_utc = uuid_v7_with_utc_gen();
    if let Some(exp) = expires_at
       && exp <= uuid_with_utc.1
    {
      return Err(HoldError::InvalidExpiration);
    }

    Ok(Self { id: HoldId(uuid_with_utc.0),
              owner_id,
              lot,
              reason,
              status: HoldStatus::Active,
              created_at: uuid_with_utc.1,
              expires_at })
  }

  pub fn is_active(&self) -> bool { matches!(self.status, HoldStatus::Active) }

  pub fn is_expired(&self, now: DateTime<Utc>) -> bool
  {
    self.expires_at.is_some_and(|exp| now >= exp)
  }

  /// Разблокировать актив обратно владельцу.
  pub fn release(&mut self, now: DateTime<Utc>) -> Result<(), HoldError>
  {
    if !self.is_active()
    {
      return Err(HoldError::NotActive(self.id));
    }
    self.status = HoldStatus::Released { released_at: now };
    Ok(())
  }

  /// Зафиксировать переход заблокированного актива новому владельцу.
  pub fn capture(&mut self, recipient_id: AccountId, now: DateTime<Utc>) -> Result<(), HoldError>
  {
    if !self.is_active()
    {
      return Err(HoldError::NotActive(self.id));
    }
    if self.is_expired(now)
    {
      return Err(HoldError::AlreadyExpired(self.id));
    }
    self.status = HoldStatus::Captured { captured_at: now,
                                         recipient_id };
    Ok(())
  }

  /// Перевести просроченное удержание в статус `Expired`.
  pub fn expire(&mut self, now: DateTime<Utc>) -> Result<(), HoldError>
  {
    if !self.is_active()
    {
      return Err(HoldError::NotActive(self.id));
    }
    self.status = HoldStatus::Expired { expired_at: now };
    Ok(())
  }
}
