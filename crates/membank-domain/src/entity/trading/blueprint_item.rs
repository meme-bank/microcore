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

pub use crate::value::asset::BlueprintId;
use crate::{
  entity::core::photo::PhotoId,
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      Exchangeable,
    },
    quantity::QuantityType,
  },
};

// АВТОРСКОЕ ПРАВО

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copyright
{
  pub owner_id: AccountId,
  pub authorized_accounts: Vec<AccountId>,
  pub registered_at: DateTime<Utc>,
  pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlueprintRegulation
{
  OpenRecipe,
  Copyrighted(Copyright),
}

// КРАФТИНГ

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CraftStation
{
  pub max_health: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ingredient
{
  pub blueprint_id: BlueprintId,
  pub amount: QuantityType,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CraftInfo
{
  pub crafting_station_id: Option<BlueprintId>,
  pub station_wear: i32,
  pub crafting_time: i32,
  pub recipe: Vec<Ingredient>,
}

// ПРЕДМЕТ

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum BlueprintError
{
  #[error("Только владелец авторских прав ({owner}) может выдать доступ")]
  NotAnOwner
  {
    owner: AccountId
  },
  #[error("Рецепт является открытым, управление авторскими правами недоступно")]
  RecipeIsOpen,
  #[error("Предмет не содержит рецепта для крафта")]
  NoRecipe,
  #[error("Предмет не может требовать самого себя в качестве ингредиента")]
  SelfReferencingIngredient,
}

/// Сущность, представляющая чертёж/тип предмета, который может быть добыт, скрафчен или обменян.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueprintItem
{
  pub id: BlueprintId,
  pub name: String,
  pub description: String,
  pub photo_id: PhotoId,
  pub created_at: DateTime<Utc>,
  pub base_measured: QuantityType,
  pub regulation: BlueprintRegulation,
  pub station_properties: Option<CraftStation>,
  pub craft_info: Option<CraftInfo>,
  pub rarity: u8,
}

impl BlueprintItem
{
  /// Создать новый предмет. По умолчанию рецепт открытый, без крафта и без свойств станции.
  pub fn new(name: String,
             description: String,
             photo_id: PhotoId,
             base_measured: QuantityType)
             -> Self
  {
    let uuid_with_utc = uuid_v7_with_utc_gen();

    Self { id: BlueprintId(uuid_with_utc.0),
           name,
           description,
           photo_id,
           created_at: uuid_with_utc.1,
           base_measured,
           regulation: BlueprintRegulation::OpenRecipe,
           station_properties: None,
           craft_info: None,
           rarity: 0 }
  }

  /// Проверить, может ли субъект использовать этот рецепт с учётом срока действия патента.
  pub fn is_usable_by(&self, account_id: AccountId, now: DateTime<Utc>) -> bool
  {
    match &self.regulation
    {
      BlueprintRegulation::OpenRecipe => true,
      BlueprintRegulation::Copyrighted(copyright) =>
      {
        if copyright.expires_at.is_some_and(|exp| now >= exp)
        {
          return true;
        }
        copyright.owner_id == account_id || copyright.authorized_accounts.contains(&account_id)
      }
    }
  }

  /// Выдать право использовать рецепт другому субъекту.
  pub fn grant_copyright(&mut self,
                         manager_id: AccountId,
                         target_account_id: AccountId)
                         -> Result<(), BlueprintError>
  {
    match &mut self.regulation
    {
      BlueprintRegulation::OpenRecipe => Err(BlueprintError::RecipeIsOpen),
      BlueprintRegulation::Copyrighted(copyright) =>
      {
        if copyright.owner_id != manager_id
        {
          return Err(BlueprintError::NotAnOwner { owner: copyright.owner_id });
        }
        if !copyright.authorized_accounts.contains(&target_account_id)
        {
          copyright.authorized_accounts.push(target_account_id);
        }
        Ok(())
      }
    }
  }

  /// Добавить или обновить ингредиент в рецепте.
  pub fn add_ingredient(&mut self,
                        ingredient_id: BlueprintId,
                        amount: QuantityType)
                        -> Result<(), BlueprintError>
  {
    if self.id == ingredient_id
    {
      return Err(BlueprintError::SelfReferencingIngredient);
    }

    if self.craft_info.is_none()
    {
      self.craft_info = Some(CraftInfo { crafting_station_id: None,
                                         station_wear: 0,
                                         crafting_time: 10,
                                         recipe: Vec::new() });
    }

    if let Some(info) = &mut self.craft_info
    {
      if let Some(existing) = info.recipe
                                  .iter_mut()
                                  .find(|i| i.blueprint_id == ingredient_id)
      {
        existing.amount = amount;
      }
      else
      {
        info.recipe.push(Ingredient { blueprint_id: ingredient_id,
                                      amount });
      }
    }

    Ok(())
  }
}

impl Exchangeable for BlueprintItem
{
  fn asset_id(&self) -> AssetId { AssetId::Blueprint(self.id) }

  /// Станции с прочностью (`station_properties: Some`) являются уникальными экземплярами (`NonFungible`).
  fn is_fungible(&self) -> bool { self.station_properties.is_none() }

  fn is_divisible(&self) -> bool
  {
    matches!(self.base_measured,
             QuantityType::Weight(_) | QuantityType::Volume(_))
  }
}
