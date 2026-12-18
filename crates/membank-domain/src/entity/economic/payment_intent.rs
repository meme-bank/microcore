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
    account_id::{
      AccountId,
      AppClientId,
    },
    asset::AssetLot,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PaymentIntentId(pub Uuid);

impl From<Uuid> for PaymentIntentId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<PaymentIntentId> for Uuid
{
  fn from(value: PaymentIntentId) -> Self { value.0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CaptureMode
{
  /// Средства списываются и зачисляются мерчанту мгновенно при подтверждении покупателем.
  Immediate,
  /// Средства сначала замораживаются в `Hold`, а затем списываются по команде `capture`.
  Hold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentIntentStatus
{
  Pending,
  AuthorizedHold
  {
    payer_id: AccountId,
    hold_id: HoldId,
    authorized_at: DateTime<Utc>,
  },
  Succeeded
  {
    payer_id: AccountId,
    completed_at: DateTime<Utc>,
  },
  Cancelled
  {
    cancelled_at: DateTime<Utc>,
  },
  Expired
  {
    expired_at: DateTime<Utc>,
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum PaymentIntentError
{
  #[error("Idempotency key cannot be empty")]
  EmptyIdempotencyKey,
  #[error("Expiration timestamp must be in the future")]
  InvalidExpiration,
  #[error("Payment intent {0:?} is not pending")]
  NotPending(PaymentIntentId),
  #[error("Payment intent {0:?} is not in authorized hold state")]
  NotAuthorizedHold(PaymentIntentId),
  #[error("Payment intent {0:?} has expired")]
  Expired(PaymentIntentId),
  #[error("Capture mode mismatch: intent uses {expected:?}")]
  CaptureModeMismatch
  {
    expected: CaptureMode
  },
  #[error("Payer cannot be the same account as merchant ({0})")]
  SelfPayment(AccountId),
  #[error("Payment intent {0:?} is already finalized and cannot be cancelled")]
  AlreadyFinalized(PaymentIntentId),
}

/// Платёжный инвойс («Оплатить через НБМ») для интернет-магазинов и внешних сервисов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentIntent
{
  pub id: PaymentIntentId,
  pub app_id: AppClientId,
  pub merchant_id: AccountId,
  pub lot: AssetLot,
  pub capture_mode: CaptureMode,
  pub idempotency_key: String,
  pub description: Option<String>,
  pub status: PaymentIntentStatus,
  pub created_at: DateTime<Utc>,
  pub expires_at: DateTime<Utc>,
}

impl PaymentIntent
{
  pub fn new(app_id: AppClientId,
             merchant_id: AccountId,
             lot: AssetLot,
             capture_mode: CaptureMode,
             idempotency_key: String,
             description: Option<String>,
             expires_at: DateTime<Utc>)
             -> Result<Self, PaymentIntentError>
  {
    if idempotency_key.trim().is_empty()
    {
      return Err(PaymentIntentError::EmptyIdempotencyKey);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    if expires_at <= uuid_with_utc.1
    {
      return Err(PaymentIntentError::InvalidExpiration);
    }

    Ok(Self { id: PaymentIntentId(uuid_with_utc.0),
              app_id,
              merchant_id,
              lot,
              capture_mode,
              idempotency_key,
              description,
              status: PaymentIntentStatus::Pending,
              created_at: uuid_with_utc.1,
              expires_at })
  }

  /// Мгновенно завершить инвойс с режимом `CaptureMode::Immediate`.
  pub fn complete_immediate(&mut self,
                            payer_id: AccountId,
                            now: DateTime<Utc>)
                            -> Result<(), PaymentIntentError>
  {
    if self.capture_mode != CaptureMode::Immediate
    {
      return Err(PaymentIntentError::CaptureModeMismatch { expected: self.capture_mode });
    }
    if !matches!(self.status, PaymentIntentStatus::Pending)
    {
      return Err(PaymentIntentError::NotPending(self.id));
    }
    if now >= self.expires_at
    {
      return Err(PaymentIntentError::Expired(self.id));
    }
    if payer_id == self.merchant_id
    {
      return Err(PaymentIntentError::SelfPayment(payer_id));
    }

    self.status = PaymentIntentStatus::Succeeded { payer_id,
                                                   completed_at: now };
    Ok(())
  }

  /// Зафиксировать эскроу-удержание (`CaptureMode::Hold`) после подтверждения покупателем.
  pub fn authorize_hold(&mut self,
                        payer_id: AccountId,
                        hold_id: HoldId,
                        now: DateTime<Utc>)
                        -> Result<(), PaymentIntentError>
  {
    if self.capture_mode != CaptureMode::Hold
    {
      return Err(PaymentIntentError::CaptureModeMismatch { expected: self.capture_mode });
    }
    if !matches!(self.status, PaymentIntentStatus::Pending)
    {
      return Err(PaymentIntentError::NotPending(self.id));
    }
    if now >= self.expires_at
    {
      return Err(PaymentIntentError::Expired(self.id));
    }
    if payer_id == self.merchant_id
    {
      return Err(PaymentIntentError::SelfPayment(payer_id));
    }

    self.status = PaymentIntentStatus::AuthorizedHold { payer_id,
                                                        hold_id,
                                                        authorized_at: now };
    Ok(())
  }

  /// Завершить оплату ранее замороженного инвойса (`AuthorizedHold -> Succeeded`).
  pub fn capture_hold(&mut self,
                      now: DateTime<Utc>)
                      -> Result<(AccountId, HoldId), PaymentIntentError>
  {
    let (payer_id, hold_id) = match self.status
    {
      PaymentIntentStatus::AuthorizedHold { payer_id, hold_id, .. } => (payer_id, hold_id),
      _ => return Err(PaymentIntentError::NotAuthorizedHold(self.id)),
    };

    self.status = PaymentIntentStatus::Succeeded { payer_id,
                                                   completed_at: now };
    Ok((payer_id, hold_id))
  }

  /// Отменить инвойс (до финального списания).
  pub fn cancel(&mut self, now: DateTime<Utc>) -> Result<Option<HoldId>, PaymentIntentError>
  {
    match self.status
    {
      PaymentIntentStatus::Pending =>
      {
        self.status = PaymentIntentStatus::Cancelled { cancelled_at: now };
        Ok(None)
      }
      PaymentIntentStatus::AuthorizedHold { hold_id, .. } =>
      {
        self.status = PaymentIntentStatus::Cancelled { cancelled_at: now };
        Ok(Some(hold_id))
      }
      _ => Err(PaymentIntentError::AlreadyFinalized(self.id)),
    }
  }

  /// Пометить неоплаченный инвойс просроченным.
  pub fn expire(&mut self, now: DateTime<Utc>) -> Result<(), PaymentIntentError>
  {
    if !matches!(self.status, PaymentIntentStatus::Pending)
    {
      return Err(PaymentIntentError::NotPending(self.id));
    }
    self.status = PaymentIntentStatus::Expired { expired_at: now };
    Ok(())
  }
}
