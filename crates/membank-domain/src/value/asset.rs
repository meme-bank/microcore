use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::value::{
  currency_code::CurrencyCode,
  money::Money,
  quantity::QuantityType,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BlueprintId(pub Uuid);

impl From<Uuid> for BlueprintId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<BlueprintId> for Uuid
{
  fn from(value: BlueprintId) -> Self { value.0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ItemInstanceId(pub Uuid);

impl From<Uuid> for ItemInstanceId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<ItemInstanceId> for Uuid
{
  fn from(value: ItemInstanceId) -> Self { value.0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SecurityId(pub Uuid);

impl From<Uuid> for SecurityId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<SecurityId> for Uuid
{
  fn from(value: SecurityId) -> Self { value.0 }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum AssetError
{
  #[error("Asset lot amount must be positive")]
  NonPositiveAmount,
  #[error("Asset kind {asset:?} is incompatible with amount {amount:?}")]
  IncompatibleAmount
  {
    asset: AssetId, amount: AssetAmount
  },
  #[error("Asset mismatch: expected {expected:?}, got {actual:?}")]
  AssetMismatch
  {
    expected: AssetId, actual: AssetId
  },
  #[error("Asset {0:?} is non-fungible and cannot be used in fungible pools or order books")]
  NotFungible(AssetId),
}

/// Уникальный идентификатор любого обмениваемого актива в экономике.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AssetId
{
  /// Валюта (`MLC`, `KEK`, и т.д.) — взаимозаменяема и делима.
  Currency(CurrencyCode),
  /// Взаимозаменяемый предмет/сырьё по чертежу (без индивидуального состояния/износа).
  Blueprint(BlueprintId),
  /// Уникальный или изнашиваемый экземпляр (например, конкретный станок `CraftStation`).
  ItemInstance(ItemInstanceId),
  /// Ценная бумага конкретного выпуска (акция или облигация) — взаимозаменяема, неделима.
  Security(SecurityId),
}

/// Количество передаваемого актива, строго типизированное под его класс.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssetAmount
{
  Currency(Decimal),
  Quantity(QuantityType),
  Shares(u64),
  Unique,
}

impl AssetAmount
{
  pub fn is_positive(self) -> bool
  {
    match self
    {
      Self::Currency(v) => v > Decimal::ZERO,
      Self::Quantity(q) => q.is_positive(),
      Self::Shares(n) => n > 0,
      Self::Unique => true,
    }
  }
}

/// Валидированный лот актива для обмена, эскроу (`Hold`), залога и двойной бухгалтерии.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetLot
{
  pub asset: AssetId,
  pub amount: AssetAmount,
}

impl AssetLot
{
  pub fn new(asset: AssetId, amount: AssetAmount) -> Result<Self, AssetError>
  {
    let compatible = matches!((&asset, &amount),
                              (AssetId::Currency(_), AssetAmount::Currency(_))
                              | (AssetId::Blueprint(_), AssetAmount::Quantity(_))
                              | (AssetId::ItemInstance(_), AssetAmount::Unique)
                              | (AssetId::Security(_), AssetAmount::Shares(_)));

    if !compatible
    {
      return Err(AssetError::IncompatibleAmount { asset, amount });
    }

    if !amount.is_positive()
    {
      return Err(AssetError::NonPositiveAmount);
    }

    Ok(Self { asset, amount })
  }

  pub fn money(money: Money) -> Result<Self, AssetError>
  {
    Self::new(AssetId::Currency(money.currency_code),
              AssetAmount::Currency(money.amount))
  }

  pub fn blueprint(id: BlueprintId, quantity: QuantityType) -> Result<Self, AssetError>
  {
    Self::new(AssetId::Blueprint(id), AssetAmount::Quantity(quantity))
  }

  pub fn item_instance(id: ItemInstanceId) -> Self
  {
    Self { asset: AssetId::ItemInstance(id),
           amount: AssetAmount::Unique }
  }

  pub fn security(id: SecurityId, shares: u64) -> Result<Self, AssetError>
  {
    Self::new(AssetId::Security(id), AssetAmount::Shares(shares))
  }

  pub fn is_fungible(&self) -> bool { self.asset.is_fungible() }

  pub fn ensure_fungible(&self) -> Result<(), AssetError>
  {
    if !self.is_fungible()
    {
      return Err(AssetError::NotFungible(self.asset.clone()));
    }
    Ok(())
  }
}

/// Контракт актива, который может участвовать в обмене, эскроу, оплате и залогах.
pub trait Exchangeable
{
  fn asset_id(&self) -> AssetId;

  /// Может ли актив торговаться в стакане (`OrderBook`), AMM-пулах и храниться в `ReserveVault`.
  fn is_fungible(&self) -> bool;

  /// Допускает ли актив дробные доли.
  fn is_divisible(&self) -> bool;

  /// Проверить, что передаваемый лот соответствует данному активу и имеет корректный объём.
  fn validate_lot(&self, lot: &AssetLot) -> Result<(), AssetError>
  {
    let expected = self.asset_id();
    if lot.asset != expected
    {
      return Err(AssetError::AssetMismatch { expected,
                                             actual: lot.asset.clone() });
    }
    AssetLot::new(lot.asset.clone(), lot.amount)?;
    Ok(())
  }
}

impl Exchangeable for AssetId
{
  fn asset_id(&self) -> AssetId { self.clone() }

  fn is_fungible(&self) -> bool
  {
    matches!(self,
             AssetId::Currency(_) | AssetId::Blueprint(_) | AssetId::Security(_))
  }

  fn is_divisible(&self) -> bool { matches!(self, AssetId::Currency(_) | AssetId::Blueprint(_)) }
}
