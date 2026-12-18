use chrono::{
  DateTime,
  Utc,
};
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

use crate::value::{
  account_id::AccountId,
  rate::{
    BasisPoints,
    RateError,
  },
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BankStatus
{
  Active,
  Suspended
  {
    suspended_at: DateTime<Utc>,
  },
  Insolvent
  {
    declared_at: DateTime<Utc>,
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum BankError
{
  #[error("Capital buffer must be positive")]
  InvalidCapital,
  #[error("Amount must be positive")]
  InvalidAmount,
  #[error("Bank {0} is not active")]
  NotActive(AccountId),
  #[error("Withdrawal {requested} exceeds bank deposits {total_deposits}")]
  InsufficientDeposits
  {
    requested: Decimal,
    total_deposits: Decimal,
  },
  #[error("Rate calculation error: {0}")]
  Rate(#[from] RateError),
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Профиль лицензированного коммерческого банка (организации) с нормативом обязательного резервирования,
/// показателями надёжности и механизмом банкротства.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankProfile
{
  pub organization_id: AccountId,
  pub regulator_jurisdiction_id: AccountId,
  pub capital_buffer_mlc: Decimal,
  /// Норматив обязательного резервирования (например, `2000 bps` = 20% депозитов заморожены в резерве).
  pub reserve_ratio_bps: BasisPoints,
  pub total_deposits_mlc: Decimal,
  pub mandatory_reserve_mlc: Decimal,
  pub outstanding_loans_mlc: Decimal,
  pub non_performing_loans_mlc: Decimal,
  /// Опциональный лимит страхования вкладов на одного вкладчика (в `MLC`).
  pub deposit_insurance_cap_mlc: Option<Decimal>,
  pub status: BankStatus,
  pub licensed_at: DateTime<Utc>,
}

impl BankProfile
{
  pub fn new(organization_id: AccountId,
             regulator_jurisdiction_id: AccountId,
             capital_buffer_mlc: Decimal,
             reserve_ratio_bps: BasisPoints,
             deposit_insurance_cap_mlc: Option<Decimal>)
             -> Result<Self, BankError>
  {
    if capital_buffer_mlc <= Decimal::ZERO
    {
      return Err(BankError::InvalidCapital);
    }

    Ok(Self { organization_id,
              regulator_jurisdiction_id,
              capital_buffer_mlc,
              reserve_ratio_bps,
              total_deposits_mlc: Decimal::ZERO,
              mandatory_reserve_mlc: Decimal::ZERO,
              outstanding_loans_mlc: Decimal::ZERO,
              non_performing_loans_mlc: Decimal::ZERO,
              deposit_insurance_cap_mlc,
              status: BankStatus::Active,
              licensed_at: Utc::now() })
  }

  pub fn is_active(&self) -> bool { matches!(self.status, BankStatus::Active) }

  /// Вычислить обязательный резерв для нового вклада.
  pub fn required_reserve_for(&self, deposit_amount_mlc: Decimal) -> Result<Decimal, BankError>
  {
    if deposit_amount_mlc <= Decimal::ZERO
    {
      return Err(BankError::InvalidAmount);
    }
    Ok(self.reserve_ratio_bps.apply_to(deposit_amount_mlc)?)
  }

  /// Зарегистрировать приём нового депозита, вернув сумму обязательного резерва к заморозке (`HoldReason::BankReserve`).
  pub fn register_deposit(&mut self, deposit_amount_mlc: Decimal) -> Result<Decimal, BankError>
  {
    if !self.is_active()
    {
      return Err(BankError::NotActive(self.organization_id));
    }
    let reserve = self.required_reserve_for(deposit_amount_mlc)?;
    self.total_deposits_mlc = self.total_deposits_mlc
                                  .checked_add(deposit_amount_mlc)
                                  .ok_or(BankError::Overflow)?;
    self.mandatory_reserve_mlc = self.mandatory_reserve_mlc
                                     .checked_add(reserve)
                                     .ok_or(BankError::Overflow)?;
    Ok(reserve)
  }

  /// Зарегистрировать возврат депозита вкладчику, вернув освобождаемую часть обязательного резерва.
  pub fn release_deposit(&mut self, deposit_amount_mlc: Decimal) -> Result<Decimal, BankError>
  {
    if deposit_amount_mlc <= Decimal::ZERO
    {
      return Err(BankError::InvalidAmount);
    }
    if deposit_amount_mlc > self.total_deposits_mlc
    {
      return Err(BankError::InsufficientDeposits { requested: deposit_amount_mlc,
                                                   total_deposits: self.total_deposits_mlc });
    }
    let released_reserve = self.required_reserve_for(deposit_amount_mlc)?
                               .min(self.mandatory_reserve_mlc);
    self.total_deposits_mlc -= deposit_amount_mlc;
    self.mandatory_reserve_mlc -= released_reserve;
    Ok(released_reserve)
  }

  /// Максимальный объём привлечённых депозитов, доступный банку для выдачи в кредиты.
  pub fn max_lendable_from_deposits(&self) -> Decimal
  {
    (self.total_deposits_mlc - self.mandatory_reserve_mlc).max(Decimal::ZERO)
  }

  /// Коэффициент достаточности капитала (`capital_buffer / total_deposits`).
  pub fn capital_adequacy_ratio(&self) -> Option<Decimal>
  {
    if self.total_deposits_mlc.is_zero()
    {
      return None;
    }
    self.capital_buffer_mlc.checked_div(self.total_deposits_mlc)
  }

  /// Доля просроченных кредитов (`NPL ratio = non_performing / outstanding`).
  pub fn npl_ratio(&self) -> Decimal
  {
    if self.outstanding_loans_mlc.is_zero()
    {
      return Decimal::ZERO;
    }
    self.non_performing_loans_mlc
        .checked_div(self.outstanding_loans_mlc)
        .unwrap_or(Decimal::ZERO)
  }

  /// Объявить банкротство банка (при неспособности выплатить проценты или вернуть вклад).
  pub fn declare_insolvency(&mut self, now: DateTime<Utc>)
  {
    self.status = BankStatus::Insolvent { declared_at: now };
  }
}
