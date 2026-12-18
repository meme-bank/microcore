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

use crate::{
  entity::economic::hold::HoldId,
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      BlueprintId,
      Exchangeable,
      ItemInstanceId,
    },
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ItemCondition
{
  Operational,
  Broken,
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ItemInstanceError
{
  #[error("Maximum health must be positive")]
  InvalidMaxHealth,
  #[error("Wear and repair values cannot be negative")]
  NegativeDelta,
  #[error("Item instance {0:?} is currently locked by hold {1:?}")]
  Locked(ItemInstanceId, HoldId),
  #[error("Hold mismatch on item instance {0:?}")]
  HoldMismatch(ItemInstanceId),
  #[error("Item instance {0:?} is broken and requires repair")]
  Broken(ItemInstanceId),
  #[error("Station blueprint mismatch: expected {expected:?}, got {actual:?}")]
  WrongBlueprint
  {
    expected: BlueprintId,
    actual: BlueprintId,
  },
  #[error("Insufficient station durability: current {current}, required {required}")]
  InsufficientDurability
  {
    current: i32, required: i32
  },
}

/// Уникальный или изнашиваемый экземпляр предмета (`NonFungible`), например конкретный станок
/// `CraftStation` с текущей прочностью, создателем и возможной блокировкой в `Hold`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemInstance
{
  pub id: ItemInstanceId,
  pub blueprint_id: BlueprintId,
  pub owner_id: AccountId,
  pub creator_id: AccountId,
  pub current_health: i32,
  pub max_health: i32,
  pub hold_id: Option<HoldId>,
  pub serial_number: Option<String>,
  pub created_at: DateTime<Utc>,
}

impl ItemInstance
{
  pub fn new(blueprint_id: BlueprintId,
             owner_id: AccountId,
             creator_id: AccountId,
             max_health: i32,
             serial_number: Option<String>)
             -> Result<Self, ItemInstanceError>
  {
    if max_health <= 0
    {
      return Err(ItemInstanceError::InvalidMaxHealth);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    Ok(Self { id: ItemInstanceId(uuid_with_utc.0),
              blueprint_id,
              owner_id,
              creator_id,
              current_health: max_health,
              max_health,
              hold_id: None,
              serial_number,
              created_at: uuid_with_utc.1 })
  }

  pub fn is_locked(&self) -> bool { self.hold_id.is_some() }

  pub fn is_broken(&self) -> bool { self.current_health <= 0 }

  pub fn condition(&self) -> ItemCondition
  {
    if self.is_broken()
    {
      ItemCondition::Broken
    }
    else
    {
      ItemCondition::Operational
    }
  }

  /// Заблокировать экземпляр (в крафте, залоге, бартере или аукционе).
  pub fn lock(&mut self, hold_id: HoldId) -> Result<(), ItemInstanceError>
  {
    if let Some(existing) = self.hold_id
    {
      return Err(ItemInstanceError::Locked(self.id, existing));
    }
    self.hold_id = Some(hold_id);
    Ok(())
  }

  /// Снять блокировку, проверив соответствие `HoldId`.
  pub fn unlock(&mut self, expected_hold_id: HoldId) -> Result<(), ItemInstanceError>
  {
    if self.hold_id != Some(expected_hold_id)
    {
      return Err(ItemInstanceError::HoldMismatch(self.id));
    }
    self.hold_id = None;
    Ok(())
  }

  /// Проверить пригодность станции для запуска крафта с суммарным износом `required_wear`.
  pub fn ensure_can_craft(&self,
                          expected_blueprint: BlueprintId,
                          required_wear: i32)
                          -> Result<(), ItemInstanceError>
  {
    if required_wear < 0
    {
      return Err(ItemInstanceError::NegativeDelta);
    }
    if self.blueprint_id != expected_blueprint
    {
      return Err(ItemInstanceError::WrongBlueprint { expected: expected_blueprint,
                                                     actual: self.blueprint_id });
    }
    if let Some(hold_id) = self.hold_id
    {
      return Err(ItemInstanceError::Locked(self.id, hold_id));
    }
    if self.is_broken()
    {
      return Err(ItemInstanceError::Broken(self.id));
    }
    if self.current_health < required_wear
    {
      return Err(ItemInstanceError::InsufficientDurability { current: self.current_health,
                                                             required: required_wear });
    }
    Ok(())
  }

  /// Нанести износ после выполнения крафта/добычи.
  pub fn apply_wear(&mut self, wear: i32) -> Result<ItemCondition, ItemInstanceError>
  {
    if wear < 0
    {
      return Err(ItemInstanceError::NegativeDelta);
    }
    self.current_health = (self.current_health - wear).max(0);
    Ok(self.condition())
  }

  /// Отремонтировать экземпляр (опционально с «усталостью металла» `max_health_decay`).
  pub fn repair(&mut self,
                restore_amount: i32,
                max_health_decay: i32)
                -> Result<(), ItemInstanceError>
  {
    if let Some(hold_id) = self.hold_id
    {
      return Err(ItemInstanceError::Locked(self.id, hold_id));
    }
    if restore_amount < 0 || max_health_decay < 0
    {
      return Err(ItemInstanceError::NegativeDelta);
    }

    self.max_health = (self.max_health - max_health_decay).max(1);
    self.current_health = (self.current_health + restore_amount).min(self.max_health);
    Ok(())
  }

  /// Передать свободный экземпляр новому владельцу.
  pub fn transfer_ownership(&mut self, new_owner: AccountId) -> Result<(), ItemInstanceError>
  {
    if let Some(hold_id) = self.hold_id
    {
      return Err(ItemInstanceError::Locked(self.id, hold_id));
    }
    self.owner_id = new_owner;
    Ok(())
  }

  /// Передать ранее заблокированный экземпляр при исполнении эскроу/ликвидации залога.
  pub fn capture_from_hold(&mut self,
                           expected_hold_id: HoldId,
                           new_owner: AccountId)
                           -> Result<(), ItemInstanceError>
  {
    self.unlock(expected_hold_id)?;
    self.owner_id = new_owner;
    Ok(())
  }
}

impl Exchangeable for ItemInstance
{
  fn asset_id(&self) -> AssetId { AssetId::ItemInstance(self.id) }

  fn is_fungible(&self) -> bool { false }

  fn is_divisible(&self) -> bool { false }
}
