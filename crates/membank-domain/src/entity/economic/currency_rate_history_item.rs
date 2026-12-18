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
use uuid::Uuid;

use crate::value::currency_code::CurrencyCode;

/// Снимок курса валюты к Левро (`MLC`) в момент времени.
/// Хранит как официальный индикативный курс, так и фундаментальный курс (обеспечение резервами)
/// для графиков `R_official` vs `R_fund`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyRateHistoryItem
{
  pub id: Uuid,
  pub currency_id: CurrencyCode,
  pub exchange_rate_to_leuro: Decimal,
  pub fundamental_rate_to_leuro: Option<Decimal>,
  pub timestamp: DateTime<Utc>,
}

impl CurrencyRateHistoryItem
{
  pub fn new(currency_id: CurrencyCode, exchange_rate_to_leuro: Decimal) -> Self
  {
    Self::with_fundamental(currency_id, exchange_rate_to_leuro, None)
  }

  pub fn with_fundamental(currency_id: CurrencyCode,
                          exchange_rate_to_leuro: Decimal,
                          fundamental_rate_to_leuro: Option<Decimal>)
                          -> Self
  {
    let uuid_with_utc = uuid_v7_with_utc_gen();

    Self { id: uuid_with_utc.0,
           currency_id,
           exchange_rate_to_leuro,
           fundamental_rate_to_leuro,
           timestamp: uuid_with_utc.1 }
  }
}
