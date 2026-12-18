use chrono::{
  DateTime,
  Utc,
};
use serde::{
  Deserialize,
  Serialize,
};

use crate::value::{
  account_id::AccountId,
  asset::BlueprintId,
  quantity::{
    QuantityType,
    QuantityTypeError,
  },
};

/// Складская позиция взаимозаменяемого товара (`Fungible`) с разделением на доступное и замороженное количество.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryItem
{
  pub blueprint_id: BlueprintId,
  pub owner_id: AccountId,
  pub available: QuantityType,
  pub held: QuantityType,
  pub owned_since: DateTime<Utc>,
}

impl InventoryItem
{
  pub fn new(blueprint_id: BlueprintId,
             owner_id: AccountId,
             initial_quantity: QuantityType)
             -> Result<Self, QuantityTypeError>
  {
    if !initial_quantity.is_non_negative()
    {
      return Err(QuantityTypeError::InvalidDelta);
    }

    Ok(Self { blueprint_id,
              owner_id,
              available: initial_quantity,
              held: initial_quantity.zero_like(),
              owned_since: Utc::now() })
  }

  /// Пополнить доступный остаток.
  pub fn add(&mut self, delta: QuantityType) -> Result<(), QuantityTypeError>
  {
    self.available = self.available.try_add(delta)?;
    Ok(())
  }

  /// Списать с доступного остатка.
  pub fn consume(&mut self, delta: QuantityType) -> Result<(), QuantityTypeError>
  {
    self.available = self.available.try_sub(delta)?;
    Ok(())
  }

  /// Заморозить часть остатка в эскроу (`available -> held`).
  pub fn hold(&mut self, delta: QuantityType) -> Result<(), QuantityTypeError>
  {
    let new_available = self.available.try_sub(delta)?;
    let new_held = self.held.try_add(delta)?;
    self.available = new_available;
    self.held = new_held;
    Ok(())
  }

  /// Вернуть замороженный остаток в доступный (`held -> available`).
  pub fn release_hold(&mut self, delta: QuantityType) -> Result<(), QuantityTypeError>
  {
    let new_held = self.held.try_sub(delta)?;
    let new_available = self.available.try_add(delta)?;
    self.held = new_held;
    self.available = new_available;
    Ok(())
  }

  /// Окончательно списать ранее замороженный остаток (`held -> out`).
  pub fn capture_hold(&mut self, delta: QuantityType) -> Result<(), QuantityTypeError>
  {
    self.held = self.held.try_sub(delta)?;
    Ok(())
  }
}
