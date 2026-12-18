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
use uuid::Uuid;

use crate::{
  entity::economic::currency_rate_history_item::CurrencyRateHistoryItem,
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      Exchangeable,
    },
    currency_code::CurrencyCode,
  },
};

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum CurrencyError
{
  #[error("Invalid currency code: {0}")]
  InvalidCode(String),
  #[error("Exchange rate must be positive")]
  InvalidExchangeRate,
  #[error("Operation amount must be positive")]
  InvalidAmount,
  #[error("Cannot burn {requested} units of currency. Total supply: {supply}")]
  InsufficientSupplyForBurn
  {
    requested: Decimal, supply: Decimal
  },
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Валюта, которая может быть использована в системе.
/// Каждая валюта имеет код (например, `MLC`, `TEH`, `KEK`), название, эмитента
/// (государство, союз или лицензированную организацию), иконку и обменный курс к Левро (`MLC`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Currency
{
  pub code: CurrencyCode,
  pub issuer_id: AccountId,
  pub name: String,
  pub exchange_rate_to_leuro: Decimal,
  pub total_supply: Decimal,
  pub monochrome_icon_id: Option<Uuid>,
  pub created_at: DateTime<Utc>,
  pub last_rate_update: DateTime<Utc>,
  pub legal_tender_ids: Vec<AccountId>,
}

impl Currency
{
  /// Создать новую валюту. Обменный курс должен быть положительным числом.
  pub fn new(code: CurrencyCode,
             name: String,
             exchange_rate_to_leuro: Decimal,
             issuer_id: AccountId,
             symbol_icon_id: Option<Uuid>)
             -> Result<Self, CurrencyError>
  {
    if exchange_rate_to_leuro <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidExchangeRate);
    }

    let now = Utc::now();

    Ok(Self { code,
              name,
              exchange_rate_to_leuro,
              issuer_id,
              monochrome_icon_id: symbol_icon_id,
              created_at: now,
              last_rate_update: now,
              total_supply: Decimal::ZERO,
              legal_tender_ids: Vec::new() })
  }

  /// Добавить государство, где эта валюта является законным платёжным средством.
  pub fn add_legal_tender(&mut self, legal_tender_id: AccountId)
  {
    if !self.legal_tender_ids.contains(&legal_tender_id)
    {
      self.legal_tender_ids.push(legal_tender_id);
    }
  }

  /// Удалить государство из списка юрисдикций законного платёжного средства.
  pub fn remove_legal_tender(&mut self, legal_tender_id: AccountId)
  {
    self.legal_tender_ids.retain(|&id| id != legal_tender_id);
  }

  /// Изменить эмитента валюты.
  pub fn change_issuer(&mut self, new_issuer_id: AccountId) { self.issuer_id = new_issuer_id; }

  /// Изменить название валюты.
  pub fn change_name(&mut self, new_name: String) { self.name = new_name; }

  /// Изменить иконку валюты. Если `new_icon_id = None`, иконка будет удалена.
  pub fn change_icon(&mut self, new_icon_id: Option<Uuid>)
  {
    self.monochrome_icon_id = new_icon_id;
  }

  /// Обновить обменный курс к Левро. Должен быть положительным числом.
  pub fn update_exchange_rate(&mut self,
                              new_rate: Decimal)
                              -> Result<CurrencyRateHistoryItem, CurrencyError>
  {
    if new_rate <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidExchangeRate);
    }
    self.exchange_rate_to_leuro = new_rate;
    self.last_rate_update = Utc::now();
    Ok(CurrencyRateHistoryItem::new(self.code.clone(), new_rate))
  }

  /// Эмитировать новую валюту, увеличивая общий объём предложения. Должно быть положительным числом.
  pub fn mint(&mut self, amount: Decimal) -> Result<(), CurrencyError>
  {
    if amount <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidAmount);
    }
    self.total_supply = self.total_supply
                            .checked_add(amount)
                            .ok_or(CurrencyError::Overflow)?;
    Ok(())
  }

  /// Сжечь валюту, уменьшая общий объём предложения. Должно быть положительным числом.
  pub fn burn(&mut self, amount: Decimal) -> Result<(), CurrencyError>
  {
    if amount <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidAmount);
    }
    if amount > self.total_supply
    {
      return Err(CurrencyError::InsufficientSupplyForBurn { requested: amount,
                                                            supply: self.total_supply });
    }
    self.total_supply -= amount;
    Ok(())
  }
}

impl Exchangeable for Currency
{
  fn asset_id(&self) -> AssetId { AssetId::Currency(self.code.clone()) }

  fn is_fungible(&self) -> bool { true }

  fn is_divisible(&self) -> bool { true }
}
