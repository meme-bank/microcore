use chrono::{
  DateTime,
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
use uuid::Uuid;

use crate::{
  entity::economic::hold::HoldId,
  value::{
    account_id::AccountId,
    asset::AssetLot,
    money::{
      Money,
      MoneyError,
    },
    rate::{
      AnnualPercentageRate,
      BasisPoints,
      RateError,
    },
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LoanId(pub Uuid);

impl From<Uuid> for LoanId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<LoanId> for Uuid
{
  fn from(value: LoanId) -> Self { value.0 }
}

/// Залоговое обеспечение кредита (любой `Exchangeable` актив, замороженный в `Hold`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollateralInfo
{
  pub hold_id: HoldId,
  pub lot: AssetLot,
  /// Порог ликвидации LTV в базисных пунктах (например, `8500 bps` = 85%).
  pub liquidation_ltv_bps: BasisPoints,
  pub margin_call_issued_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoanSecurityKind
{
  Secured(CollateralInfo),
  Unsecured
  {
    guarantor_id: Option<AccountId>,
    /// Доля входящих переводов должника, автоматически перенаправляемая кредитору при дефолте (например, `5000 bps` = 50%).
    garnishment_bps: BasisPoints,
  },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoanStatus
{
  Active,
  Repaid
  {
    repaid_at: DateTime<Utc>,
  },
  Defaulted
  {
    defaulted_at: DateTime<Utc>,
  },
  Liquidated
  {
    liquidated_at: DateTime<Utc>,
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum LoanError
{
  #[error("Lender and borrower must be distinct accounts")]
  SameParties,
  #[error("Loan principal must be positive")]
  InvalidPrincipal,
  #[error("Loan term and max missed payments must be positive")]
  InvalidTerms,
  #[error("Guarantor cannot be the borrower")]
  InvalidGuarantor,
  #[error("Loan {0:?} is not active")]
  NotActive(LoanId),
  #[error("Loan {0:?} is not defaulted for garnishment")]
  NotDefaulted(LoanId),
  #[error("Loan {0:?} is not secured by collateral")]
  NotSecured(LoanId),
  #[error("Monthly tick {0} was already processed for this loan")]
  DuplicateMonthlyTick(u64),
  #[error("Payment amount must be positive")]
  InvalidPayment,
  #[error("Collateral valuation must be positive")]
  InvalidCollateralValuation,
  #[error("Money error: {0}")]
  Money(#[from] MoneyError),
  #[error("Rate error: {0}")]
  Rate(#[from] RateError),
}

/// Кредитный рейтинг субъекта (`300..=850`), отражающий платёжную дисциплину.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CreditScore(u16);

impl CreditScore
{
  pub const MIN: u16 = 300;
  pub const INITIAL: u16 = 600;
  pub const MAX: u16 = 850;

  pub fn initial() -> Self { Self(Self::INITIAL) }

  pub fn value(self) -> u16 { self.0 }

  pub fn record_on_time_repayment(&mut self) { self.0 = (self.0 + 15).min(Self::MAX); }

  pub fn record_missed_payment(&mut self) { self.0 = self.0.saturating_sub(35).max(Self::MIN); }

  pub fn record_default(&mut self) { self.0 = self.0.saturating_sub(150).max(Self::MIN); }
}

/// Банковский или P2P-кредит с поддержкой залогов (`Exchangeable`), LTV-ликвидации,
/// поручителей и автоматического взыскания (`Garnishment`) при дефолте.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loan
{
  pub id: LoanId,
  pub lender_id: AccountId,
  pub borrower_id: AccountId,
  pub principal_remaining: Money,
  pub accrued_interest: Money,
  pub apr: AnnualPercentageRate,
  pub term_game_months: u32,
  pub missed_payments: u32,
  pub max_missed_payments: u32,
  pub security: LoanSecurityKind,
  pub last_tick_game_month: Option<u64>,
  pub status: LoanStatus,
  pub created_at: DateTime<Utc>,
}

impl Loan
{
  #[allow(clippy::too_many_arguments)]
  pub fn new(lender_id: AccountId,
             borrower_id: AccountId,
             principal: Money,
             apr: AnnualPercentageRate,
             term_game_months: u32,
             max_missed_payments: u32,
             security: LoanSecurityKind)
             -> Result<Self, LoanError>
  {
    if lender_id == borrower_id
    {
      return Err(LoanError::SameParties);
    }
    if !principal.is_positive()
    {
      return Err(LoanError::InvalidPrincipal);
    }
    if term_game_months == 0 || max_missed_payments == 0
    {
      return Err(LoanError::InvalidTerms);
    }
    if let LoanSecurityKind::Unsecured { guarantor_id: Some(g),
                                         .. } = &security
       && *g == borrower_id
    {
      return Err(LoanError::InvalidGuarantor);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    let accrued_interest = Money::zero(principal.currency_code.clone());

    Ok(Self { id: LoanId(uuid_with_utc.0),
              lender_id,
              borrower_id,
              principal_remaining: principal,
              accrued_interest,
              apr,
              term_game_months,
              missed_payments: 0,
              max_missed_payments,
              security,
              last_tick_game_month: None,
              status: LoanStatus::Active,
              created_at: uuid_with_utc.1 })
  }

  pub fn total_debt(&self) -> Result<Money, LoanError>
  {
    Ok(self.principal_remaining.try_add(&self.accrued_interest)?)
  }

  /// Ежемесячный тик начисления процентов (`00:00 UTC`).
  pub fn accrue_monthly_tick(&mut self,
                             game_month_id: u64,
                             payment_received: bool)
                             -> Result<Money, LoanError>
  {
    if !matches!(self.status, LoanStatus::Active)
    {
      return Err(LoanError::NotActive(self.id));
    }
    if self.last_tick_game_month
           .is_some_and(|m| m >= game_month_id)
    {
      return Err(LoanError::DuplicateMonthlyTick(game_month_id));
    }

    let raw_interest = self.principal_remaining.try_mul(self.apr.monthly_rate())?;
    let interest = Money::new(raw_interest.amount
                                          .round_dp_with_strategy(8, RoundingStrategy::ToZero),
                              self.principal_remaining.currency_code.clone());
    self.accrued_interest = self.accrued_interest.try_add(&interest)?;

    if payment_received
    {
      self.missed_payments = 0;
    }
    else
    {
      self.missed_payments += 1;
    }

    self.last_tick_game_month = Some(game_month_id);
    Ok(interest)
  }

  /// Погасить часть или весь долг (сначала гасятся проценты, затем тело кредита).
  /// Возвращает сумму возможной переплаты (сдачи), которую следует вернуть плательщику.
  pub fn apply_repayment(&mut self, payment: &Money, now: DateTime<Utc>)
                         -> Result<Money, LoanError>
  {
    if !matches!(self.status,
                 LoanStatus::Active | LoanStatus::Defaulted { .. })
    {
      return Err(LoanError::NotActive(self.id));
    }
    self.principal_remaining
        .ensure_same_currency(&payment.currency_code)?;
    if !payment.is_positive()
    {
      return Err(LoanError::InvalidPayment);
    }

    let mut remaining = payment.amount;

    let pay_interest = remaining.min(self.accrued_interest.amount);
    self.accrued_interest.amount -= pay_interest;
    remaining -= pay_interest;

    let pay_principal = remaining.min(self.principal_remaining.amount);
    self.principal_remaining.amount -= pay_principal;
    remaining -= pay_principal;

    if self.principal_remaining.is_zero() && self.accrued_interest.is_zero()
    {
      self.status = LoanStatus::Repaid { repaid_at: now };
      self.missed_payments = 0;
    }

    Ok(Money::new(remaining, payment.currency_code.clone()))
  }

  /// Текущий LTV в базисных пунктах (`debt_mlc / collateral_value_mlc * 10_000`).
  pub fn current_ltv_bps(&self,
                         debt_mlc: Decimal,
                         collateral_value_mlc: Decimal)
                         -> Result<u32, LoanError>
  {
    if collateral_value_mlc <= Decimal::ZERO
    {
      return Err(LoanError::InvalidCollateralValuation);
    }
    let ratio_bps = (debt_mlc * Decimal::from(BasisPoints::MAX) / collateral_value_mlc)
      .round_dp_with_strategy(0, RoundingStrategy::ToZero);
    Ok(u32::try_from(ratio_bps).unwrap_or(u32::MAX))
  }

  /// Проверить, сработал ли триггер ликвидации залогового кредита
  /// (превышен порог просрочек ИЛИ текущий LTV >= `liquidation_ltv_bps`).
  pub fn should_liquidate(&self,
                          debt_mlc: Decimal,
                          collateral_value_mlc: Decimal)
                          -> Result<bool, LoanError>
  {
    let LoanSecurityKind::Secured(collateral) = &self.security
    else
    {
      return Err(LoanError::NotSecured(self.id));
    };

    if self.missed_payments >= self.max_missed_payments
    {
      return Ok(true);
    }
    let ltv = self.current_ltv_bps(debt_mlc, collateral_value_mlc)?;
    Ok(ltv >= collateral.liquidation_ltv_bps.value())
  }

  /// Перевести залоговый кредит в статус `Liquidated`, вернув `HoldId` залога для изъятия/аукциона.
  pub fn liquidate(&mut self, now: DateTime<Utc>) -> Result<HoldId, LoanError>
  {
    if !matches!(self.status, LoanStatus::Active)
    {
      return Err(LoanError::NotActive(self.id));
    }
    let hold_id = match &self.security
    {
      LoanSecurityKind::Secured(c) => c.hold_id,
      LoanSecurityKind::Unsecured { .. } => return Err(LoanError::NotSecured(self.id)),
    };

    self.status = LoanStatus::Liquidated { liquidated_at: now };
    Ok(hold_id)
  }

  /// Зафиксировать дефолт по беззалоговому кредиту (активирует режим автоареста входящих `Garnishment`).
  pub fn declare_default(&mut self, now: DateTime<Utc>) -> Result<(), LoanError>
  {
    if !matches!(self.status, LoanStatus::Active)
    {
      return Err(LoanError::NotActive(self.id));
    }
    self.status = LoanStatus::Defaulted { defaulted_at: now };
    Ok(())
  }

  /// Вычислить сумму автоматического удержания (`Garnishment`) с входящего перевода должника
  /// в счёт погашения дефолтного беззалогового кредита.
  pub fn calculate_garnishment(&self, incoming: &Money) -> Result<Money, LoanError>
  {
    if !matches!(self.status, LoanStatus::Defaulted { .. })
    {
      return Err(LoanError::NotDefaulted(self.id));
    }
    self.principal_remaining
        .ensure_same_currency(&incoming.currency_code)?;

    let garnishment_bps = match &self.security
    {
      LoanSecurityKind::Unsecured { garnishment_bps, .. } => *garnishment_bps,
      LoanSecurityKind::Secured(_) => BasisPoints::ZERO,
    };

    let max_garnish = garnishment_bps.apply_to(incoming.amount)?
                                     .round_dp_with_strategy(8, RoundingStrategy::ToZero);
    let total_debt = self.total_debt()?;
    let withheld = max_garnish.min(total_debt.amount);

    Ok(Money::new(withheld, incoming.currency_code.clone()))
  }
}
