use std::cmp::Ordering;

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
  asset::{
    AssetId,
    Exchangeable,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OrderId(pub Uuid);

impl From<Uuid> for OrderId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<OrderId> for Uuid
{
  fn from(value: OrderId) -> Self { value.0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OrderSide
{
  /// Купить `base` за `quote`.
  Buy,
  /// Продать `base` за `quote`.
  Sell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderType
{
  Limit
  {
    /// Цена 1 единицы `base` в единицах `quote`.
    price: Decimal,
  },
  Market,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OrderStatus
{
  Open,
  PartiallyFilled,
  Filled,
  Cancelled,
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum OrderBookError
{
  #[error("Market pair assets must both be fungible")]
  NonFungibleAsset,
  #[error("Market pair base and quote assets must be distinct")]
  IdenticalAssets,
  #[error("Order quantity must be positive")]
  InvalidQuantity,
  #[error("Limit price must be positive")]
  InvalidPrice,
  #[error("Order pair does not match order book pair")]
  PairMismatch,
  #[error("Order {0:?} not found in book")]
  OrderNotFound(OrderId),
  #[error("Only order owner {owner} can cancel order")]
  NotOrderOwner
  {
    owner: AccountId
  },
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Торговая пара двух взаимозаменяемых активов (`Base / Quote`, например `KEK/MLC`, `IRON/MLC`, `GAZMEM/MLC`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MarketPair
{
  pub base: AssetId,
  pub quote: AssetId,
}

impl MarketPair
{
  pub fn new(base: AssetId, quote: AssetId) -> Result<Self, OrderBookError>
  {
    if !base.is_fungible() || !quote.is_fungible()
    {
      return Err(OrderBookError::NonFungibleAsset);
    }
    if base == quote
    {
      return Err(OrderBookError::IdenticalAssets);
    }
    Ok(Self { base, quote })
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order
{
  pub id: OrderId,
  pub owner_id: AccountId,
  pub pair: MarketPair,
  pub side: OrderSide,
  pub order_type: OrderType,
  pub original_quantity: Decimal,
  pub remaining_quantity: Decimal,
  pub status: OrderStatus,
  pub created_at: DateTime<Utc>,
}

impl Order
{
  pub fn new_limit(owner_id: AccountId,
                   pair: MarketPair,
                   side: OrderSide,
                   price: Decimal,
                   quantity: Decimal)
                   -> Result<Self, OrderBookError>
  {
    if price <= Decimal::ZERO
    {
      return Err(OrderBookError::InvalidPrice);
    }
    if quantity <= Decimal::ZERO
    {
      return Err(OrderBookError::InvalidQuantity);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    Ok(Self { id: OrderId(uuid_with_utc.0),
              owner_id,
              pair,
              side,
              order_type: OrderType::Limit { price },
              original_quantity: quantity,
              remaining_quantity: quantity,
              status: OrderStatus::Open,
              created_at: uuid_with_utc.1 })
  }

  pub fn new_market(owner_id: AccountId,
                    pair: MarketPair,
                    side: OrderSide,
                    quantity: Decimal)
                    -> Result<Self, OrderBookError>
  {
    if quantity <= Decimal::ZERO
    {
      return Err(OrderBookError::InvalidQuantity);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    Ok(Self { id: OrderId(uuid_with_utc.0),
              owner_id,
              pair,
              side,
              order_type: OrderType::Market,
              original_quantity: quantity,
              remaining_quantity: quantity,
              status: OrderStatus::Open,
              created_at: uuid_with_utc.1 })
  }

  pub fn limit_price(&self) -> Option<Decimal>
  {
    match self.order_type
    {
      OrderType::Limit { price } => Some(price),
      OrderType::Market => None,
    }
  }
}

/// Запись об исполненной сделке в биржевом стакане.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeExecution
{
  pub id: Uuid,
  pub pair: MarketPair,
  pub maker_order_id: OrderId,
  pub taker_order_id: OrderId,
  pub maker_id: AccountId,
  pub taker_id: AccountId,
  pub taker_side: OrderSide,
  pub price: Decimal,
  pub base_quantity: Decimal,
  pub quote_quantity: Decimal,
  pub executed_at: DateTime<Utc>,
}

/// Биржевой стакан с приоритетом Price–Time Priority и защитой от самосделок (`wash trading`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderBook
{
  pub pair: MarketPair,
  /// Ордера на покупку (отсортированы: выше цена -> раньше время).
  pub bids: Vec<Order>,
  /// Ордера на продажу (отсортированы: ниже цена -> раньше время).
  pub asks: Vec<Order>,
}

impl OrderBook
{
  pub fn new(pair: MarketPair) -> Self
  {
    Self { pair,
           bids: Vec::new(),
           asks: Vec::new() }
  }

  pub fn best_bid(&self) -> Option<Decimal> { self.bids.first().and_then(Order::limit_price) }

  pub fn best_ask(&self) -> Option<Decimal> { self.asks.first().and_then(Order::limit_price) }

  pub fn spread(&self) -> Option<Decimal>
  {
    match (self.best_bid(), self.best_ask())
    {
      (Some(bid), Some(ask)) if ask >= bid => Some(ask - bid),
      _ => None,
    }
  }

  fn sort_bids(&mut self)
  {
    self.bids.sort_by(|a, b| {
               let pa = a.limit_price().unwrap_or(Decimal::ZERO);
               let pb = b.limit_price().unwrap_or(Decimal::ZERO);
               pb.cmp(&pa)
                 .then_with(|| a.created_at.cmp(&b.created_at))
                 .then_with(|| a.id.cmp(&b.id))
             });
  }

  fn sort_asks(&mut self)
  {
    self.asks.sort_by(|a, b| {
               let pa = a.limit_price().unwrap_or(Decimal::MAX);
               let pb = b.limit_price().unwrap_or(Decimal::MAX);
               pa.cmp(&pb)
                 .then_with(|| a.created_at.cmp(&b.created_at))
                 .then_with(|| a.id.cmp(&b.id))
             });
  }

  /// Разместить лимитный или рыночный ордер и свести его со встречной стороной стакана.
  /// Встречные ордера того же `owner_id` пропускаются (защита от накрутки курса `wash trading`).
  pub fn place_order(&mut self,
                     mut incoming: Order,
                     now: DateTime<Utc>)
                     -> Result<(Order, Vec<TradeExecution>), OrderBookError>
  {
    if incoming.pair != self.pair
    {
      return Err(OrderBookError::PairMismatch);
    }

    let mut executions = Vec::new();
    let opposite_side = match incoming.side
    {
      OrderSide::Buy => &mut self.asks,
      OrderSide::Sell => &mut self.bids,
    };

    for resting in opposite_side.iter_mut()
    {
      if incoming.remaining_quantity.is_zero()
      {
        break;
      }

      // Пропускаем собственные ордера (защита от самосделок)
      if resting.owner_id == incoming.owner_id
      {
        continue;
      }

      let Some(maker_price) = resting.limit_price()
      else
      {
        continue;
      };

      // Проверка ценового пересечения для лимитного ордера
      if let Some(taker_limit) = incoming.limit_price()
      {
        let crosses = match incoming.side
        {
          OrderSide::Buy => taker_limit >= maker_price,
          OrderSide::Sell => taker_limit <= maker_price,
        };
        if !crosses
        {
          break;
        }
      }

      let fill_base = incoming.remaining_quantity.min(resting.remaining_quantity);
      let fill_quote = fill_base.checked_mul(maker_price)
                                .ok_or(OrderBookError::Overflow)?;

      incoming.remaining_quantity -= fill_base;
      resting.remaining_quantity -= fill_base;

      resting.status = if resting.remaining_quantity.is_zero()
      {
        OrderStatus::Filled
      }
      else
      {
        OrderStatus::PartiallyFilled
      };

      let trade_uuid = uuid_v7_with_utc_gen().0;
      executions.push(TradeExecution { id: trade_uuid,
                                       pair: self.pair.clone(),
                                       maker_order_id: resting.id,
                                       taker_order_id: incoming.id,
                                       maker_id: resting.owner_id,
                                       taker_id: incoming.owner_id,
                                       taker_side: incoming.side,
                                       price: maker_price,
                                       base_quantity: fill_base,
                                       quote_quantity: fill_quote,
                                       executed_at: now });
    }

    // Удаляем полностью исполненные ордера со встречной стороны
    opposite_side.retain(|o| !o.remaining_quantity.is_zero());

    incoming.status = if incoming.remaining_quantity.is_zero()
    {
      OrderStatus::Filled
    }
    else if incoming.remaining_quantity < incoming.original_quantity
    {
      OrderStatus::PartiallyFilled
    }
    else
    {
      OrderStatus::Open
    };

    // Если это лимитный ордер с остатком — ставим в стакан
    if !incoming.remaining_quantity.is_zero()
       && matches!(incoming.order_type, OrderType::Limit { .. })
    {
      match incoming.side
      {
        OrderSide::Buy =>
        {
          self.bids.push(incoming.clone());
          self.sort_bids();
        }
        OrderSide::Sell =>
        {
          self.asks.push(incoming.clone());
          self.sort_asks();
        }
      }
    }
    else if matches!(incoming.order_type, OrderType::Market)
              && !incoming.remaining_quantity.is_zero()
    {
      // Неисполненный остаток рыночного ордера в стакане не остаётся
      incoming.status = if executions.is_empty()
      {
        OrderStatus::Cancelled
      }
      else
      {
        OrderStatus::PartiallyFilled
      };
    }

    Ok((incoming, executions))
  }

  /// Отменить активный ордер из стакана.
  pub fn cancel_order(&mut self,
                      order_id: OrderId,
                      actor_id: AccountId)
                      -> Result<Order, OrderBookError>
  {
    for side in [&mut self.bids, &mut self.asks]
    {
      if let Some(pos) = side.iter().position(|o| o.id == order_id)
      {
        if side[pos].owner_id != actor_id
        {
          return Err(OrderBookError::NotOrderOwner { owner: side[pos].owner_id });
        }
        let mut order = side.remove(pos);
        order.status = OrderStatus::Cancelled;
        return Ok(order);
      }
    }
    Err(OrderBookError::OrderNotFound(order_id))
  }

  /// Объёмно-взвешенная цена (VWAP) по набору сделок — используется как рыночный ориентир `R_market`.
  pub fn calculate_vwap(executions: &[TradeExecution]) -> Option<Decimal>
  {
    let mut total_quote = Decimal::ZERO;
    let mut total_base = Decimal::ZERO;

    for exec in executions
    {
      if exec.base_quantity.cmp(&Decimal::ZERO) == Ordering::Greater
      {
        total_quote = total_quote.checked_add(exec.quote_quantity)?;
        total_base = total_base.checked_add(exec.base_quantity)?;
      }
    }

    if total_base.is_zero()
    {
      return None;
    }

    total_quote.checked_div(total_base)
  }
}
