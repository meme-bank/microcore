mod common;

use std::collections::BTreeMap;

use chrono::{
  Duration,
  Utc,
};
use common::{
  InMemoryUnitOfWork,
  ManualClock,
  block_on,
  dec,
};
use membank_application::{
  error::AppError,
  events::OutboxEventKind,
  service::{
    crafting_service::{
      CompleteCraftCommand,
      CraftingService,
      StartCraftCommand,
    },
    exchange_service::{
      AmmCurrencySwapCommand,
      ExchangeService,
      MintCurrencyCommand,
    },
    payment_service::{
      CreatePaymentIntentCommand,
      DelegatedDebitCommand,
      PaymentService,
    },
    transfer_service::{
      TransferCommand,
      TransferService,
    },
  },
};
use membank_domain::{
  entity::{
    core::photo::PhotoId,
    economic::{
      allowance::SpendingAllowance,
      currency::Currency,
      payment_intent::CaptureMode,
      tax::{
        TaxPolicy,
        TaxRates,
      },
      transfer_note::TransferNoteType,
      wallet::{
        Wallet,
        WalletError,
      },
    },
    exchange::liquidity_pool::LiquidityPool,
    trading::{
      blueprint_item::{
        BlueprintItem,
        BlueprintRegulation,
        Copyright,
        CraftInfo,
        CraftStation,
        Ingredient,
        RoyaltyTerms,
      },
      craft_job::CraftJobError,
      inventory_item::InventoryItem,
      item_instance::{
        ItemCondition,
        ItemInstance,
      },
    },
  },
  value::{
    account_id::{
      AccountId,
      AppClientId,
    },
    asset::{
      AssetId,
      AssetLot,
    },
    currency_code::CurrencyCode,
    money::Money,
    quantity::QuantityType,
    rate::BasisPoints,
  },
};
use rust_decimal::Decimal;
use uuid::Uuid;

#[test]
fn transfer_with_sales_tax_and_atomic_rollback_on_failure()
{
  let uow = InMemoryUnitOfWork::default();
  let clock = ManualClock::new(Utc::now());
  let mlc = CurrencyCode::leuro();

  let buyer = AccountId::new(1);
  let seller = AccountId::new(2);
  let state = AccountId::new(100);

  let buyer_w = Wallet::new(buyer,
                            Money::new(dec("1000"), mlc.clone()),
                            "Покупатель".into(),
                            None).unwrap();
  let seller_w = Wallet::new(seller, Money::zero(mlc.clone()), "Продавец".into(), None).unwrap();
  let treasury_w = Wallet::new(state, Money::zero(mlc.clone()), "Казна".into(), None).unwrap();

  let policy = TaxPolicy::new(state,
                              state,
                              TaxRates { sales_tax: BasisPoints::new(500).unwrap(),
                                         ..Default::default() },
                              BasisPoints::new(5000).unwrap()).unwrap();

  uow.with_store(|s| {
       s.wallets.insert(buyer_w.id, buyer_w.clone());
       s.wallets.insert(seller_w.id, seller_w.clone());
       s.wallets.insert(treasury_w.id, treasury_w.clone());
       s.tax_policies.insert(state, policy);
     });

  let svc = TransferService::new(uow.clone(), clock);

  let receipt =
    block_on(svc.transfer(TransferCommand { actor_id: buyer,
                                            sender_wallet_id: buyer_w.id,
                                            receiver_wallet_id: seller_w.id,
                                            amount: Money::new(dec("1000"), mlc.clone()),
                                            note_type: TransferNoteType::Buying,
                                            tax_jurisdiction_id: Some(state),
                                            treasury_wallet_id: Some(treasury_w.id),
                                            description: Some("Покупка".into()) })).unwrap();

  assert_eq!(receipt.tax_withheld.amount, dec("50"));
  assert_eq!(receipt.net_transferred.amount, dec("950"));

  let err = block_on(svc.transfer(TransferCommand { actor_id: buyer,
                                                    sender_wallet_id: buyer_w.id,
                                                    receiver_wallet_id: seller_w.id,
                                                    amount: Money::new(dec("10"), mlc),
                                                    note_type: TransferNoteType::Personal,
                                                    tax_jurisdiction_id: None,
                                                    treasury_wallet_id: None,
                                                    description: None })).unwrap_err();
  assert!(matches!(err, AppError::Wallet(WalletError::InsufficientFunds { .. })));

  uow.with_store(|s| {
       assert_eq!(s.wallets[&buyer_w.id].available.amount, dec("0"));
       assert_eq!(s.wallets[&seller_w.id].available.amount, dec("950"));
       assert_eq!(s.wallets[&treasury_w.id].available.amount, dec("50"));
       assert_eq!(s.ledger.len(), 1);
       assert_eq!(s.outbox.len(), 1);
     });
}

#[test]
fn auto_wallet_delegated_debit_enforces_idempotency_and_shop_hold_checkout_emits_outbox()
{
  let uow = InMemoryUnitOfWork::default();
  let now = Utc::now();
  let clock = ManualClock::new(now);
  let mlc = CurrencyCode::leuro();

  let player = AccountId::new(1);
  let shop = AccountId::new(50);
  let bot_app = AppClientId::try_from("shop-bot").unwrap();

  let auto_w = Wallet::new_auto_wallet(player,
                                       Money::new(dec("200"), mlc.clone()),
                                       "Автокошелёк".into(),
                                       None).unwrap();
  let shop_w = Wallet::new(shop,
                           Money::zero(mlc.clone()),
                           "Касса магазина".into(),
                           None).unwrap();

  let allowance = SpendingAllowance::new(&auto_w,
                                         bot_app.clone(),
                                         Some(shop),
                                         dec("50"),
                                         dec("100"),
                                         1,
                                         None,
                                         true,
                                         None).unwrap();

  uow.with_store(|s| {
       s.wallets.insert(auto_w.id, auto_w.clone());
       s.wallets.insert(shop_w.id, shop_w.clone());
       s.allowances.insert(allowance.id, allowance.clone());
     });

  let svc = PaymentService::new(uow.clone(), clock);

  let cmd = DelegatedDebitCommand { app_id: bot_app.clone(),
                                    allowance_id: allowance.id,
                                    recipient_wallet_id: shop_w.id,
                                    amount: Money::new(dec("30"), mlc.clone()),
                                    idempotency_key: "bot-charge-1".into(),
                                    description: Some("Пошлина".into()) };

  let r1 = block_on(svc.debit_via_allowance(cmd.clone())).unwrap();
  let r2 = block_on(svc.debit_via_allowance(cmd)).unwrap();
  assert!(!r1.replayed);
  assert!(r2.replayed);
  assert_eq!(r1.ledger_tx_id, r2.ledger_tx_id);

  uow.with_store(|s| {
       assert_eq!(s.wallets[&auto_w.id].available.amount, dec("170"));
       assert_eq!(s.wallets[&shop_w.id].available.amount, dec("30"));
     });

  let intent_cmd =
    CreatePaymentIntentCommand { app_id: bot_app.clone(),
                                 merchant_id: shop,
                                 lot: AssetLot::money(Money::new(dec("70"), mlc)).unwrap(),
                                 capture_mode: CaptureMode::Hold,
                                 idempotency_key: "order-900".into(),
                                 description: Some("Заказ #900".into()),
                                 expires_at: now + Duration::hours(1) };

  let i1 = block_on(svc.create_payment_intent(intent_cmd.clone())).unwrap();
  let i2 = block_on(svc.create_payment_intent(intent_cmd)).unwrap();
  assert_eq!(i1.id, i2.id);

  block_on(svc.authorize_intent_hold(i1.id, player, auto_w.id)).unwrap();
  uow.with_store(|s| {
       assert_eq!(s.wallets[&auto_w.id].available.amount, dec("100"));
       assert_eq!(s.wallets[&auto_w.id].held.amount, dec("70"));
     });

  block_on(svc.capture_intent_hold(i1.id, &bot_app, auto_w.id, shop_w.id)).unwrap();
  uow.with_store(|s| {
       assert_eq!(s.wallets[&auto_w.id].held.amount, dec("0"));
       assert_eq!(s.wallets[&shop_w.id].available.amount, dec("100"));
       assert_eq!(s.outbox.len(), 3);
       assert!(matches!(s.outbox.last().unwrap().kind,
                        OutboxEventKind::PaymentIntentSucceeded { .. }));
     });
}

#[test]
fn mint_with_dilution_and_amm_swap_update_candles_and_ledger()
{
  let uow = InMemoryUnitOfWork::default();
  let clock = ManualClock::new(Utc::now());
  let mlc = CurrencyCode::leuro();
  let kek = CurrencyCode::try_from("KEK").unwrap();

  let state = AccountId::new(10);
  let trader = AccountId::new(20);

  let mut kek_curr = Currency::new(kek.clone(), "Кек".into(), dec("1.0"), state, None).unwrap();
  kek_curr.deposit_reserve(AssetId::Currency(mlc.clone()), dec("1000"))
          .unwrap();
  kek_curr.mint(dec("1000")).unwrap();

  let state_kek_w = Wallet::new(state, Money::zero(kek.clone()), "Казна КЕК".into(), None).unwrap();
  let trader_kek_w = Wallet::new(trader,
                                 Money::new(dec("500"), kek.clone()),
                                 "Трейдер КЕК".into(),
                                 None).unwrap();
  let trader_mlc_w = Wallet::new(trader,
                                 Money::zero(mlc.clone()),
                                 "Трейдер Левро".into(),
                                 None).unwrap();

  let mut pool = LiquidityPool::new(AssetId::Currency(kek.clone()),
                                    AssetId::Currency(mlc),
                                    BasisPoints::new(30).unwrap()).unwrap();
  pool.add_liquidity(state, dec("1000"), dec("1000")).unwrap();

  uow.with_store(|s| {
       s.currencies.insert(kek.clone(), kek_curr);
       s.wallets.insert(state_kek_w.id, state_kek_w.clone());
       s.wallets.insert(trader_kek_w.id, trader_kek_w.clone());
       s.wallets.insert(trader_mlc_w.id, trader_mlc_w.clone());
       s.pools.insert(pool.id, pool.clone());
     });

  let svc = ExchangeService::new(uow.clone(), clock);

  let hist = block_on(svc.mint_currency(MintCurrencyCommand { actor_id: state,
                                                              currency_code: kek,
                                                              amount: dec("1000"),
                                                              target_wallet_id: state_kek_w.id,
                                                              reserve_prices_in_mlc:
                                                                BTreeMap::new(),
                                                              turnover_mlc_12d: Decimal::ZERO,
                                                              trust_alpha: dec("0.1") })).unwrap();
  assert_eq!(hist.exchange_rate_to_leuro, dec("0.5"));

  let quote = block_on(svc.swap_currency_in_pool(AmmCurrencySwapCommand { trader_id: trader,
                                                                          pool_id: pool.id,
                                                                          input_wallet_id:
                                                                            trader_kek_w.id,
                                                                          output_wallet_id:
                                                                            trader_mlc_w.id,
                                                                          amount_in: dec("100"),
                                                                          min_amount_out: dec("90") }))
    .unwrap();

  uow.with_store(|s| {
       assert_eq!(s.wallets[&trader_kek_w.id].available.amount, dec("400"));
       assert_eq!(s.wallets[&trader_mlc_w.id].available.amount,
                  quote.amount_out);
       assert_eq!(s.candles.len(), 1);
       assert_eq!(s.rate_history.len(), 1);
       assert_eq!(s.ledger.len(), 2);
     });
}

#[test]
fn end_to_end_craft_job_consumes_ingredients_wears_station_and_pays_royalty()
{
  let uow = InMemoryUnitOfWork::default();
  let start_time = Utc::now();
  let clock = ManualClock::new(start_time);
  let mlc = CurrencyCode::leuro();

  let patent_owner = AccountId::new(1);
  let producer = AccountId::new(2);

  let iron_bp = BlueprintItem::new("Железо".into(),
                                   "Сырьё".into(),
                                   PhotoId(Uuid::now_v7()),
                                   QuantityType::Weight(dec("1")));
  let mut lathe_bp = BlueprintItem::new("Станок".into(),
                                        "Станция".into(),
                                        PhotoId(Uuid::now_v7()),
                                        QuantityType::Pieces(1));
  lathe_bp.station_properties = Some(CraftStation { max_health: 50,
                                                    repair_recipe: vec![],
                                                    max_health_decay_on_repair: 5 });

  let mut gear_bp = BlueprintItem::new("Шестерня".into(),
                                       "Деталь".into(),
                                       PhotoId(Uuid::now_v7()),
                                       QuantityType::Pieces(1));
  gear_bp.regulation =
    BlueprintRegulation::Copyrighted(Copyright { owner_id: patent_owner,
                                                 authorized_accounts: vec![],
                                                 royalty:
                                                   RoyaltyTerms { per_craft_fee:
                                                                    Some(Money::new(dec("2.5"),
                                                                                    mlc.clone())),
                                                                  sale_royalty_bps:
                                                                    BasisPoints::ZERO,
                                                                  open_for_royalty_licensing:
                                                                    true },
                                                 registered_at: start_time - Duration::days(1),
                                                 expires_at: Some(start_time
                                                                  + Duration::days(30)) });
  gear_bp.craft_info = Some(CraftInfo { crafting_station_id: Some(lathe_bp.id),
                                        station_wear: 10,
                                        crafting_time: 60,
                                        recipe: vec![Ingredient { blueprint_id: iron_bp.id,
                                                                  amount:
                                                                    QuantityType::Weight(dec("2")) }] });

  let lathe = ItemInstance::new(lathe_bp.id, producer, producer, 50, None).unwrap();
  let iron_stock =
    InventoryItem::new(iron_bp.id, producer, QuantityType::Weight(dec("20"))).unwrap();
  let prod_w = Wallet::new(producer,
                           Money::new(dec("100"), mlc.clone()),
                           "Завод".into(),
                           None).unwrap();
  let owner_w = Wallet::new(patent_owner, Money::zero(mlc), "Изобретатель".into(), None).unwrap();

  uow.with_store(|s| {
       s.blueprints.insert(iron_bp.id, iron_bp.clone());
       s.blueprints.insert(lathe_bp.id, lathe_bp.clone());
       s.blueprints.insert(gear_bp.id, gear_bp.clone());
       s.instances.insert(lathe.id, lathe.clone());
       s.inventory.insert((producer, iron_bp.id), iron_stock);
       s.wallets.insert(prod_w.id, prod_w.clone());
       s.wallets.insert(owner_w.id, owner_w.clone());
     });

  let svc = CraftingService::new(uow.clone(), clock.clone());

  let job = block_on(svc.start_craft(StartCraftCommand { producer_id: producer,
                                                         blueprint_id: gear_bp.id,
                                                         batch_count: 5,
                                                         station_instance_id: Some(lathe.id),
                                                         producer_royalty_wallet_id:
                                                           Some(prod_w.id) })).unwrap();

  clock.advance(Duration::seconds(100));
  let early =
    block_on(svc.complete_craft(CompleteCraftCommand { job_id: job.id,
                                                       producer_royalty_wallet_id:
                                                         Some(prod_w.id),
                                                       patent_owner_wallet_id:
                                                         Some(owner_w.id) })).unwrap_err();
  assert!(matches!(early, AppError::CraftJob(CraftJobError::NotReadyYet { .. })));

  clock.advance(Duration::seconds(200));
  let res = block_on(svc.complete_craft(CompleteCraftCommand { job_id: job.id,
                                                               producer_royalty_wallet_id:
                                                                 Some(prod_w.id),
                                                               patent_owner_wallet_id:
                                                                 Some(owner_w.id) })).unwrap();
  assert_eq!(res.stacked_quantity, Some(QuantityType::Pieces(5)));

  uow.with_store(|s| {
       assert_eq!(s.instances[&lathe.id].condition(), ItemCondition::Broken);
       assert_eq!(s.wallets[&owner_w.id].available.amount, dec("12.5"));
       assert_eq!(s.inventory[&(producer, gear_bp.id)].available,
                  QuantityType::Pieces(5));
       assert!(matches!(s.outbox.last().unwrap().kind,
                        OutboxEventKind::CraftJobCompleted { batch_count: 5, .. }));
     });
}
