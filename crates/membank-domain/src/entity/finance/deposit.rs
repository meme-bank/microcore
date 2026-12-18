use chrono::{
  DateTime,
  Duration,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use rust_decimal::RoundingStrategy;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::value::{
  account_id::AccountId,
  money::{
    Money,
    MoneyError,
  },
  rate::{
    AnnualPercentageRate,
    BasisPoints,
    RateError,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DepositId(pub Uuid);

impl From<Uuid> for DepositId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<DepositId> for Uuid
{
  fn from(value: DepositId) -> Self { value.0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DepositKind
{
  /// Вклад до востребования (бессрочный, закрытие в любой момент без штрафа).
  Demand,
  /// Срочный вклад (`1 игровой месяц = 1 реальный день`).
  Term
  {
    term_game_months: u32,
    /// Штраф на накопленные проценты при досрочном закрытии (например, `10_000 bps` = потеря всех %).
    early_withdrawal_penalty_bps: BasisPoints,
  },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DepositStatus
{
  Active,
  Closed
  {
    closed_at: DateTime<Utc>,
  },
  Defaulted
  {
    defaulted_at: DateTime<Utc>,
  },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepositPayout
{
  pub principal: Money,
  pub interest: Money,
  pub early_penalty: Money,
  pub total: Money,
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum DepositError
{
  #[error("Bank and depositor must be distinct accounts")]
  SameParties,
  #[error("Deposit principal must be positive")]
  InvalidPrincipal,
  #[error("Term deposit duration must be at least 1 game month")]
  InvalidTerm,
  #[error("Deposit {0:?} is not active")]
  NotActive(DepositId),
  #[error("Interest for game month {0} was already accrued on this deposit")]
  DuplicateMonthlyTick(u64),
  #[error("Money error: {0}")]
  Money(#[from] MoneyError),
  #[error("Rate error: {0}")]
  Rate(#[from] RateError),
}

/// Банковский депозит (открывается в конкретном банке, проценты оплачиваются из реального баланса банка).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deposit
{
  pub id: DepositId,
  pub bank_id: AccountId,
  pub depositor_id: AccountId,
  pub principal: Money,
  pub accrued_interest: Money,
  pub apr: AnnualPercentageRate,
  pub kind: DepositKind,
  pub capitalize_interest: bool,
  pub opened_at: DateTime<Utc>,
  pub matures_at: Option<DateTime<Utc>>,
  pub last_tick_game_month: Option<u64>,
  pub status: DepositStatus,
}

impl Deposit
{
  pub fn new(bank_id: AccountId,
             depositor_id: AccountId,
             principal: Money,
             apr: AnnualPercentageRate,
             kind: DepositKind,
             capitalize_interest: bool)
             -> Result<Self, DepositError>
  {
    if bank_id == depositor_id
    {
      return Err(DepositError::SameParties);
    }
    if !principal.is_positive()
    {
      return Err(DepositError::InvalidPrincipal);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    let matures_at = match kind
    {
      DepositKind::Demand => None,
      DepositKind::Term { term_game_months, .. } =>
      {
        if term_game_months == 0
        {
          return Err(DepositError::InvalidTerm);
        }
        Some(uuid_with_utc.1 + Duration::days(i64::from(term_game_months)))
      }
    };

    let accrued_interest = Money::zero(principal.currency_code.clone());

    Ok(Self { id: DepositId(uuid_with_utc.0),
              bank_id,
              depositor_id,
              principal,
              accrued_interest,
              apr,
              kind,
              capitalize_interest,
              opened_at: uuid_with_utc.1,
              matures_at,
              last_tick_game_month: None,
              status: DepositStatus::Active })
  }

  /// Идемпотентное начисление процентов за 1 игровой месяц (`00:00 UTC`).
  /// Возвращает сумму процентов, которую банк обязан списать со своего реального счёта.
  pub fn accrue_monthly_interest(&mut self, game_month_id: u64) -> Result<Money, DepositError>
  {
    if !matches!(self.status, DepositStatus::Active)
    {
      return Err(DepositError::NotActive(self.id));
    }
    if self.last_tick_game_month
           .is_some_and(|m| m >= game_month_id)
    {
      return Err(DepositError::DuplicateMonthlyTick(game_month_id));
    }

    let raw_interest = self.principal.try_mul(self.apr.monthly_rate())?;
    let interest = Money::new(raw_interest.amount
                                          .round_dp_with_strategy(8, RoundingStrategy::ToZero),
                              self.principal.currency_code.clone());

    if self.capitalize_interest
    {
      self.principal = self.principal.try_add(&interest)?;
    }
    else
    {
      self.accrued_interest = self.accrued_interest.try_add(&interest)?;
    }

    self.last_tick_game_month = Some(game_month_id);
    Ok(interest)
  }

  /// Закрыть депозит и рассчитать итоговую выплату вкладчику (с учётом штрафа при досрочном снятии).
  pub fn close(&mut self, now: DateTime<Utc>) -> Result<DepositPayout, DepositError>
  {
    if !matches!(self.status, DepositStatus::Active)
    {
      return Err(DepositError::NotActive(self.id));
    }

    let penalty_amount = match (self.kind, self.matures_at)
    {
      (DepositKind::Term { early_withdrawal_penalty_bps,
                           .. },
       Some(matures_at))
        if now < matures_at =>
      {
        early_withdrawal_penalty_bps.apply_to(self.accrued_interest.amount)?
                                    .round_dp_with_strategy(8, RoundingStrategy::ToZero)
      }
      _ => rust_decimal::Decimal::ZERO,
    };

    let early_penalty = Money::new(penalty_amount, self.principal.currency_code.clone());
    let interest = self.accrued_interest.try_sub(&early_penalty)?;
    let total = self.principal.try_add(&interest)?;

    self.status = DepositStatus::Closed { closed_at: now };

    Ok(DepositPayout { principal: self.principal.clone(),
                       interest,
                       early_penalty,
                       total })
  }

  pub fn mark_defaulted(&mut self, now: DateTime<Utc>) -> Result<(), DepositError>
  {
    if !matches!(self.status, DepositStatus::Active)
    {
      return Err(DepositError::NotActive(self.id));
    }
    self.status = DepositStatus::Defaulted { defaulted_at: now };
    Ok(())
  }
}
