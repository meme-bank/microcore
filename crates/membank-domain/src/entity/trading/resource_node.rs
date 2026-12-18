use chrono::{
  DateTime,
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

use crate::value::{
  account_id::AccountId,
  asset::BlueprintId,
  rate::{
    BasisPoints,
    RateError,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ResourceNodeId(pub Uuid);

impl From<Uuid> for ResourceNodeId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<ResourceNodeId> for Uuid
{
  fn from(value: ResourceNodeId) -> Self { value.0 }
}

/// Лицензия на добычу сырья, выданная государством компании или игроку.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionLicense
{
  pub licensee_id: AccountId,
  /// Месячный лимит добычи по данной лицензии.
  pub monthly_quota_limit: Decimal,
  pub extracted_this_month: Decimal,
  /// Рента / НДПИ (доля добытого сырья, автоматически уходящая государству).
  pub royalty_bps: BasisPoints,
  pub expires_at: Option<DateTime<Utc>>,
}

/// Результат операции добычи с автоматическим разделением доли производителя и ренты государства.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionOutcome
{
  pub resource_blueprint_id: BlueprintId,
  pub total_extracted: Decimal,
  pub producer_share: Decimal,
  pub state_royalty_share: Decimal,
  pub jurisdiction_state_id: AccountId,
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ResourceNodeError
{
  #[error("Capacity and extraction amounts must be positive")]
  InvalidAmount,
  #[error("Demographics multiplier must be non-negative")]
  InvalidMultiplier,
  #[error("Account {0} holds no active extraction license for this node")]
  NoActiveLicense(AccountId),
  #[error("Requested extraction {requested} exceeds license remaining quota {remaining}")]
  ExceedsLicenseQuota
  {
    requested: Decimal, remaining: Decimal
  },
  #[error("Requested extraction {requested} exceeds node remaining monthly capacity {remaining}")]
  ExceedsNodeCapacity
  {
    requested: Decimal, remaining: Decimal
  },
  #[error("Rate calculation error: {0}")]
  Rate(#[from] RateError),
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Месторождение базового сырья (`Resource Faucet`), принадлежащее государству
/// и ограниченное месячной квотой добычи (`1 реальный день = 1 игровой месяц`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceNode
{
  pub id: ResourceNodeId,
  pub jurisdiction_state_id: AccountId,
  pub resource_blueprint_id: BlueprintId,
  pub name: String,
  pub base_monthly_capacity: Decimal,
  pub remaining_monthly_capacity: Decimal,
  pub extraction_station_blueprint_id: Option<BlueprintId>,
  pub station_wear_per_unit: i32,
  pub licenses: Vec<ExtractionLicense>,
  pub created_at: DateTime<Utc>,
}

impl ResourceNode
{
  pub fn new(jurisdiction_state_id: AccountId,
             resource_blueprint_id: BlueprintId,
             name: String,
             base_monthly_capacity: Decimal,
             extraction_station_blueprint_id: Option<BlueprintId>,
             station_wear_per_unit: i32)
             -> Result<Self, ResourceNodeError>
  {
    if base_monthly_capacity <= Decimal::ZERO || station_wear_per_unit < 0
    {
      return Err(ResourceNodeError::InvalidAmount);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    Ok(Self { id: ResourceNodeId(uuid_with_utc.0),
              jurisdiction_state_id,
              resource_blueprint_id,
              name,
              base_monthly_capacity,
              remaining_monthly_capacity: base_monthly_capacity,
              extraction_station_blueprint_id,
              station_wear_per_unit,
              licenses: Vec::new(),
              created_at: uuid_with_utc.1 })
  }

  /// Выдать или обновить лицензию на добычу.
  pub fn grant_license(&mut self,
                       licensee_id: AccountId,
                       monthly_quota_limit: Decimal,
                       royalty_bps: BasisPoints,
                       expires_at: Option<DateTime<Utc>>)
                       -> Result<(), ResourceNodeError>
  {
    if monthly_quota_limit <= Decimal::ZERO
    {
      return Err(ResourceNodeError::InvalidAmount);
    }

    if let Some(existing) = self.licenses
                                .iter_mut()
                                .find(|l| l.licensee_id == licensee_id)
    {
      existing.monthly_quota_limit = monthly_quota_limit;
      existing.royalty_bps = royalty_bps;
      existing.expires_at = expires_at;
    }
    else
    {
      self.licenses.push(ExtractionLicense { licensee_id,
                                             monthly_quota_limit,
                                             extracted_this_month: Decimal::ZERO,
                                             royalty_bps,
                                             expires_at });
    }
    Ok(())
  }

  /// Добыть сырьё в пределах месячной квоты месторождения и лицензии.
  /// Само государство-владелец добывает без отдельной лицензии и без удержания ренты.
  pub fn extract(&mut self,
                 actor_id: AccountId,
                 requested: Decimal,
                 now: DateTime<Utc>)
                 -> Result<ExtractionOutcome, ResourceNodeError>
  {
    if requested <= Decimal::ZERO
    {
      return Err(ResourceNodeError::InvalidAmount);
    }
    if requested > self.remaining_monthly_capacity
    {
      return Err(ResourceNodeError::ExceedsNodeCapacity { requested,
                                                          remaining:
                                                            self.remaining_monthly_capacity });
    }

    let royalty_bps = if actor_id == self.jurisdiction_state_id
    {
      BasisPoints::ZERO
    }
    else
    {
      let license = self.licenses
                        .iter_mut()
                        .find(|l| {
                          l.licensee_id == actor_id
                          && !l.expires_at.is_some_and(|exp| now >= exp)
                        })
                        .ok_or(ResourceNodeError::NoActiveLicense(actor_id))?;

      let license_remaining = (license.monthly_quota_limit - license.extracted_this_month)
        .max(Decimal::ZERO);
      if requested > license_remaining
      {
        return Err(ResourceNodeError::ExceedsLicenseQuota { requested,
                                                            remaining: license_remaining });
      }
      license.extracted_this_month += requested;
      license.royalty_bps
    };

    self.remaining_monthly_capacity -= requested;

    let state_royalty_share = royalty_bps.apply_to(requested)?;
    let producer_share = requested - state_royalty_share;

    Ok(ExtractionOutcome { resource_blueprint_id: self.resource_blueprint_id,
                           total_extracted: requested,
                           producer_share,
                           state_royalty_share,
                           jurisdiction_state_id: self.jurisdiction_state_id })
  }

  /// Обновить месячные квоты в тике `00:00 UTC` (с учётом опционального множителя демографии государства).
  pub fn reset_monthly_quota(&mut self,
                             demographics_multiplier: Decimal)
                             -> Result<Decimal, ResourceNodeError>
  {
    if demographics_multiplier < Decimal::ZERO
    {
      return Err(ResourceNodeError::InvalidMultiplier);
    }

    let capacity = self.base_monthly_capacity
                       .checked_mul(demographics_multiplier)
                       .ok_or(ResourceNodeError::Overflow)?;
    self.remaining_monthly_capacity = capacity;
    for license in &mut self.licenses
    {
      license.extracted_this_month = Decimal::ZERO;
    }
    Ok(capacity)
  }
}
