use std::str::FromStr;

use chrono::{
  Duration,
  Utc,
};
use membank_domain::{
  entity::{
    economic::hold::HoldId,
    exchange::{
      direct_swap::{
        DirectSwap,
        DirectSwapError,
        DirectSwapStatus,
      },
      liquidity_pool::{
        LiquidityPool,
        PoolError,
      },
      listing::{
        Auction,
        AuctionError,
        AuctionStatus,
        Listing,
        ListingError,
        ListingStatus,
      },
      order_book::{
        MarketPair,
        Order,
        OrderBook,
        OrderBookError,
        OrderSide,
        OrderStatus,
      },
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      AssetLot,
      BlueprintId,
      ItemInstanceId,
      SecurityId,
    },
    currency_code::CurrencyCode,
    money::Money,
    quantity::QuantityType,
    rate::BasisPoints,
  },
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn dec(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

#[test]
fn direct_swap_executes_multi_asset_barter_into_balanced_ledger()
{
  let alice = AccountId::new(1);
  let bob = AccountId::new(2);
  let eve = AccountId::new(3);
  let now = Utc::now();

  let mlc = CurrencyCode::leuro();
  let iron = BlueprintId(Uuid::now_v7());
  let station = ItemInstanceId(Uuid::now_v7());
  let gazmem = SecurityId(Uuid::now_v7());

  let offer = vec![AssetLot::money(Money::new(dec("200"), mlc)).unwrap(),
                   AssetLot::item_instance(station)];
  let request = vec![AssetLot::blueprint(iron, QuantityType::Weight(dec("50"))).unwrap(),
                     AssetLot::security(gazmem, 10).unwrap()];

  // Self-swap forbidden
  assert_eq!(DirectSwap::new(alice,
                             alice,
                             offer.clone(),
                             request.clone(),
                             vec![],
                             now + Duration::hours(1)),
             Err(DirectSwapError::SelfSwap(alice)));

  let mut swap = DirectSwap::new(alice,
                                 bob,
                                 offer,
                                 request,
                                 vec![HoldId(Uuid::now_v7())],
                                 now + Duration::hours(1)).unwrap();

  // Non-counterparty cannot accept
  assert_eq!(swap.accept(eve, now + Duration::seconds(5)),
             Err(DirectSwapError::NotCounterparty { expected: bob,
                                                    actual: eve }));

  let tx = swap.accept(bob, now + Duration::seconds(10)).unwrap();
  assert_eq!(tx.entries.len(), 8); // 4 assets * (1 debit + 1 credit)
  assert!(matches!(swap.status, DirectSwapStatus::Completed { .. }));
}

#[test]
fn listing_supports_barter_pricing_and_auction_manages_bid_holds()
{
  let seller = AccountId::new(10);
  let buyer1 = AccountId::new(11);
  let buyer2 = AccountId::new(12);
  let now = Utc::now();

  let sword_bp = BlueprintId(Uuid::now_v7());
  let iron_bp = BlueprintId(Uuid::now_v7());
  let unique_station = ItemInstanceId(Uuid::now_v7());

  // Non-fungible listing cannot have stock > 1
  assert_eq!(Listing::new(seller,
                          AssetLot::item_instance(unique_station),
                          AssetLot::money(Money::new(dec("100"), CurrencyCode::leuro())).unwrap(),
                          2,
                          None),
             Err(ListingError::NonFungibleMultiStock));

  // Barter listing: 1 sword for 5 kg of iron, stock = 2
  let mut listing = Listing::new(seller,
                                 AssetLot::blueprint(sword_bp, QuantityType::Pieces(1)).unwrap(),
                                 AssetLot::blueprint(iron_bp, QuantityType::Weight(dec("5")))
                                   .unwrap(),
                                 2,
                                 None).unwrap();

  assert_eq!(listing.purchase_one(seller),
             Err(ListingError::SelfPurchase(seller)));

  let tx1 = listing.purchase_one(buyer1).unwrap();
  assert_eq!(tx1.entries.len(), 4);
  assert_eq!(listing.remaining_stock, 1);

  listing.purchase_one(buyer2).unwrap();
  assert_eq!(listing.status, ListingStatus::SoldOut);

  // Auction for unique station in MLC
  let mut auction = Auction::new(seller,
                                 AssetLot::item_instance(unique_station),
                                 AssetId::Currency(CurrencyCode::leuro()),
                                 dec("100"),
                                 dec("10"),
                                 now + Duration::hours(24)).unwrap();

  let h1 = HoldId(Uuid::now_v7());
  let h2 = HoldId(Uuid::now_v7());

  assert_eq!(auction.place_bid(buyer1, dec("90"), h1, now + Duration::seconds(5)),
             Err(AuctionError::BidTooLow { bid: dec("90"),
                                           minimum_required: dec("100") }));

  // First bid returns None
  assert!(auction.place_bid(buyer1, dec("100"), h1, now + Duration::seconds(10))
                 .unwrap()
                 .is_none());

  // Cannot cancel once bids exist
  assert_eq!(auction.cancel(now + Duration::seconds(15)),
             Err(AuctionError::HasActiveBids));

  // Second bid must be >= 110 and returns buyer1's previous bid so caller releases h1
  let prev = auction.place_bid(buyer2, dec("120"), h2, now + Duration::seconds(20))
                    .unwrap()
                    .unwrap();
  assert_eq!(prev.bidder_id, buyer1);
  assert_eq!(prev.hold_id, h1);

  // Finalize blocked before ends_at, succeeds after
  assert_eq!(auction.finalize(now + Duration::hours(1)),
             Err(AuctionError::NotEndedYet(auction.id)));
  let winner = auction.finalize(now + Duration::hours(24))
                      .unwrap()
                      .unwrap();
  assert_eq!(winner.bidder_id, buyer2);
  assert_eq!(winner.amount, dec("120"));
  assert!(matches!(auction.status, AuctionStatus::Settled { winner_id: Some(w), .. } if w == buyer2));
}

#[test]
fn order_book_matches_price_time_priority_prevents_wash_trading_and_computes_vwap()
{
  let kek = AssetId::Currency(CurrencyCode::try_from("KEK").unwrap());
  let mlc = AssetId::Currency(CurrencyCode::leuro());
  let station = AssetId::ItemInstance(ItemInstanceId(Uuid::now_v7()));

  // Non-fungible asset rejected from OrderBook
  assert_eq!(MarketPair::new(station, mlc.clone()),
             Err(OrderBookError::NonFungibleAsset));

  let pair = MarketPair::new(kek, mlc).unwrap();
  let mut book = OrderBook::new(pair.clone());

  let maker1 = AccountId::new(1);
  let maker2 = AccountId::new(2);
  let taker = AccountId::new(3);
  let now = Utc::now();

  // Maker1 sells 10 KEK @ 2.0 MLC; Maker2 sells 10 KEK @ 1.5 MLC
  let ask1 = Order::new_limit(maker1, pair.clone(), OrderSide::Sell, dec("2.0"), dec("10")).unwrap();
  let ask2 = Order::new_limit(maker2, pair.clone(), OrderSide::Sell, dec("1.5"), dec("10")).unwrap();
  book.place_order(ask1, now).unwrap();
  book.place_order(ask2, now + Duration::seconds(1)).unwrap();

  assert_eq!(book.best_ask(), Some(dec("1.5")));

  // Self-trade protection: Maker2 places a buy at 1.5 -> skips own resting ask at 1.5, does NOT execute!
  let wash_buy = Order::new_limit(maker2, pair.clone(), OrderSide::Buy, dec("1.5"), dec("5")).unwrap();
  let (wash_order, wash_execs) = book.place_order(wash_buy, now + Duration::seconds(2))
                                     .unwrap();
  assert!(wash_execs.is_empty());
  book.cancel_order(wash_order.id, maker2).unwrap();

  // Taker buys 15 KEK with limit 2.0 -> fills 10 @ 1.5 (Maker2) + 5 @ 2.0 (Maker1)
  let buy = Order::new_limit(taker, pair, OrderSide::Buy, dec("2.0"), dec("15")).unwrap();
  let (filled_buy, execs) = book.place_order(buy, now + Duration::seconds(3))
                                .unwrap();
  assert_eq!(filled_buy.status, OrderStatus::Filled);
  assert_eq!(execs.len(), 2);
  assert_eq!(execs[0].price, dec("1.5"));
  assert_eq!(execs[0].base_quantity, dec("10"));
  assert_eq!(execs[1].price, dec("2.0"));
  assert_eq!(execs[1].base_quantity, dec("5"));

  // Remaining ask in book: 5 KEK @ 2.0
  assert_eq!(book.asks.len(), 1);
  assert_eq!(book.asks[0].remaining_quantity, dec("5"));

  // VWAP = (10*1.5 + 5*2.0) / 15 = 25 / 15 = 1.666666...
  let vwap = OrderBook::calculate_vwap(&execs).unwrap();
  assert!(vwap > dec("1.66") && vwap < dec("1.67"));
}

#[test]
fn amm_liquidity_pool_preserves_k_rewards_lps_and_resists_hyperinflation_dump()
{
  let kek = AssetId::Currency(CurrencyCode::try_from("KEK").unwrap());
  let mlc = AssetId::Currency(CurrencyCode::leuro());
  let lp = AccountId::new(100);

  let mut pool = LiquidityPool::new(kek.clone(), mlc.clone(), BasisPoints::new(30).unwrap()).unwrap();

  // Seed pool: 1000 KEK + 1000 MLC -> spot = 1.0, LP = sqrt(1_000_000) = 1000
  let minted_lp = pool.add_liquidity(lp, dec("1000"), dec("1000")).unwrap();
  assert_eq!(minted_lp, dec("1000"));
  assert_eq!(pool.spot_price_a_in_b().unwrap(), dec("1"));

  let k_before = pool.invariant_k().unwrap();

  // Slippage protection rejects unrealistic min_amount_out
  assert!(matches!(pool.execute_swap(&kek, dec("100"), dec("100")),
                   Err(PoolError::SlippageExceeded { .. })));

  // Execute swap: sell 100 KEK for MLC (0.3% fee = 0.3 KEK)
  let quote = pool.execute_swap(&kek, dec("100"), dec("90")).unwrap();
  assert_eq!(quote.fee_amount, dec("0.300"));
  assert!(quote.amount_out > dec("90") && quote.amount_out < dec("91"));

  // Invariant k strictly increases due to retained trading fee
  let k_after = pool.invariant_k().unwrap();
  assert!(k_after > k_before);

  // Reverse swap back so LP accrues fees in both directions
  pool.execute_swap(&mlc, dec("95"), dec("90")).unwrap();

  // Anti-hyperinflation check: dumping 1_000_000_000 newly minted KEK CANNOT steal more MLC than pool holds
  let dump_quote = pool.quote_swap(&kek, dec("1000000000")).unwrap();
  assert!(dump_quote.amount_out < pool.reserve_b);

  // Removing 100% LP shares withdraws all reserves (including accrued trading fees)
  let (out_kek, out_mlc) = pool.remove_liquidity(lp, minted_lp).unwrap();
  assert!(out_kek * out_mlc > k_before);
  assert_eq!(pool.total_lp_shares, Decimal::ZERO);
}
