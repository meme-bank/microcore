use chrono::{
  DateTime,
  Duration,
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
  money::{
    Money,
    MoneyError,
  },
  rate::{
    BasisPoints,
    RateError,
  },
};

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum TaxError
{
  #[error("Tax rate {requested_bps} bps exceeds jurisdiction ceiling {max_bps} bps")]
  RateExceedsCeiling
  {
    requested_bps: u32, max_bps: u32
  },
  #[error("License fee cannot be negative")]
  NegativeLicenseFee,
  #[error("Taxable amount must be positive")]
  InvalidAmount,
  #[error("Rate error: {0}")]
  Rate(#[from] RateError),
  #[error("Money error: {0}")]
  Money(#[from] MoneyError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TaxKind
{
  SalesTax,
  DividendTax,
  CustomsTariff,
  LicenseFee,
}

/// Набор налоговых ставок юрисдикции.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxRates
{
  /// НДС / налог с продаж на витринах, бирже и услугах.
  pub sales_tax: BasisPoints,
  /// Налог на дивиденды и процентный доход по депозитам.
  pub dividend_tax: BasisPoints,
  /// Базовая таможенная пошлина на трансграничный обмен/импорт.
  pub customs_tariff: BasisPoints,
  /// Периодический лицензионный/патентный сбор (в пересчёте на `MLC`).
  pub license_fee_mlc: Decimal,
}

impl Default for TaxRates
{
  fn default() -> Self
  {
    Self { sales_tax: BasisPoints::ZERO,
           dividend_tax: BasisPoints::ZERO,
           customs_tariff: BasisPoints::ZERO,
           license_fee_mlc: Decimal::ZERO }
  }
}

/// Запланированное изменение налоговых ставок (вступает в силу со следующего игрового месяца = через 24 часа).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTaxChange
{
  pub new_rates: TaxRates,
  pub scheduled_at: DateTime<Utc>,
  pub effective_at: DateTime<Utc>,
}

/// Результат удержания налога со сделки/дохода.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxBreakdown
{
  pub kind: TaxKind,
  pub gross: Money,
  pub tax: Money,
  pub net: Money,
  pub applied_bps: BasisPoints,
  pub treasury_account_id: AccountId,
}

/// Налоговая политика государства или союза.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxPolicy
{
  pub jurisdiction_id: AccountId,
  pub treasury_account_id: AccountId,
  pub active_rates: TaxRates,
  pub pending_change: Option<PendingTaxChange>,
  pub max_allowed_tax_bps: BasisPoints,
  pub notice_period_hours: i64,
}

impl TaxPolicy
{
  /// Стандартный срок уведомления игроков об изменении налогов — 24 часа (`1 игровой месяц`).
  pub const DEFAULT_NOTICE_HOURS: i64 = 24;

  pub fn new(jurisdiction_id: AccountId,
             treasury_account_id: AccountId,
             initial_rates: TaxRates,
             max_allowed_tax_bps: BasisPoints)
             -> Result<Self, TaxError>
  {
    Self::validate_rates(&initial_rates, max_allowed_tax_bps)?;

    Ok(Self { jurisdiction_id,
              treasury_account_id,
              active_rates: initial_rates,
              pending_change: None,
              max_allowed_tax_bps,
              notice_period_hours: Self::DEFAULT_NOTICE_HOURS })
  }

  fn validate_rates(rates: &TaxRates, ceiling: BasisPoints) -> Result<(), TaxError>
  {
    for rate in [rates.sales_tax, rates.dividend_tax, rates.customs_tariff]
    {
      if rate.value() > ceiling.value()
      {
        return Err(TaxError::RateExceedsCeiling { requested_bps: rate.value(),
                                                  max_bps: ceiling.value() });
      }
    }
    if rates.license_fee_mlc < Decimal::ZERO
    {
      return Err(TaxError::NegativeLicenseFee);
    }
    Ok(())
  }

  /// Объявить изменение налоговых ставок. Вступит в силу через `notice_period_hours` (24ч = 1 игровой месяц).
  pub fn schedule_rate_change(&mut self,
                              new_rates: TaxRates,
                              now: DateTime<Utc>)
                              -> Result<&PendingTaxChange, TaxError>
  {
    Self::validate_rates(&new_rates, self.max_allowed_tax_bps)?;

    let effective_at = now + Duration::hours(self.notice_period_hours);
    self.pending_change = Some(PendingTaxChange { new_rates,
                                                  scheduled_at: now,
                                                  effective_at });
    Ok(self.pending_change.as_ref().expect("just set"))
  }

  /// Применить запланированные ставки, если наступил момент `effective_at`.
  /// Возвращает `true`, если ставки обновились.
  pub fn apply_pending_if_due(&mut self, now: DateTime<Utc>) -> bool
  {
    let is_due = self.pending_change
                     .as_ref()
                     .is_some_and(|pending| now >= pending.effective_at);
    if is_due
      && let Some(pending) = self.pending_change.take()
    {
      self.active_rates = pending.new_rates;
      return true;
    }
    false
  }

  fn compute_breakdown(&self,
                       kind: TaxKind,
                       gross: &Money,
                       rate: BasisPoints)
                       -> Result<TaxBreakdown, TaxError>
  {
    if !gross.is_positive()
    {
      return Err(TaxError::InvalidAmount);
    }

    let tax_amount = rate.apply_to(gross.amount)?;
    let tax = Money::new(tax_amount, gross.currency_code.clone());
    let net = gross.try_sub(&tax)?;

    Ok(TaxBreakdown { kind,
                      gross: gross.clone(),
                      tax,
                      net,
                      applied_bps: rate,
                      treasury_account_id: self.treasury_account_id })
  }

  pub fn calculate_sales_tax(&self, gross: &Money) -> Result<TaxBreakdown, TaxError>
  {
    self.compute_breakdown(TaxKind::SalesTax, gross, self.active_rates.sales_tax)
  }

  pub fn calculate_dividend_tax(&self, gross: &Money) -> Result<TaxBreakdown, TaxError>
  {
    self.compute_breakdown(TaxKind::DividendTax, gross, self.active_rates.dividend_tax)
  }

  /// Рассчитать таможенную пошлину с возможностью переопределения ставки договором `Union`
  /// (например, `0 bps` внутри зоны свободной торговли или единая внешняя пошлина таможенного союза).
  pub fn calculate_customs_tariff(&self,
                                  gross: &Money,
                                  union_override_bps: Option<BasisPoints>)
                                  -> Result<TaxBreakdown, TaxError>
  {
    let effective_rate = union_override_bps.unwrap_or(self.active_rates.customs_tariff);
    self.compute_breakdown(TaxKind::CustomsTariff, gross, effective_rate)
  }
}
