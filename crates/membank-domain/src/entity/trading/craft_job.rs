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

use crate::{
  entity::{
    economic::hold::HoldId,
    trading::{
      blueprint_item::{
        BlueprintError,
        BlueprintItem,
      },
      item_instance::{
        ItemCondition,
        ItemInstance,
        ItemInstanceError,
      },
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      BlueprintId,
      ItemInstanceId,
    },
    money::Money,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CraftJobId(pub Uuid);

impl From<Uuid> for CraftJobId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<CraftJobId> for Uuid
{
  fn from(value: CraftJobId) -> Self { value.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CraftJobStatus
{
  InProgress,
  Completed
  {
    completed_at: DateTime<Utc>,
  },
  Cancelled
  {
    cancelled_at: DateTime<Utc>,
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum CraftJobError
{
  #[error("Blueprint error: {0}")]
  Blueprint(#[from] BlueprintError),
  #[error("Station error: {0}")]
  Station(#[from] ItemInstanceError),
  #[error("Crafting station of blueprint {0:?} is required for this recipe")]
  StationRequired(BlueprintId),
  #[error("Station hold_id must be provided when locking a crafting station")]
  MissingStationHoldId,
  #[error("Provided station {actual:?} does not match craft job station {expected:?}")]
  StationMismatch
  {
    expected: ItemInstanceId,
    actual: ItemInstanceId,
  },
  #[error("Craft job {0:?} is not in progress")]
  NotInProgress(CraftJobId),
  #[error("Craft job {id:?} is not ready yet; completes at {completes_at}")]
  NotReadyYet
  {
    id: CraftJobId,
    completes_at: DateTime<Utc>,
  },
  #[error("Only producer {producer} can cancel this craft job")]
  NotProducer
  {
    producer: AccountId
  },
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Асинхронная задача пакетного крафта (`CraftJob`).
/// Поддерживает как фоновое завершение воркером, так и мгновенный `Lazy Claim` игроком при `now >= completes_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CraftJob
{
  pub id: CraftJobId,
  pub producer_id: AccountId,
  pub blueprint_id: BlueprintId,
  pub batch_count: u32,
  pub station_instance_id: Option<ItemInstanceId>,
  pub station_hold_id: Option<HoldId>,
  pub total_station_wear: i32,
  pub royalty_due: Option<(AccountId, Money)>,
  pub started_at: DateTime<Utc>,
  pub completes_at: DateTime<Utc>,
  pub status: CraftJobStatus,
}

impl CraftJob
{
  /// Запустить пакетный крафт: проверяет права/роялти по `Copyright`, пригодность и прочность станка,
  /// блокирует станок через `Hold` и вычисляет `completes_at`.
  pub fn start(producer_id: AccountId,
               blueprint: &BlueprintItem,
               batch_count: u32,
               station: Option<&mut ItemInstance>,
               station_hold_id: Option<HoldId>,
               now: DateTime<Utc>)
               -> Result<Self, CraftJobError>
  {
    let craft_info = blueprint.craft_info
                              .as_ref()
                              .ok_or(BlueprintError::NoRecipe)?;
    let royalty_due = blueprint.craft_royalty_due(producer_id, batch_count, now)?;

    let batch_i32 = i32::try_from(batch_count).map_err(|_| CraftJobError::Overflow)?;
    let total_station_wear = craft_info.station_wear
                                       .checked_mul(batch_i32)
                                       .ok_or(CraftJobError::Overflow)?;
    let total_seconds = i64::from(craft_info.crafting_time).checked_mul(i64::from(batch_count))
                                                           .ok_or(CraftJobError::Overflow)?;

    let (station_instance_id, locked_hold_id) = match craft_info.crafting_station_id
    {
      Some(required_bp) =>
      {
        let st = station.ok_or(CraftJobError::StationRequired(required_bp))?;
        let hold_id = station_hold_id.ok_or(CraftJobError::MissingStationHoldId)?;
        st.ensure_can_craft(required_bp, total_station_wear)?;
        st.lock(hold_id)?;
        (Some(st.id), Some(hold_id))
      }
      None => (None, None),
    };

    let uuid = uuid_v7_with_utc_gen().0;
    let completes_at = now + Duration::seconds(total_seconds);

    Ok(Self { id: CraftJobId(uuid),
              producer_id,
              blueprint_id: blueprint.id,
              batch_count,
              station_instance_id,
              station_hold_id: locked_hold_id,
              total_station_wear,
              royalty_due,
              started_at: now,
              completes_at,
              status: CraftJobStatus::InProgress })
  }

  pub fn is_ready(&self, now: DateTime<Utc>) -> bool
  {
    matches!(self.status, CraftJobStatus::InProgress) && now >= self.completes_at
  }

  /// Завершить крафт (`Background Sweeper` или `Lazy Claim`): разблокирует станцию и наносит износ.
  pub fn complete(&mut self,
                  station: Option<&mut ItemInstance>,
                  now: DateTime<Utc>)
                  -> Result<Option<ItemCondition>, CraftJobError>
  {
    if !matches!(self.status, CraftJobStatus::InProgress)
    {
      return Err(CraftJobError::NotInProgress(self.id));
    }
    if now < self.completes_at
    {
      return Err(CraftJobError::NotReadyYet { id: self.id,
                                              completes_at: self.completes_at });
    }

    let station_condition = match (self.station_instance_id, self.station_hold_id)
    {
      (Some(expected_id), Some(hold_id)) =>
      {
        let st = station.ok_or(CraftJobError::StationMismatch { expected: expected_id,
                                                                actual:
                                                                  ItemInstanceId(Uuid::nil()) })?;
        if st.id != expected_id
        {
          return Err(CraftJobError::StationMismatch { expected: expected_id,
                                                      actual: st.id });
        }
        st.unlock(hold_id)?;
        Some(st.apply_wear(self.total_station_wear)?)
      }
      _ => None,
    };

    self.status = CraftJobStatus::Completed { completed_at: now };
    Ok(station_condition)
  }

  /// Отменить незавершённый крафт: освобождает станцию без нанесения износа.
  pub fn cancel(&mut self,
                actor_id: AccountId,
                station: Option<&mut ItemInstance>,
                now: DateTime<Utc>)
                -> Result<(), CraftJobError>
  {
    if actor_id != self.producer_id
    {
      return Err(CraftJobError::NotProducer { producer: self.producer_id });
    }
    if !matches!(self.status, CraftJobStatus::InProgress)
    {
      return Err(CraftJobError::NotInProgress(self.id));
    }

    if let (Some(expected_id), Some(hold_id)) = (self.station_instance_id, self.station_hold_id)
    {
      let st = station.ok_or(CraftJobError::StationMismatch { expected: expected_id,
                                                              actual:
                                                                ItemInstanceId(Uuid::nil()) })?;
      if st.id != expected_id
      {
        return Err(CraftJobError::StationMismatch { expected: expected_id,
                                                    actual: st.id });
      }
      st.unlock(hold_id)?;
    }

    self.status = CraftJobStatus::Cancelled { cancelled_at: now };
    Ok(())
  }
}
