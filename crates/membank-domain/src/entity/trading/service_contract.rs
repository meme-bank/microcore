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
  entity::economic::hold::HoldId,
  value::{
    account_id::AccountId,
    asset::AssetLot,
    rate::BasisPoints,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ServiceContractId(pub Uuid);

impl From<Uuid> for ServiceContractId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<ServiceContractId> for Uuid
{
  fn from(value: ServiceContractId) -> Self { value.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceContractStatus
{
  Draft,
  Active
  {
    escrow_hold_id: HoldId, activated_at: DateTime<Utc>
  },
  Submitted
  {
    escrow_hold_id: HoldId, submitted_at: DateTime<Utc>
  },
  Disputed
  {
    escrow_hold_id: HoldId,
    opened_by: AccountId,
    reason: String,
    disputed_at: DateTime<Utc>,
  },
  Completed
  {
    /// Доля эскроу, ушедшая исполнителю (`10_000 bps` = 100%, `0 bps` = полный возврат заказчику).
    contractor_payout_bps: BasisPoints,
    completed_at: DateTime<Utc>,
  },
  Cancelled
  {
    cancelled_at: DateTime<Utc>
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ServiceContractError
{
  #[error("Client and contractor must be distinct accounts")]
  SameParties,
  #[error("Arbiter cannot be the client or contractor")]
  InvalidArbiter,
  #[error("Contract title and description cannot be empty")]
  EmptyDescription,
  #[error("Contract deadline must be in the future")]
  InvalidDeadline,
  #[error("Contract {0:?} is not in expected state for this transition")]
  InvalidState(ServiceContractId),
  #[error("Account {0} is not authorized to perform this contract action")]
  Unauthorized(AccountId),
  #[error("Contract has no assigned arbiter to resolve disputes")]
  NoArbiterAssigned,
}

/// Контракт на оказание нематериальной услуги (дизайн, разработка, аудит, юриспруденция, логистика)
/// с обязательным эскроу (`Hold`) и опциональным арбитражем при споре.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceContract
{
  pub id: ServiceContractId,
  pub client_id: AccountId,
  pub contractor_id: AccountId,
  pub arbiter_id: Option<AccountId>,
  pub title: String,
  pub description: String,
  pub reward: AssetLot,
  pub status: ServiceContractStatus,
  pub created_at: DateTime<Utc>,
  pub deadline_at: DateTime<Utc>,
}

impl ServiceContract
{
  #[allow(clippy::too_many_arguments)]
  pub fn new(client_id: AccountId,
             contractor_id: AccountId,
             arbiter_id: Option<AccountId>,
             title: String,
             description: String,
             reward: AssetLot,
             deadline_at: DateTime<Utc>)
             -> Result<Self, ServiceContractError>
  {
    if client_id == contractor_id
    {
      return Err(ServiceContractError::SameParties);
    }
    if let Some(arb) = arbiter_id
      && (arb == client_id || arb == contractor_id)
    {
      return Err(ServiceContractError::InvalidArbiter);
    }
    if title.trim().is_empty() || description.trim().is_empty()
    {
      return Err(ServiceContractError::EmptyDescription);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    if deadline_at <= uuid_with_utc.1
    {
      return Err(ServiceContractError::InvalidDeadline);
    }

    Ok(Self { id: ServiceContractId(uuid_with_utc.0),
              client_id,
              contractor_id,
              arbiter_id,
              title,
              description,
              reward,
              status: ServiceContractStatus::Draft,
              created_at: uuid_with_utc.1,
              deadline_at })
  }

  /// Активировать контракт после заморозки вознаграждения заказчика в эскроу (`Hold`).
  pub fn activate(&mut self,
                  escrow_hold_id: HoldId,
                  now: DateTime<Utc>)
                  -> Result<(), ServiceContractError>
  {
    if !matches!(self.status, ServiceContractStatus::Draft)
    {
      return Err(ServiceContractError::InvalidState(self.id));
    }
    self.status = ServiceContractStatus::Active { escrow_hold_id,
                                                  activated_at: now };
    Ok(())
  }

  /// Отметить работу сданной (исполнитель).
  pub fn submit_work(&mut self,
                     actor_id: AccountId,
                     now: DateTime<Utc>)
                     -> Result<(), ServiceContractError>
  {
    if actor_id != self.contractor_id
    {
      return Err(ServiceContractError::Unauthorized(actor_id));
    }
    let escrow_hold_id = match self.status
    {
      ServiceContractStatus::Active { escrow_hold_id, .. } => escrow_hold_id,
      _ => return Err(ServiceContractError::InvalidState(self.id)),
    };
    self.status = ServiceContractStatus::Submitted { escrow_hold_id,
                                                     submitted_at: now };
    Ok(())
  }

  /// Принять выполненную работу заказчиком -> 100% эскроу уходит исполнителю.
  pub fn approve_completion(&mut self,
                            actor_id: AccountId,
                            now: DateTime<Utc>)
                            -> Result<HoldId, ServiceContractError>
  {
    if actor_id != self.client_id
    {
      return Err(ServiceContractError::Unauthorized(actor_id));
    }
    let escrow_hold_id = match self.status
    {
      ServiceContractStatus::Active { escrow_hold_id, .. }
      | ServiceContractStatus::Submitted { escrow_hold_id, .. } => escrow_hold_id,
      _ => return Err(ServiceContractError::InvalidState(self.id)),
    };

    self.status = ServiceContractStatus::Completed { contractor_payout_bps:
                                                       BasisPoints::new(BasisPoints::MAX)
                                                         .expect("MAX is valid"),
                                                     completed_at: now };
    Ok(escrow_hold_id)
  }

  /// Открыть спор (любая из сторон) для разбора назначенным арбитром.
  pub fn open_dispute(&mut self,
                      actor_id: AccountId,
                      reason: String,
                      now: DateTime<Utc>)
                      -> Result<(), ServiceContractError>
  {
    if actor_id != self.client_id && actor_id != self.contractor_id
    {
      return Err(ServiceContractError::Unauthorized(actor_id));
    }
    if self.arbiter_id.is_none()
    {
      return Err(ServiceContractError::NoArbiterAssigned);
    }
    let escrow_hold_id = match self.status
    {
      ServiceContractStatus::Active { escrow_hold_id, .. }
      | ServiceContractStatus::Submitted { escrow_hold_id, .. } => escrow_hold_id,
      _ => return Err(ServiceContractError::InvalidState(self.id)),
    };

    self.status = ServiceContractStatus::Disputed { escrow_hold_id,
                                                    opened_by: actor_id,
                                                    reason,
                                                    disputed_at: now };
    Ok(())
  }

  /// Вынести решение арбитра: определяет долю эскроу для исполнителя (`contractor_payout_bps`),
  /// остаток возвращается заказчику.
  pub fn resolve_dispute(&mut self,
                         arbiter_actor_id: AccountId,
                         contractor_payout_bps: BasisPoints,
                         now: DateTime<Utc>)
                         -> Result<HoldId, ServiceContractError>
  {
    let expected_arbiter = self.arbiter_id.ok_or(ServiceContractError::NoArbiterAssigned)?;
    if arbiter_actor_id != expected_arbiter
    {
      return Err(ServiceContractError::Unauthorized(arbiter_actor_id));
    }
    let escrow_hold_id = match self.status
    {
      ServiceContractStatus::Disputed { escrow_hold_id, .. } => escrow_hold_id,
      _ => return Err(ServiceContractError::InvalidState(self.id)),
    };

    self.status = ServiceContractStatus::Completed { contractor_payout_bps,
                                                     completed_at: now };
    Ok(escrow_hold_id)
  }

  pub fn cancel_draft(&mut self,
                      actor_id: AccountId,
                      now: DateTime<Utc>)
                      -> Result<(), ServiceContractError>
  {
    if actor_id != self.client_id && actor_id != self.contractor_id
    {
      return Err(ServiceContractError::Unauthorized(actor_id));
    }
    if !matches!(self.status, ServiceContractStatus::Draft)
    {
      return Err(ServiceContractError::InvalidState(self.id));
    }
    self.status = ServiceContractStatus::Cancelled { cancelled_at: now };
    Ok(())
  }
}
