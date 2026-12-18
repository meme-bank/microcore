use chrono::{
  DateTime,
  Utc,
};
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};

use crate::{
  entity::exchange::order_book::MarketPair,
  value::{
    account_id::AccountId,
    asset::AssetId,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CandleInterval
{
  Hour1,
  /// `1 реальный день = 1 игровой месяц`.
  Day1,
}

/// Предагрегированная биржевая/валютная свеча (`OHLCV` + `fundamental_rate`)
/// для мгновенной отрисовки графиков (`lightweight-charts`) из PostgreSQL / TimescaleDB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketCandle
{
  pub pair: MarketPair,
  pub interval: CandleInterval,
  pub bucket_start: DateTime<Utc>,
  pub open: Decimal,
  pub high: Decimal,
  pub low: Decimal,
  pub close: Decimal,
  pub volume_base: Decimal,
  pub volume_quote: Decimal,
  /// Фундаментальный (резервный) курс `R_fund` для наложения второй линией на график валюты.
  pub fundamental_rate: Option<Decimal>,
}

impl MarketCandle
{
  pub fn new(pair: MarketPair,
             interval: CandleInterval,
             bucket_start: DateTime<Utc>,
             first_price: Decimal,
             volume_base: Decimal,
             volume_quote: Decimal,
             fundamental_rate: Option<Decimal>)
             -> Self
  {
    Self { pair,
           interval,
           bucket_start,
           open: first_price,
           high: first_price,
           low: first_price,
           close: first_price,
           volume_base,
           volume_quote,
           fundamental_rate }
  }

  /// Инкрементально обновить свечу новой сделкой/тиком (эквивалент `INSERT ... ON CONFLICT DO UPDATE`).
  pub fn apply_tick(&mut self,
                    price: Decimal,
                    volume_base: Decimal,
                    volume_quote: Decimal,
                    fundamental_rate: Option<Decimal>)
  {
    if price > self.high
    {
      self.high = price;
    }
    if price < self.low
    {
      self.low = price;
    }
    self.close = price;
    self.volume_base += volume_base;
    self.volume_quote += volume_quote;
    if fundamental_rate.is_some()
    {
      self.fundamental_rate = fundamental_rate;
    }
  }
}

/// Суточный срез капитала (`Net Worth` в `MLC`) для графика портфеля и рейтингов на главной.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountNetWorthSnapshot
{
  pub account_id: AccountId,
  pub game_month_id: u64,
  pub wallets_mlc: Decimal,
  pub deposits_mlc: Decimal,
  pub securities_mlc: Decimal,
  pub inventory_mlc: Decimal,
  pub debts_mlc: Decimal,
  pub recorded_at: DateTime<Utc>,
}

impl AccountNetWorthSnapshot
{
  /// Чистый капитал субъекта (`активы - долги`).
  pub fn net_worth_mlc(&self) -> Decimal
  {
    self.wallets_mlc + self.deposits_mlc + self.securities_mlc + self.inventory_mlc - self.debts_mlc
  }
}

/// Суточная сводка актива для полосы тикеров, спарклайнов и топа роста/падения на главной странице.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetDailyStat
{
  pub asset: AssetId,
  pub price_mlc: Decimal,
  /// Изменение цены за последние 24 часа (`1 игровой месяц`) в базисных пунктах (может быть отрицательным).
  pub change_24h_bps: i32,
  pub volume_24h_mlc: Decimal,
  pub trade_count_24h: u64,
  /// 12–24 последних точек `close` для мгновенной отрисовки SVG-спарклайна.
  pub sparkline_points: Vec<Decimal>,
}
