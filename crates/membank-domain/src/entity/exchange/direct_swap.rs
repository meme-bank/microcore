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

use crate::{
  entity::economic::{
    hold::HoldId,
    ledger::{
      LedgerEntry,
      LedgerError,
      LedgerTransaction,
      LedgerTransactionKind,
    },
  },
  value::{
    account_id::AccountId,
    asset::AssetLot,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DirectSwapId(pub Uuid);

impl From<Uuid> for DirectSwapId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<DirectSwapId> for Uuid
{
  fn from(value: DirectSwapId) -> Self { value.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectSwapStatus
{
  Pending,
  Completed
  {
    completed_at: DateTime<Utc>
  },
  Cancelled
  {
    cancelled_at: DateTime<Utc>, cancelled_by: AccountId
  },
  Expired
  {
    expired_at: DateTime<Utc>
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum DirectSwapError
{
  #[error("Cannot create a swap with yourself ({0})")]
  SelfSwap(AccountId),
  #[error("Both offered and requested asset baskets must be non-empty")]
  EmptyBasket,
  #[error("Swap expiration timestamp must be in the future")]
  InvalidExpiration,
  #[error("Direct swap {0:?} is not pending")]
  NotPending(DirectSwapId),
  #[error("Direct swap {0:?} has expired")]
  Expired(DirectSwapId),
  #[error("Only counterparty {expected} can accept this swap (got {actual})")]
  NotCounterparty
  {
    expected: AccountId, actual: AccountId
  },
  #[error("Only swap participants can cancel this swap")]
  NotParticipant,
  #[error("Ledger error: {0}")]
  Ledger(#[from] LedgerError),
}

/// Двусторонний P2P-бартер произвольными корзинами любых `Exchangeable`-активов
/// (валюты, сырьё, уникальные станки, акции и облигации).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectSwap
{
  pub id: DirectSwapId,
  pub proposer_id: AccountId,
  pub counterparty_id: AccountId,
  pub proposer_offers: Vec<AssetLot>,
  pub counterparty_requests: Vec<AssetLot>,
  pub proposer_hold_ids: Vec<HoldId>,
  pub status: DirectSwapStatus,
  pub created_at: DateTime<Utc>,
  pub expires_at: DateTime<Utc>,
}

impl DirectSwap
{
  pub fn new(proposer_id: AccountId,
             counterparty_id: AccountId,
             proposer_offers: Vec<AssetLot>,
             counterparty_requests: Vec<AssetLot>,
             proposer_hold_ids: Vec<HoldId>,
             expires_at: DateTime<Utc>)
             -> Result<Self, DirectSwapError>
  {
    if proposer_id == counterparty_id
    {
      return Err(DirectSwapError::SelfSwap(proposer_id));
    }
    if proposer_offers.is_empty() || counterparty_requests.is_empty()
    {
      return Err(DirectSwapError::EmptyBasket);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    if expires_at <= uuid_with_utc.1
    {
      return Err(DirectSwapError::InvalidExpiration);
    }

    Ok(Self { id: DirectSwapId(uuid_with_utc.0),
              proposer_id,
              counterparty_id,
              proposer_offers,
              counterparty_requests,
              proposer_hold_ids,
              status: DirectSwapStatus::Pending,
              created_at: uuid_with_utc.1,
              expires_at })
  }

  /// Принять бартер контрагентом и сформировать атомарную сбалансированную `LedgerTransaction`.
  pub fn accept(&mut self,
                actor_id: AccountId,
                now: DateTime<Utc>)
                -> Result<LedgerTransaction, DirectSwapError>
  {
    if !matches!(self.status, DirectSwapStatus::Pending)
    {
      return Err(DirectSwapError::NotPending(self.id));
    }
    if now >= self.expires_at
    {
      return Err(DirectSwapError::Expired(self.id));
    }
    if actor_id != self.counterparty_id
    {
      return Err(DirectSwapError::NotCounterparty { expected: self.counterparty_id,
                                                    actual: actor_id });
    }

    let mut entries = Vec::with_capacity((self.proposer_offers.len() + self.counterparty_requests.len()) * 2);

    for lot in &self.proposer_offers
    {
      entries.push(LedgerEntry::debit(self.proposer_id, lot.clone()));
      entries.push(LedgerEntry::credit(self.counterparty_id, lot.clone()));
    }
    for lot in &self.counterparty_requests
    {
      entries.push(LedgerEntry::debit(self.counterparty_id, lot.clone()));
      entries.push(LedgerEntry::credit(self.proposer_id, lot.clone()));
    }

    let tx = LedgerTransaction::new(LedgerTransactionKind::Exchange,
                                    entries,
                                    None,
                                    Some(self.id.0),
                                    Some("P2P DirectSwap".into()))?;

    self.status = DirectSwapStatus::Completed { completed_at: now };
    Ok(tx)
  }

  /// Отменить/отклонить оффер (доступно инициатору или контрагенту).
  pub fn cancel(&mut self,
                actor_id: AccountId,
                now: DateTime<Utc>)
                -> Result<(), DirectSwapError>
  {
    if actor_id != self.proposer_id && actor_id != self.counterparty_id
    {
      return Err(DirectSwapError::NotParticipant);
    }
    if !matches!(self.status, DirectSwapStatus::Pending)
    {
      return Err(DirectSwapError::NotPending(self.id));
    }
    self.status = DirectSwapStatus::Cancelled { cancelled_at: now,
                                                cancelled_by: actor_id };
    Ok(())
  }

  pub fn expire(&mut self, now: DateTime<Utc>) -> Result<(), DirectSwapError>
  {
    if !matches!(self.status, DirectSwapStatus::Pending)
    {
      return Err(DirectSwapError::NotPending(self.id));
    }
    self.status = DirectSwapStatus::Expired { expired_at: now };
    Ok(())
  }
}
