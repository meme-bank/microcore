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

use crate::{
  entity::economic::{
    hold::HoldId,
    ledger::{
      LedgerEntry,
      LedgerError,
      LedgerTransaction,
      LedgerTransactionKind,
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      AssetLot,
      Exchangeable,
    },
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ListingId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AuctionId(pub Uuid);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ListingStatus
{
  Active,
  SoldOut,
  Cancelled
  {
    cancelled_at: DateTime<Utc>
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ListingError
{
  #[error("Listing stock must be at least 1")]
  ZeroStock,
  #[error("Non-fungible asset listing can only have stock equal to 1")]
  NonFungibleMultiStock,
  #[error("Listing {0:?} is not active")]
  NotActive(ListingId),
  #[error("Seller cannot buy their own listing ({0})")]
  SelfPurchase(AccountId),
  #[error("Only seller {seller} can cancel this listing")]
  NotSeller
  {
    seller: AccountId
  },
  #[error("Ledger error: {0}")]
  Ledger(#[from] LedgerError),
}

/// Витрина магазина с фиксированной ценой в любом выбранном `Exchangeable`-активе
/// (например, в Левро, нацвалюте или в другом товаре — бартерная витрина).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing
{
  pub id: ListingId,
  pub seller_id: AccountId,
  pub offered_lot: AssetLot,
  pub price_lot: AssetLot,
  pub remaining_stock: u32,
  pub jurisdiction_id: Option<AccountId>,
  pub status: ListingStatus,
  pub created_at: DateTime<Utc>,
}

impl Listing
{
  pub fn new(seller_id: AccountId,
             offered_lot: AssetLot,
             price_lot: AssetLot,
             stock: u32,
             jurisdiction_id: Option<AccountId>)
             -> Result<Self, ListingError>
  {
    if stock == 0
    {
      return Err(ListingError::ZeroStock);
    }
    if !offered_lot.is_fungible() && stock != 1
    {
      return Err(ListingError::NonFungibleMultiStock);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    Ok(Self { id: ListingId(uuid_with_utc.0),
              seller_id,
              offered_lot,
              price_lot,
              remaining_stock: stock,
              jurisdiction_id,
              status: ListingStatus::Active,
              created_at: uuid_with_utc.1 })
  }

  /// Купить 1 лот с витрины, получив атомарную сбалансированную `LedgerTransaction`.
  pub fn purchase_one(&mut self, buyer_id: AccountId) -> Result<LedgerTransaction, ListingError>
  {
    if !matches!(self.status, ListingStatus::Active) || self.remaining_stock == 0
    {
      return Err(ListingError::NotActive(self.id));
    }
    if buyer_id == self.seller_id
    {
      return Err(ListingError::SelfPurchase(buyer_id));
    }

    let tx = LedgerTransaction::new(LedgerTransactionKind::Exchange,
                                    vec![LedgerEntry::debit(buyer_id, self.price_lot.clone()),
                                         LedgerEntry::credit(self.seller_id, self.price_lot.clone()),
                                         LedgerEntry::debit(self.seller_id, self.offered_lot.clone()),
                                         LedgerEntry::credit(buyer_id, self.offered_lot.clone())],
                                    None,
                                    Some(self.id.0),
                                    Some("Listing purchase".into()))?;

    self.remaining_stock -= 1;
    if self.remaining_stock == 0
    {
      self.status = ListingStatus::SoldOut;
    }

    Ok(tx)
  }

  pub fn cancel(&mut self, actor_id: AccountId, now: DateTime<Utc>) -> Result<(), ListingError>
  {
    if actor_id != self.seller_id
    {
      return Err(ListingError::NotSeller { seller: self.seller_id });
    }
    if !matches!(self.status, ListingStatus::Active)
    {
      return Err(ListingError::NotActive(self.id));
    }
    self.status = ListingStatus::Cancelled { cancelled_at: now };
    Ok(())
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuctionBid
{
  pub bidder_id: AccountId,
  pub amount: Decimal,
  pub hold_id: HoldId,
  pub placed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuctionStatus
{
  Open,
  Settled
  {
    winner_id: Option<AccountId>, settled_at: DateTime<Utc>
  },
  Cancelled
  {
    cancelled_at: DateTime<Utc>
  },
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum AuctionError
{
  #[error("Auction bid asset {0:?} must be fungible")]
  NonFungibleBidAsset(AssetId),
  #[error("Starting price and minimum increment must be positive")]
  InvalidPricing,
  #[error("Auction end time must be in the future")]
  InvalidEndTime,
  #[error("Auction {0:?} is not open")]
  NotOpen(AuctionId),
  #[error("Auction {0:?} has already ended")]
  AlreadyEnded(AuctionId),
  #[error("Auction {0:?} has not ended yet")]
  NotEndedYet(AuctionId),
  #[error("Seller cannot bid on their own auction ({0})")]
  SellerCannotBid(AccountId),
  #[error("Bid {bid} is below minimum required {minimum_required}")]
  BidTooLow
  {
    bid: Decimal, minimum_required: Decimal
  },
  #[error("Cannot cancel auction after bids have been placed")]
  HasActiveBids,
}

/// Аукцион для уникальных/редких предметов (`ItemInstance`), патентов и ликвидируемых залогов.
/// Ставки принимаются в любом взаимозаменяемом активе (`bid_asset`, обычно валюта).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Auction
{
  pub id: AuctionId,
  pub seller_id: AccountId,
  pub lot: AssetLot,
  pub bid_asset: AssetId,
  pub starting_price: Decimal,
  pub min_increment: Decimal,
  pub current_bid: Option<AuctionBid>,
  pub status: AuctionStatus,
  pub created_at: DateTime<Utc>,
  pub ends_at: DateTime<Utc>,
}

impl Auction
{
  pub fn new(seller_id: AccountId,
             lot: AssetLot,
             bid_asset: AssetId,
             starting_price: Decimal,
             min_increment: Decimal,
             ends_at: DateTime<Utc>)
             -> Result<Self, AuctionError>
  {
    if !bid_asset.is_fungible()
    {
      return Err(AuctionError::NonFungibleBidAsset(bid_asset));
    }
    if starting_price <= Decimal::ZERO || min_increment <= Decimal::ZERO
    {
      return Err(AuctionError::InvalidPricing);
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    if ends_at <= uuid_with_utc.1
    {
      return Err(AuctionError::InvalidEndTime);
    }

    Ok(Self { id: AuctionId(uuid_with_utc.0),
              seller_id,
              lot,
              bid_asset,
              starting_price,
              min_increment,
              current_bid: None,
              status: AuctionStatus::Open,
              created_at: uuid_with_utc.1,
              ends_at })
  }

  /// Минимальная допустимая сумма следующей ставки.
  pub fn minimum_next_bid(&self) -> Decimal
  {
    match &self.current_bid
    {
      Some(bid) => bid.amount + self.min_increment,
      None => self.starting_price,
    }
  }

  /// Разместить новую ставку (с привязанным `HoldId`).
  /// Возвращает предыдущую перебитую ставку, чтобы освободить её `Hold`.
  pub fn place_bid(&mut self,
                   bidder_id: AccountId,
                   amount: Decimal,
                   hold_id: HoldId,
                   now: DateTime<Utc>)
                   -> Result<Option<AuctionBid>, AuctionError>
  {
    if !matches!(self.status, AuctionStatus::Open)
    {
      return Err(AuctionError::NotOpen(self.id));
    }
    if now >= self.ends_at
    {
      return Err(AuctionError::AlreadyEnded(self.id));
    }
    if bidder_id == self.seller_id
    {
      return Err(AuctionError::SellerCannotBid(bidder_id));
    }

    let minimum_required = self.minimum_next_bid();
    if amount < minimum_required
    {
      return Err(AuctionError::BidTooLow { bid: amount,
                                           minimum_required });
    }

    let previous = self.current_bid.replace(AuctionBid { bidder_id,
                                                         amount,
                                                         hold_id,
                                                         placed_at: now });
    Ok(previous)
  }

  /// Завершить аукцион после `ends_at`, вернув победившую ставку (если она была).
  pub fn finalize(&mut self, now: DateTime<Utc>) -> Result<Option<AuctionBid>, AuctionError>
  {
    if !matches!(self.status, AuctionStatus::Open)
    {
      return Err(AuctionError::NotOpen(self.id));
    }
    if now < self.ends_at
    {
      return Err(AuctionError::NotEndedYet(self.id));
    }

    let winning = self.current_bid.clone();
    self.status = AuctionStatus::Settled { winner_id: winning.as_ref().map(|b| b.bidder_id),
                                           settled_at: now };
    Ok(winning)
  }

  pub fn cancel(&mut self, now: DateTime<Utc>) -> Result<(), AuctionError>
  {
    if !matches!(self.status, AuctionStatus::Open)
    {
      return Err(AuctionError::NotOpen(self.id));
    }
    if self.current_bid.is_some()
    {
      return Err(AuctionError::HasActiveBids);
    }
    self.status = AuctionStatus::Cancelled { cancelled_at: now };
    Ok(())
  }
}
