use chrono::{
  DateTime,
  Utc,
};
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};

use crate::value::account_id::AccountId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingValue
{
  Boolean(bool),
  String(String),
  Integer(i64),
  Decimal(Decimal),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting
{
  pub key: String,
  pub display_name: String,
  pub value: SettingValue,

  pub created_at: DateTime<Utc>,
  pub changed_at: DateTime<Utc>,
  pub changed_by_id: Option<AccountId>,
}

impl Setting
{
  /// Создать новую настройку. Ключ должен быть уникальным.
  pub fn new(key: String,
             value: SettingValue,
             display_name: Option<String>,
             changed_by_id: Option<AccountId>)
             -> Self
  {
    let now = Utc::now();
    Self { key: key.clone(),
           display_name: display_name.unwrap_or(key),
           value,
           created_at: now,
           changed_at: now,
           changed_by_id }
  }

  /// Обновить значение настройки. Если новое значение такое же, ничего не происходит.
  pub fn set_value(&mut self, new_value: SettingValue, changer_id: Option<AccountId>)
  {
    if self.value == new_value
    {
      return;
    }
    self.value = new_value;
    self.changed_by_id = changer_id;
    self.changed_at = Utc::now();
  }
}
