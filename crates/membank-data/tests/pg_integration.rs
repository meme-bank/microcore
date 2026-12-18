//! Интеграционные тесты `membank-data` против реального PostgreSQL.

//! Запуск локально или в CI:
//!   DATABASE_URL=postgres://membank:pass@127.0.0.1:5432/membank \
//!   cargo test --package membank-data --test pg_integration -- --ignored --test-threads=1

use std::{
  collections::BTreeMap,
  env,
  str::FromStr,
  sync::{
    Arc,
    Mutex,
  },
  time::Duration as StdDuration,
};

use chrono::{
  DateTime,
  Duration,
  Utc,
};
use membank_application::{
  error::AppError,
  events::{
    OutboxEvent,
    OutboxEventKind,
  },
  ports::{
    Clock,
    SystemClock,
    TransactionContext,
    UnitOfWork,
  },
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
    finance_service::{
      DistributeDividendsCommand,
      FinanceService,
      IssueSecuredLoanCommand,
      LiquidateLoanCommand,
      OpenDepositCommand,
    },
    payment_service::{
      CreatePaymentIntentCommand,
      DelegatedDebitCommand,
      PaymentService,
    },
    tick_service::{
      DepositTickOutcome,
      SubscriptionTickOutcome,
      TickService,
    },
    trade_service::TradeService,
    transfer_service::{
      TransferCommand,
      TransferService,
    },
  },
};
use membank_data::{
  PgOutboxQueue,
  PgSearchRepository,
  PgUnitOfWork,
  SearchDocument,
  run_migrations,
};
use membank_domain::{
  entity::{
    core::photo::PhotoId,
    economic::{
      allowance::SpendingAllowance,
      currency::{
        Currency,
        MonetaryRegime,
      },
      ledger::{
        LedgerTransaction,
        LedgerTransactionKind,
      },
      payment_intent::CaptureMode,
      tax::{
        TaxPolicy,
        TaxRates,
      },
      transfer_note::TransferNoteType,
      wallet::{
        Wallet,
        WalletError,
        WalletKind,
      },
    },
    exchange::{
      liquidity_pool::LiquidityPool,
      order_book::{
        MarketPair,
        Order,
        OrderSide,
        OrderStatus,
      },
    },
    finance::{
      bank::{
        BankProfile,
        BankStatus,
      },
      deposit::DepositKind,
      loan::LoanStatus,
      security::EquityShare,
    },
    macro_econ::{
      analytics::{
        CandleInterval,
        MarketCandle,
      },
      demographics::StateDemographics,
    },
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
      resource_node::ResourceNode,
      service_contract::ServiceContract,
      subscription::Subscription,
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
    rate::{
      AnnualPercentageRate,
      BasisPoints,
    },
  },
};
use rust_decimal::Decimal;
use sqlx::{
  PgPool,
  postgres::{
    PgListener,
    PgPoolOptions,
  },
};
use uuid::Uuid;

fn dec(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

#[derive(Clone)]
struct ManualClock
{
  now: Arc<Mutex<DateTime<Utc>>>,
}

impl ManualClock
{
  fn new(now: DateTime<Utc>) -> Self { Self { now: Arc::new(Mutex::new(now)) } }

  fn advance(&self, delta: Duration) { *self.now.lock().unwrap() += delta; }
}

impl Clock for ManualClock
{
  fn now(&self) -> DateTime<Utc> { *self.now.lock().unwrap() }
}

async fn setup_pg() -> PgPool
{
  let url =
    env::var("DATABASE_URL").expect("DATABASE_URL must be set to run PostgreSQL integration tests");
  let pool = PgPoolOptions::new().max_connections(16)
                                 .connect(&url)
                                 .await
                                 .expect("failed to connect to PostgreSQL");
  run_migrations(&pool).await.expect("migrations failed");

  // Чистим все доменные и служебные таблицы между тестами для полной детерминированности
  sqlx::query(
              "TRUNCATE TABLE \
       webhook_deliveries, outbox_events, idempotency_keys, payment_intents, \
       spending_allowances, merchant_configs, admin_audit_log, \
       transfer_notes, ledger_entries, ledger_transactions, holds, \
       tax_policies, union_economic_profiles, \
       liquidity_pools, order_books, listings, auctions, direct_swaps, \
       craft_jobs, resource_nodes, item_instances, inventory_items, blueprints, categories, \
       service_contracts, subscriptions, \
       deposits, loans, credit_scores, bank_profiles, equity_shares, bonds, \
       state_demographics, macro_snapshots, account_net_worth_snapshots, \
       market_candles, game_calendar_ticks, contract_tick_log, search_index, \
       currency_rate_history, wallets, currencies, photos, settings \
     RESTART IDENTITY CASCADE",
  ).execute(&pool)
   .await
   .expect("failed to truncate tables");

  // Базовая валюта Левро (MLC)
  let uow = PgUnitOfWork::new(pool.clone());
  let mut tx = uow.begin().await.unwrap();
  let mlc = Currency::new(CurrencyCode::leuro(),
                          "Левро".into(),
                          Decimal::ONE,
                          AccountId::SYSTEM,
                          None).unwrap();
  tx.save_currency(&mlc).await.unwrap();
  tx.commit().await.unwrap();

  pool
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn migration_wallet_transfer_with_tax_and_realtime_outbox_notify_trigger()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let mlc = CurrencyCode::leuro();

  // 1. Подписываемся на триггер PostgreSQL `trg_outbox_events_notify` (`NOTIFY outbox_new`)
  let mut listener = PgListener::connect_with(&pool).await
                                                    .expect("failed to connect PgListener");
  listener.listen("outbox_new")
          .await
          .expect("failed to LISTEN outbox_new");

  // 2. Создаём кошельки и налоговую политику (НДС 5%)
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

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_wallet(&buyer_w).await.unwrap();
    tx.save_wallet(&seller_w).await.unwrap();
    tx.save_wallet(&treasury_w).await.unwrap();
    tx.save_tax_policy(&policy).await.unwrap();
    tx.commit().await.unwrap();
  }

  // 3. Выполняем перевод с налогом через TransferService
  let svc = TransferService::new(uow.clone(), SystemClock);
  let receipt = svc.transfer(TransferCommand { actor_id: buyer,
                                               sender_wallet_id: buyer_w.id,
                                               receiver_wallet_id: seller_w.id,
                                               amount: Money::new(dec("1000"), mlc.clone()),
                                               note_type: TransferNoteType::Buying,
                                               tax_jurisdiction_id: Some(state),
                                               treasury_wallet_id: Some(treasury_w.id),
                                               description: Some("Покупка партии мемов".into()) })
                   .await
                   .expect("transfer with sales tax failed");

  assert_eq!(receipt.tax_withheld.amount, dec("50"));
  assert_eq!(receipt.net_transferred.amount, dec("950"));

  // 4. Проверяем, что триггер PostgreSQL мгновенно отправил NOTIFY с UUID события из outbox_events
  let notification = tokio::time::timeout(StdDuration::from_secs(3), listener.recv())
    .await
    .expect("timed out waiting for NOTIFY outbox_new")
    .expect("PgListener recv failed");
  assert_eq!(notification.channel(), "outbox_new");

  let outbox_id: Uuid = sqlx::query_scalar("SELECT id FROM outbox_events").fetch_one(&pool)
                                                                          .await
                                                                          .unwrap();
  assert_eq!(notification.payload(), outbox_id.to_string());

  // 5. Проверяем балансы, проводки двойной бухгалтерии (сумма = 0) и transfer_notes
  let mut verify_tx = uow.begin().await.unwrap();
  assert_eq!(verify_tx.get_wallet_for_update(buyer_w.id)
                      .await
                      .unwrap()
                      .unwrap()
                      .available
                      .amount,
             dec("0"));
  assert_eq!(verify_tx.get_wallet_for_update(seller_w.id)
                      .await
                      .unwrap()
                      .unwrap()
                      .available
                      .amount,
             dec("950"));
  assert_eq!(verify_tx.get_wallet_for_update(treasury_w.id)
                      .await
                      .unwrap()
                      .unwrap()
                      .available
                      .amount,
             dec("50"));
  drop(verify_tx);

  let (debit_cnt, credit_cnt): (i64, i64) = sqlx::query_as(
                                                           "SELECT \
       COUNT(*) FILTER (WHERE direction = 'Debit'), \
       COUNT(*) FILTER (WHERE direction = 'Credit') \
     FROM ledger_entries",
  ).fetch_one(&pool)
                                            .await
                                            .unwrap();
  let note_types: Vec<String> =
    sqlx::query_scalar("SELECT note_type FROM transfer_notes ORDER BY note_type ASC")
      .fetch_all(&pool)
      .await
      .unwrap();
  assert_eq!(debit_cnt, 1);
  assert_eq!(credit_cnt, 2);
  assert_eq!(note_types, vec!["Buying", "Tax"]);

  // 6. Повторный перевод при пустом кошельке обязан вернуть ошибку и ничего не записать в БД
  let err = svc.transfer(TransferCommand { actor_id: buyer,
                                           sender_wallet_id: buyer_w.id,
                                           receiver_wallet_id: seller_w.id,
                                           amount: Money::new(dec("10"), mlc),
                                           note_type: TransferNoteType::Personal,
                                           tax_jurisdiction_id: None,
                                           treasury_wallet_id: None,
                                           description: None })
               .await
               .unwrap_err();
  assert!(matches!(err, AppError::Wallet(WalletError::InsufficientFunds { .. })));

  let outbox_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox_events").fetch_one(&pool)
                                                                                .await
                                                                                .unwrap();
  assert_eq!(outbox_cnt, 1);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn rollback_on_drop_keeps_wallets_ledger_outbox_and_search_clean()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let mlc = CurrencyCode::leuro();

  let alice = AccountId::new(1);
  let bob = AccountId::new(2);
  let w_alice = Wallet::new(alice,
                            Money::new(dec("500"), mlc.clone()),
                            "Алиса".into(),
                            None).unwrap();
  let w_bob = Wallet::new(bob, Money::zero(mlc.clone()), "Боб".into(), None).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_wallet(&w_alice).await.unwrap();
    tx.save_wallet(&w_bob).await.unwrap();
    tx.commit().await.unwrap();
  }

  // Открываем транзакцию, меняем кошельки, пишем ledger, outbox и search_index — и НЕ вызываем commit()!
  {
    let mut tx = uow.begin().await.unwrap();
    let mut locked = tx.get_wallets_for_update(&[w_alice.id, w_bob.id])
                       .await
                       .unwrap();
    for w in &mut locked
    {
      if w.id == w_alice.id
      {
        w.withdraw(&Money::new(dec("200"), mlc.clone())).unwrap();
      }
      else
      {
        w.deposit(&Money::new(dec("200"), mlc.clone())).unwrap();
      }
      tx.save_wallet(w).await.unwrap();
    }

    let ltx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Transfer,
                                                 alice,
                                                 bob,
                                                 AssetLot::money(Money::new(dec("200"),
                                                                            mlc.clone())).unwrap(),
                                                 None,
                                                 None,
                                                 Some("Rolled back".into())).unwrap();
    tx.append_ledger_tx(&ltx).await.unwrap();
    tx.append_outbox_event(&OutboxEvent::new(
      OutboxEventKind::TransferCompleted {
        tx_id: ltx.id,
        sender_wallet_id: w_alice.id,
        receiver_wallet_id: w_bob.id,
        amount: Money::new(dec("200"), mlc),
      },
      None,
    ))
    .await
    .unwrap();

    PgSearchRepository::upsert_in_tx(tx.conn(),
                                     &SearchDocument { entity_type: "account".into(),
                                                       entity_id: "999".into(),
                                                       title: "Призрак".into(),
                                                       subtitle: None,
                                                       body: None,
                                                       icon_id: None,
                                                       popularity: 1. }).await
                                                                        .unwrap();
    // Drop без commit() -> PostgreSQL обязан откатить всё!
  }

  let mut verify_tx = uow.begin().await.unwrap();
  let a_after = verify_tx.get_wallet_for_update(w_alice.id)
                         .await
                         .unwrap()
                         .unwrap();
  let b_after = verify_tx.get_wallet_for_update(w_bob.id)
                         .await
                         .unwrap()
                         .unwrap();
  assert_eq!(a_after.available.amount, dec("500"));
  assert_eq!(b_after.available.amount, dec("0"));

  let ledger_cnt: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions").fetch_one(&pool)
                                                                  .await
                                                                  .unwrap();
  let outbox_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox_events").fetch_one(&pool)
                                                                                .await
                                                                                .unwrap();
  let search_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM search_index").fetch_one(&pool)
                                                                               .await
                                                                               .unwrap();
  assert_eq!(ledger_cnt, 0);
  assert_eq!(outbox_cnt, 0);
  assert_eq!(search_cnt, 0);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn concurrent_opposite_transfers_never_deadlock_and_conserve_total_balance()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let mlc = CurrencyCode::leuro();

  let alice = AccountId::new(10);
  let bob = AccountId::new(20);
  let w_a = Wallet::new(alice,
                        Money::new(dec("1000"), mlc.clone()),
                        "Алиса".into(),
                        None).unwrap();
  let w_b = Wallet::new(bob,
                        Money::new(dec("1000"), mlc.clone()),
                        "Боб".into(),
                        None).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_wallet(&w_a).await.unwrap();
    tx.save_wallet(&w_b).await.unwrap();
    tx.commit().await.unwrap();
  }

  let svc = Arc::new(TransferService::new(uow.clone(), SystemClock));
  let mut handles = Vec::new();

  // 20 одновременных встречных переводов (10 A->B и 10 B->A)
  for i in 0..20
  {
    let svc_c = Arc::clone(&svc);
    let (actor, from, to) = if i % 2 == 0
    {
      (alice, w_a.id, w_b.id)
    }
    else
    {
      (bob, w_b.id, w_a.id)
    };
    let mlc_c = mlc.clone();

    handles.push(tokio::spawn(async move {
                   svc_c.transfer(TransferCommand { actor_id: actor,
                                                    sender_wallet_id: from,
                                                    receiver_wallet_id: to,
                                                    amount: Money::new(dec("10"), mlc_c),
                                                    note_type: TransferNoteType::Personal,
                                                    tax_jurisdiction_id: None,
                                                    treasury_wallet_id: None,
                                                    description: Some(format!("concurrent-{i}")) })
                        .await
                 }));
  }

  for h in handles
  {
    h.await
     .expect("task panicked")
     .expect("deadlock or transfer error occurred under concurrency");
  }

  let mut tx = uow.begin().await.unwrap();
  let final_a = tx.get_wallet_for_update(w_a.id).await.unwrap().unwrap();
  let final_b = tx.get_wallet_for_update(w_b.id).await.unwrap().unwrap();
  assert_eq!(final_a.available.amount, dec("1000"));
  assert_eq!(final_b.available.amount, dec("1000"));

  let ledger_cnt: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions").fetch_one(&pool)
                                                                  .await
                                                                  .unwrap();
  assert_eq!(ledger_cnt, 20);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn db_check_constraints_payments_outbox_skip_locked_candles_and_search()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let now = Utc::now();
  let mlc = CurrencyCode::leuro();

  // 1. DB CHECK constraint blocks negative wallet balance & ReserveVault delegated debit
  let neg_res = sqlx::query(
    "INSERT INTO wallets (id, owner_id, currency_code, available, held, kind, allow_delegated_debit, name) \
     VALUES ($1, 1, 'MLC', -5, 0, 'Standard', FALSE, 'BadWallet')",
  )
  .bind(Uuid::now_v7())
  .execute(&pool)
  .await;
  assert!(neg_res.is_err(),
          "CHECK (available >= 0) must reject negative balance");

  let reserve_auto_res = sqlx::query(
    "INSERT INTO wallets (id, owner_id, currency_code, available, held, kind, allow_delegated_debit, name) \
     VALUES ($1, 1, 'MLC', 0, 0, 'ReserveVault', TRUE, 'BadReserve')",
  )
  .bind(Uuid::now_v7())
  .execute(&pool)
  .await;
  assert!(reserve_auto_res.is_err(),
          "chk_reserve_no_delegated_debit must reject ReserveVault with allow_delegated_debit=TRUE");

  // 2. Auto-wallet delegated debit + Idempotency-Key + PaymentIntent Hold/Capture + Outbox SKIP LOCKED
  let player = AccountId::new(1);
  let shop = AccountId::new(2);
  let bot_app = AppClientId::try_from("pg-shop-bot").unwrap();

  let auto_w = Wallet::new_auto_wallet(player,
                                       Money::new(dec("100"), mlc.clone()),
                                       "Авто".into(),
                                       None).unwrap();
  let shop_w = Wallet::new(shop, Money::zero(mlc.clone()), "Магазин".into(), None).unwrap();
  let allowance = SpendingAllowance::new(&auto_w,
                                         bot_app.clone(),
                                         Some(shop),
                                         dec("50"),
                                         dec("100"),
                                         1,
                                         None,
                                         false,
                                         None).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_wallet(&auto_w).await.unwrap();
    tx.save_wallet(&shop_w).await.unwrap();
    tx.save_allowance(&allowance).await.unwrap();
    tx.commit().await.unwrap();
  }

  let pay_svc = PaymentService::new(uow.clone(), SystemClock);
  let debit_cmd = DelegatedDebitCommand { app_id: bot_app.clone(),
                                          allowance_id: allowance.id,
                                          recipient_wallet_id: shop_w.id,
                                          amount: Money::new(dec("25"), mlc.clone()),
                                          idempotency_key: "pg-idem-1".into(),
                                          description: Some("Покупка".into()) };

  let r1 = pay_svc.debit_via_allowance(debit_cmd.clone())
                  .await
                  .unwrap();
  let r2 = pay_svc.debit_via_allowance(debit_cmd).await.unwrap();
  assert!(!r1.replayed);
  assert!(r2.replayed);
  assert_eq!(r1.ledger_tx_id, r2.ledger_tx_id);

  // Outbox SKIP LOCKED: two concurrent workers claim -> only one gets the event
  let outbox = PgOutboxQueue::new(pool.clone());
  let (b1, b2) = tokio::join!(outbox.claim_pending_batch("w1", 10, 60),
                              outbox.claim_pending_batch("w2", 10, 60));
  let b1 = b1.unwrap();
  let b2 = b2.unwrap();
  assert_eq!(b1.len() + b2.len(), 1);

  let claimed_id = b1.first().or_else(|| b2.first()).unwrap().id;
  outbox.schedule_retry_or_dlq(claimed_id, Utc::now(), "boom", 1)
        .await
        .unwrap();
  assert!(outbox.retry_dead_letter(claimed_id.0).await.unwrap());
  let reclaimed = outbox.claim_pending_batch("w3", 10, 60).await.unwrap();
  assert_eq!(reclaimed.len(), 1);
  outbox.mark_delivered(claimed_id).await.unwrap();

  // PaymentIntent Hold -> Authorize -> Capture
  let intent_cmd = CreatePaymentIntentCommand { app_id: bot_app.clone(),
                                                merchant_id: shop,
                                                lot:
                                                  AssetLot::money(Money::new(dec("40"),
                                                                             mlc.clone())).unwrap(),
                                                capture_mode: CaptureMode::Hold,
                                                idempotency_key: "pg-order-77".into(),
                                                description: Some("Заказ #77".into()),
                                                expires_at: now + Duration::hours(1) };
  let i1 = pay_svc.create_payment_intent(intent_cmd.clone())
                  .await
                  .unwrap();
  let i2 = pay_svc.create_payment_intent(intent_cmd).await.unwrap();
  assert_eq!(i1.id, i2.id);

  pay_svc.authorize_intent_hold(i1.id, player, auto_w.id)
         .await
         .unwrap();
  pay_svc.capture_intent_hold(i1.id, &bot_app, auto_w.id, shop_w.id)
         .await
         .unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    let aw = tx.get_wallet_for_update(auto_w.id).await.unwrap().unwrap();
    let sw = tx.get_wallet_for_update(shop_w.id).await.unwrap().unwrap();
    assert_eq!(aw.available.amount, dec("35")); // 100 - 25 - 40
    assert_eq!(aw.held.amount, dec("0"));
    assert_eq!(sw.available.amount, dec("65")); // 25 + 40
  }

  // 3. MarketCandle UPSERT merges OHLCV atomically
  let kek = CurrencyCode::try_from("KEK").unwrap();
  let pair = MarketPair::new(AssetId::Currency(kek), AssetId::Currency(mlc)).unwrap();
  let bucket = Utc::now();

  {
    let mut tx = uow.begin().await.unwrap();
    let c1 = MarketCandle::new(pair.clone(),
                               CandleInterval::Day1,
                               bucket,
                               dec("1.20"),
                               dec("10"),
                               dec("12"),
                               Some(dec("1.00")));
    let c2 = MarketCandle::new(pair,
                               CandleInterval::Day1,
                               bucket,
                               dec("1.50"),
                               dec("20"),
                               dec("30"),
                               Some(dec("1.05")));
    tx.upsert_candle(&c1).await.unwrap();
    tx.upsert_candle(&c2).await.unwrap();
    tx.commit().await.unwrap();
  }

  let (open, high, close, vol): (Decimal, Decimal, Decimal, Decimal) =
    sqlx::query_as("SELECT open_price, high_price, close_price, volume_base FROM market_candles")
      .fetch_one(&pool)
      .await
      .unwrap();
  assert_eq!(open, dec("1.20"));
  assert_eq!(high, dec("1.50"));
  assert_eq!(close, dec("1.50"));
  assert_eq!(vol, dec("30"));

  // 4. Omni-Search (Russian stemming + pg_trgm typo tolerance + entity_type filter)
  let search = PgSearchRepository::new(pool.clone());
  search.upsert_document(&SearchDocument { entity_type: "state".into(),
                                           entity_id: "100".into(),
                                           title: "Ловушкинск".into(),
                                           subtitle: Some("Государство".into()),
                                           body: Some("Закон о налогах и торговле".into()),
                                           icon_id: None,
                                           popularity: 100. })
        .await
        .unwrap();

  let typo_hits = search.search("Ловушкнск", None, 5).await.unwrap();
  assert_eq!(typo_hits.len(), 1);
  assert_eq!(typo_hits[0].title, "Ловушкинск");

  let morph_hits = search.search("налоги", None, 5).await.unwrap();
  assert_eq!(morph_hits.len(), 1);
  assert_eq!(morph_hits[0].entity_id, "100");

  let trade_morph_hits = search.search("торговля", None, 5).await.unwrap();
  assert_eq!(trade_morph_hits.len(), 1);
  assert_eq!(trade_morph_hits[0].entity_id, "100");

  let filtered_empty = search.search("Ловушкинск", Some(&["currency".into()]), 5)
                             .await
                             .unwrap();
  assert!(filtered_empty.is_empty());

  let filtered_hit = search.search("Ловушкинск", Some(&["state".into()]), 5)
                           .await
                           .unwrap();
  assert_eq!(filtered_hit.len(), 1);

  // Validate WalletKind::ReserveVault created safely with allow_delegated_debit=false
  let safe_res = Wallet::new_with_kind(player,
                                       Money::zero(CurrencyCode::leuro()),
                                       WalletKind::ReserveVault,
                                       false,
                                       "Резерв".into(),
                                       None).unwrap();
  let mut tx = uow.begin().await.unwrap();
  tx.save_wallet(&safe_res).await.unwrap();
  tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn exchange_mint_dilution_amm_swap_and_order_book_on_postgres()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let clock = ManualClock::new(Utc::now());
  let mlc = CurrencyCode::leuro();
  let kek = CurrencyCode::try_from("KEK").unwrap();

  let state = AccountId::new(10);
  let trader = AccountId::new(20);
  let maker = AccountId::new(30);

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

  let mut amm = LiquidityPool::new(AssetId::Currency(kek.clone()),
                                   AssetId::Currency(mlc.clone()),
                                   BasisPoints::new(30).unwrap()).unwrap();
  amm.add_liquidity(state, dec("1000"), dec("1000")).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_currency(&kek_curr).await.unwrap();
    tx.save_wallet(&state_kek_w).await.unwrap();
    tx.save_wallet(&trader_kek_w).await.unwrap();
    tx.save_wallet(&trader_mlc_w).await.unwrap();
    tx.save_liquidity_pool(&amm).await.unwrap();
    tx.commit().await.unwrap();
  }

  let svc = ExchangeService::new(uow.clone(), clock);

  // 1. Эмиссия с размытием курса (1000 -> 2000 KEK, курс 1.0 -> 0.5)
  let hist = svc.mint_currency(MintCurrencyCommand { actor_id: state,
                                                     currency_code: kek.clone(),
                                                     amount: dec("1000"),
                                                     target_wallet_id: state_kek_w.id,
                                                     reserve_prices_in_mlc: BTreeMap::new(),
                                                     turnover_mlc_12d: Decimal::ZERO,
                                                     trust_alpha: dec("0.1") })
                .await
                .unwrap();
  assert_eq!(hist.exchange_rate_to_leuro, dec("0.5"));

  // 2. AMM-обмен KEK -> MLC с записью свечи
  let quote =
    svc.swap_currency_in_pool(AmmCurrencySwapCommand { trader_id: trader,
                                                       pool_id: amm.id,
                                                       input_wallet_id: trader_kek_w.id,
                                                       output_wallet_id: trader_mlc_w.id,
                                                       amount_in: dec("100"),
                                                       min_amount_out: dec("90") })
       .await
       .unwrap();

  // 3. Биржевой стакан OrderBook (лимитный sell + пересекающий buy -> исполнение + VWAP свеча)
  let pair = MarketPair::new(AssetId::Currency(kek), AssetId::Currency(mlc)).unwrap();
  let sell =
    Order::new_limit(maker, pair.clone(), OrderSide::Sell, dec("0.55"), dec("50")).unwrap();
  let (sell_res, exec0) = svc.place_order(sell).await.unwrap();
  assert_eq!(sell_res.status, OrderStatus::Open);
  assert!(exec0.is_empty());

  let buy = Order::new_limit(trader, pair.clone(), OrderSide::Buy, dec("0.60"), dec("30")).unwrap();
  let (buy_res, exec1) = svc.place_order(buy).await.unwrap();
  assert_eq!(buy_res.status, OrderStatus::Filled);
  assert_eq!(exec1.len(), 1);
  assert_eq!(exec1[0].price, dec("0.55"));

  {
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(tx.get_wallet_for_update(state_kek_w.id)
                 .await
                 .unwrap()
                 .unwrap()
                 .available
                 .amount,
               dec("1000"));
    assert_eq!(tx.get_wallet_for_update(trader_kek_w.id)
                 .await
                 .unwrap()
                 .unwrap()
                 .available
                 .amount,
               dec("400"));
    assert_eq!(tx.get_wallet_for_update(trader_mlc_w.id)
                 .await
                 .unwrap()
                 .unwrap()
                 .available
                 .amount,
               quote.amount_out);
    assert!(tx.get_order_book(&pair).await.unwrap().is_some());
  }

  let rate_hist_cnt: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM currency_rate_history").fetch_one(&pool)
                                                                    .await
                                                                    .unwrap();
  let candle_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM market_candles").fetch_one(&pool)
                                                                                 .await
                                                                                 .unwrap();
  let ledger_cnt: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions").fetch_one(&pool)
                                                                  .await
                                                                  .unwrap();
  assert_eq!(rate_hist_cnt, 1);
  assert_eq!(candle_cnt, 1); // AMM swap и OrderBook trade агрегируются в одну дневную свечу пары
  assert_eq!(ledger_cnt, 2);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn crafting_full_lifecycle_on_postgres()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let start_time = Utc::now();
  let clock = ManualClock::new(start_time);
  let mlc = CurrencyCode::leuro();

  let patent_owner = AccountId::new(1);
  let producer = AccountId::new(2);

  let iron_bp = BlueprintItem::new("Железо".into(),
                                   "Сырьё".into(),
                                   PhotoId(Uuid::now_v7()),
                                   QuantityType::Weight(dec("1")));
  let coal_bp = BlueprintItem::new("Уголь".into(),
                                   "Топливо".into(),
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
  // Два ингредиента в обратном порядке (проверяем детерминированную сортировку блокировок)
  gear_bp.craft_info =
    Some(CraftInfo { crafting_station_id: Some(lathe_bp.id),
                     station_wear: 10,
                     crafting_time: 60,
                     recipe: vec![Ingredient { blueprint_id: coal_bp.id,
                                               amount: QuantityType::Weight(dec("1")) },
                                  Ingredient { blueprint_id: iron_bp.id,
                                               amount: QuantityType::Weight(dec("2")) },] });

  let lathe = ItemInstance::new(lathe_bp.id, producer, producer, 50, None).unwrap();
  let iron_stock =
    InventoryItem::new(iron_bp.id, producer, QuantityType::Weight(dec("20"))).unwrap();
  let coal_stock =
    InventoryItem::new(coal_bp.id, producer, QuantityType::Weight(dec("10"))).unwrap();
  let prod_w = Wallet::new(producer,
                           Money::new(dec("100"), mlc.clone()),
                           "Завод".into(),
                           None).unwrap();
  let owner_w = Wallet::new(patent_owner, Money::zero(mlc), "Изобретатель".into(), None).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_blueprint(&iron_bp).await.unwrap();
    tx.save_blueprint(&coal_bp).await.unwrap();
    tx.save_blueprint(&lathe_bp).await.unwrap();
    tx.save_blueprint(&gear_bp).await.unwrap();
    tx.save_item_instance(&lathe).await.unwrap();
    tx.save_inventory_item(&iron_stock).await.unwrap();
    tx.save_inventory_item(&coal_stock).await.unwrap();
    tx.save_wallet(&prod_w).await.unwrap();
    tx.save_wallet(&owner_w).await.unwrap();
    tx.commit().await.unwrap();
  }

  let svc = CraftingService::new(uow.clone(), clock.clone());

  let job = svc.start_craft(StartCraftCommand { producer_id: producer,
                                                blueprint_id: gear_bp.id,
                                                batch_count: 5,
                                                station_instance_id: Some(lathe.id),
                                                producer_royalty_wallet_id: Some(prod_w.id) })
               .await
               .unwrap();

  clock.advance(Duration::seconds(100));
  let early =
    svc.complete_craft(CompleteCraftCommand { job_id: job.id,
                                              producer_royalty_wallet_id: Some(prod_w.id),
                                              patent_owner_wallet_id: Some(owner_w.id) })
       .await
       .unwrap_err();
  assert!(matches!(early, AppError::CraftJob(CraftJobError::NotReadyYet { .. })));

  clock.advance(Duration::seconds(200));
  let res = svc.complete_craft(CompleteCraftCommand { job_id: job.id,
                                                      producer_royalty_wallet_id:
                                                        Some(prod_w.id),
                                                      patent_owner_wallet_id: Some(owner_w.id) })
               .await
               .unwrap();
  assert_eq!(res.stacked_quantity, Some(QuantityType::Pieces(5)));

  let mut tx = uow.begin().await.unwrap();
  assert_eq!(tx.get_item_instance(lathe.id)
               .await
               .unwrap()
               .unwrap()
               .condition(),
             ItemCondition::Broken);
  assert_eq!(tx.get_wallet_for_update(owner_w.id)
               .await
               .unwrap()
               .unwrap()
               .available
               .amount,
             dec("12.5"));
  assert_eq!(tx.get_wallet_for_update(prod_w.id)
               .await
               .unwrap()
               .unwrap()
               .available
               .amount,
             dec("87.5"));
  assert_eq!(tx.get_inventory_item(producer, iron_bp.id)
               .await
               .unwrap()
               .unwrap()
               .available,
             QuantityType::Weight(dec("10")));
  assert_eq!(tx.get_inventory_item(producer, coal_bp.id)
               .await
               .unwrap()
               .unwrap()
               .available,
             QuantityType::Weight(dec("5")));
  assert_eq!(tx.get_inventory_item(producer, gear_bp.id)
               .await
               .unwrap()
               .unwrap()
               .available,
             QuantityType::Pieces(5));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn finance_deposits_insolvency_loans_repay_liquidate_and_dividends_on_postgres()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let clock = ManualClock::new(Utc::now());
  let mlc = CurrencyCode::leuro();

  let regulator = AccountId::new(1);
  let bank_id = AccountId::new(100);
  let depositor = AccountId::new(200);
  let borrower = AccountId::new(201);
  let corp = AccountId::new(300);

  let bank_profile = BankProfile::new(bank_id,
                                      regulator,
                                      dec("5000"),
                                      BasisPoints::new(2000).unwrap(),
                                      Some(dec("1000"))).unwrap();

  let depositor_w = Wallet::new(depositor,
                                Money::new(dec("1000"), mlc.clone()),
                                "Вкладчик".into(),
                                None).unwrap();
  let bank_op_w = Wallet::new(bank_id,
                              Money::new(dec("3015"), mlc.clone()),
                              "Оперсчёт банка".into(),
                              None).unwrap();
  let bank_res_w = Wallet::new_with_kind(bank_id,
                                         Money::zero(mlc.clone()),
                                         WalletKind::BankMandatoryReserve,
                                         false,
                                         "Обяз. резерв".into(),
                                         None).unwrap();
  let borrower_w = Wallet::new(borrower,
                               Money::new(dec("3500"), mlc.clone()),
                               "Заёмщик".into(),
                               None).unwrap();
  let corp_w = Wallet::new(corp,
                           Money::new(dec("2000"), mlc.clone()),
                           "Корпорация".into(),
                           None).unwrap();
  let treasury_w = Wallet::new(regulator, Money::zero(mlc.clone()), "Казна".into(), None).unwrap();

  let policy = TaxPolicy::new(regulator,
                              regulator,
                              TaxRates { dividend_tax: BasisPoints::new(1000).unwrap(),
                                         ..Default::default() },
                              BasisPoints::new(5000).unwrap()).unwrap();

  let mut holders = BTreeMap::new();
  holders.insert(bank_id, 800);
  holders.insert(borrower, 200);
  let share = EquityShare::new_ipo(corp, "GAZMEM".into(), "ГазМем".into(), true, holders).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_bank_profile(&bank_profile).await.unwrap();
    tx.save_wallet(&depositor_w).await.unwrap();
    tx.save_wallet(&bank_op_w).await.unwrap();
    tx.save_wallet(&bank_res_w).await.unwrap();
    tx.save_wallet(&borrower_w).await.unwrap();
    tx.save_wallet(&corp_w).await.unwrap();
    tx.save_wallet(&treasury_w).await.unwrap();
    tx.save_tax_policy(&policy).await.unwrap();
    tx.save_equity_share(&share).await.unwrap();
    tx.commit().await.unwrap();
  }

  let fin = FinanceService::new(uow.clone(), clock.clone());
  let tick = TickService::new(uow.clone(), clock);

  // 1. Вклад 1000 MLC -> 200 в резерв, 800 на оперсчёт; тик месяца 1 идемпотентен
  let deposit =
    fin.open_deposit(OpenDepositCommand { bank_id,
                                          depositor_id: depositor,
                                          depositor_wallet_id: depositor_w.id,
                                          bank_operational_wallet_id: bank_op_w.id,
                                          bank_reserve_wallet_id: bank_res_w.id,
                                          principal: Money::new(dec("1000"), mlc.clone()),
                                          principal_value_in_mlc: dec("1000"),
                                          apr:
                                            AnnualPercentageRate::from_percent(dec("12")).unwrap(),
                                          kind: DepositKind::Demand,
                                          capitalize_interest: false })
       .await
       .unwrap();

  let out1 = tick.process_deposit_monthly_tick(deposit.id, 1, bank_op_w.id, depositor_w.id)
                 .await
                 .unwrap();
  assert_eq!(out1,
             DepositTickOutcome::InterestPaid(Money::new(dec("10"), mlc.clone())));

  let out1_replay = tick.process_deposit_monthly_tick(deposit.id, 1, bank_op_w.id, depositor_w.id)
                        .await;
  assert!(matches!(out1_replay, Err(AppError::Deposit(_))));

  // 2. Залоговый кредит #1 -> полное погашение (loans -> holds -> wallets ASC + рост CreditScore)
  let loan_good = fin
    .issue_secured_loan(IssueSecuredLoanCommand {
      lender_id: bank_id,
      borrower_id: borrower,
      lender_wallet_id: bank_op_w.id,
      borrower_wallet_id: borrower_w.id,
      collateral_wallet_id: borrower_w.id,
      principal: Money::new(dec("500"), mlc.clone()),
      collateral_amount: Money::new(dec("700"), mlc.clone()),
      apr: AnnualPercentageRate::from_percent(dec("12")).unwrap(),
      term_game_months: 6,
      max_missed_payments: 3,
      liquidation_ltv_bps: BasisPoints::new(8500).unwrap(),
    })
    .await
    .unwrap();

  let change = fin.repay_loan(loan_good.id,
                              borrower,
                              borrower_w.id,
                              bank_op_w.id,
                              Some(borrower_w.id),
                              Money::new(dec("500"), mlc.clone()))
                  .await
                  .unwrap();
  assert_eq!(change.amount, Decimal::ZERO);

  {
    let mut tx = uow.begin().await.unwrap();
    let score_after_repay = tx.get_credit_score(borrower).await.unwrap().unwrap();
    assert!(score_after_repay.value() > 600);
    assert_eq!(tx.get_wallet_for_update(borrower_w.id)
                 .await
                 .unwrap()
                 .unwrap()
                 .held
                 .amount,
               Decimal::ZERO);
  }

  // 3. Залоговый кредит #2 -> падение залога -> автоликвидация по LTV + падение CreditScore
  let loan_bad = fin
    .issue_secured_loan(IssueSecuredLoanCommand {
      lender_id: bank_id,
      borrower_id: borrower,
      lender_wallet_id: bank_op_w.id,
      borrower_wallet_id: borrower_w.id,
      collateral_wallet_id: borrower_w.id,
      principal: Money::new(dec("1000"), mlc.clone()),
      collateral_amount: Money::new(dec("1500"), mlc.clone()),
      apr: AnnualPercentageRate::from_percent(dec("12")).unwrap(),
      term_game_months: 12,
      max_missed_payments: 3,
      liquidation_ltv_bps: BasisPoints::new(8500).unwrap(),
    })
    .await
    .unwrap();

  fin.liquidate_secured_loan(LiquidateLoanCommand { loan_id: loan_bad.id,
                                                    debt_in_mlc: dec("1000"),
                                                    collateral_value_in_mlc: dec("1100"),
                                                    borrower_collateral_wallet_id:
                                                      borrower_w.id,
                                                    lender_receive_wallet_id: bank_op_w.id })
     .await
     .unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    let l = tx.get_loan(loan_bad.id).await.unwrap().unwrap();
    assert!(matches!(l.status, LoanStatus::Liquidated { .. }));
    let score_after_liq = tx.get_credit_score(borrower).await.unwrap().unwrap();
    assert!(score_after_liq.value() < 550);
  }

  // 4. Дивиденды с удержанием 10% DividendTax в казну
  let mut sh_wallets = BTreeMap::new();
  sh_wallets.insert(bank_id, bank_op_w.id);
  sh_wallets.insert(borrower, borrower_w.id);

  let div =
    fin.distribute_dividends(DistributeDividendsCommand { security_id: share.id,
                                                          actor_id: corp,
                                                          company_wallet_id: corp_w.id,
                                                          dividend_per_share: Money::new(dec("1.5"),
                                                                                         mlc),
                                                          shareholder_wallets: sh_wallets,
                                                          tax_jurisdiction_id: Some(regulator),
                                                          treasury_wallet_id:
                                                            Some(treasury_w.id) })
       .await
       .unwrap();
  assert_eq!(div.total_gross.amount, dec("1500.0"));
  assert_eq!(div.total_tax.amount, dec("150.0"));
  assert_eq!(div.total_net.amount, dec("1350.0"));

  // 5. Обнуляем операционную ликвидность банка -> тик месяца 2 объявляет банкротство без печати денег
  sqlx::query("UPDATE wallets SET available = 5 WHERE id = $1").bind(bank_op_w.id.0)
                                                               .execute(&pool)
                                                               .await
                                                               .unwrap();

  let out2 = tick.process_deposit_monthly_tick(deposit.id, 2, bank_op_w.id, depositor_w.id)
                 .await
                 .unwrap();
  assert_eq!(out2, DepositTickOutcome::BankInsolvent);

  let mut tx = uow.begin().await.unwrap();
  assert!(matches!(tx.get_bank_profile(bank_id).await.unwrap().unwrap().status,
                   BankStatus::Insolvent { .. }));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn trade_extraction_demographics_dispute_and_subscription_on_postgres()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let now = Utc::now();
  let clock = ManualClock::new(now);
  let mlc = CurrencyCode::leuro();

  let state = AccountId::new(1);
  let miner = AccountId::new(2);
  let contractor = AccountId::new(3);
  let arbiter = AccountId::new(4);

  let ore_bp = BlueprintItem::new("Руда".into(),
                                  "Сырьё".into(),
                                  PhotoId(Uuid::now_v7()),
                                  QuantityType::Weight(dec("1")));
  let mut node = ResourceNode::new(state, ore_bp.id, "Шахта".into(), dec("1000"), None, 0).unwrap();
  node.grant_license(miner, dec("500"), BasisPoints::new(1500).unwrap(), None)
      .unwrap();

  let demo = StateDemographics::new(state, 15_000, dec("70"), vec![]).unwrap(); // 1.5 * 1.2 = 1.8x

  let miner_w = Wallet::new(miner,
                            Money::new(dec("520"), mlc.clone()),
                            "Шахтёр".into(),
                            None).unwrap();
  let contractor_w = Wallet::new(contractor,
                                 Money::zero(mlc.clone()),
                                 "Подрядчик".into(),
                                 None).unwrap();

  let contract =
    ServiceContract::new(miner,
                         contractor,
                         Some(arbiter),
                         "Аудит".into(),
                         "Проверка шахты".into(),
                         AssetLot::money(Money::new(dec("500"), mlc.clone())).unwrap(),
                         now + Duration::days(3)).unwrap();

  let sub = Subscription::new(miner,
                              contractor,
                              Money::new(dec("30"), mlc.clone()),
                              1,
                              2,
                              Some("Подписка".into())).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_blueprint(&ore_bp).await.unwrap();
    tx.save_resource_node(&node).await.unwrap();
    tx.save_state_demographics(&demo).await.unwrap();
    tx.save_wallet(&miner_w).await.unwrap();
    tx.save_wallet(&contractor_w).await.unwrap();
    tx.save_service_contract(&contract).await.unwrap();
    tx.save_subscription(&sub).await.unwrap();
    tx.commit().await.unwrap();
  }

  let trade = TradeService::new(uow.clone(), clock.clone());
  let tick = TickService::new(uow.clone(), clock.clone());

  // 1. Добыча 200 кг -> 170 кг шахтёру, 30 кг государству + сброс квоты с демографией (1800)
  let ext = trade.extract_resource(node.id, miner, dec("200"))
                 .await
                 .unwrap();
  assert_eq!(ext.producer_share, dec("170"));
  assert_eq!(ext.state_royalty_share, dec("30"));

  let reset_cap = tick.reset_resource_node_monthly(node.id, true)
                      .await
                      .unwrap();
  assert_eq!(reset_cap, dec("1800"));

  // 2. Контракт на услугу: эскроу 500 MLC -> сдача -> спор -> арбитр делит 60% / 40%
  trade.activate_service_contract(contract.id, miner_w.id)
       .await
       .unwrap();
  {
    let mut tx = uow.begin().await.unwrap();
    let mut c = tx.get_service_contract(contract.id).await.unwrap().unwrap();
    c.submit_work(contractor, now + Duration::hours(1)).unwrap();
    c.open_dispute(miner, "Частично готово".into(), now + Duration::hours(2))
     .unwrap();
    tx.save_service_contract(&c).await.unwrap();
    tx.commit().await.unwrap();
  }

  trade.resolve_service_dispute(contract.id,
                                arbiter,
                                BasisPoints::new(6000).unwrap(),
                                miner_w.id,
                                contractor_w.id)
       .await
       .unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(tx.get_wallet_for_update(miner_w.id)
                 .await
                 .unwrap()
                 .unwrap()
                 .available
                 .amount,
               dec("220"));
    assert_eq!(tx.get_wallet_for_update(contractor_w.id)
                 .await
                 .unwrap()
                 .unwrap()
                 .available
                 .amount,
               dec("300"));
  }

  // 3. Подписка 30 MLC/день: Charged -> PastDue -> Paused
  clock.advance(Duration::days(1) + Duration::seconds(1));
  let s1 = tick.process_subscription_tick(sub.id, miner_w.id, contractor_w.id)
               .await
               .unwrap();
  assert_eq!(s1,
             SubscriptionTickOutcome::Charged(Money::new(dec("30"), mlc)));

  sqlx::query("UPDATE wallets SET available = 0 WHERE id = $1").bind(miner_w.id.0)
                                                               .execute(&pool)
                                                               .await
                                                               .unwrap();

  clock.advance(Duration::days(1));
  let s2 = tick.process_subscription_tick(sub.id, miner_w.id, contractor_w.id)
               .await
               .unwrap();
  assert_eq!(s2, SubscriptionTickOutcome::PastDue { failed_attempts: 1 });

  clock.advance(Duration::days(1));
  let s3 = tick.process_subscription_tick(sub.id, miner_w.id, contractor_w.id)
               .await
               .unwrap();
  assert_eq!(s3, SubscriptionTickOutcome::Paused);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn concurrent_allowance_debits_prevent_double_spend_and_respect_period_limit()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let mlc = CurrencyCode::leuro();

  let player = AccountId::new(1);
  let shop = AccountId::new(2);
  let bot_app = AppClientId::try_from("conc-shop-bot").unwrap();

  // На кошельке 100 MLC, но лимит мандата за период = 75 MLC (хватит ровно на 3 списания по 25 MLC)
  let auto_w = Wallet::new_auto_wallet(player,
                                       Money::new(dec("100"), mlc.clone()),
                                       "Авто".into(),
                                       None).unwrap();
  let shop_w = Wallet::new(shop, Money::zero(mlc.clone()), "Магазин".into(), None).unwrap();
  let allowance = SpendingAllowance::new(&auto_w,
                                         bot_app.clone(),
                                         Some(shop),
                                         dec("30"),
                                         dec("75"),
                                         1,
                                         None,
                                         false,
                                         None).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_wallet(&auto_w).await.unwrap();
    tx.save_wallet(&shop_w).await.unwrap();
    tx.save_allowance(&allowance).await.unwrap();
    tx.commit().await.unwrap();
  }

  let svc = Arc::new(PaymentService::new(uow.clone(), SystemClock));
  let mut handles = Vec::new();

  // 10 параллельных списаний с разными Idempotency-Key -> должно пройти ровно 3, 7 отклониться
  for i in 0..10
  {
    let svc_c = Arc::clone(&svc);
    let app_c = bot_app.clone();
    let mlc_c = mlc.clone();
    handles.push(tokio::spawn(async move {
             svc_c
        .debit_via_allowance(DelegatedDebitCommand {
          app_id: app_c,
          allowance_id: allowance.id,
          recipient_wallet_id: shop_w.id,
          amount: Money::new(dec("25"), mlc_c),
          idempotency_key: format!("conc-debit-{i}"),
          description: None,
        })
        .await
           }));
  }

  let mut ok_count = 0usize;
  let mut err_count = 0usize;
  for h in handles
  {
    match h.await.expect("task panicked")
    {
      Ok(r) =>
      {
        assert!(!r.replayed);
        ok_count += 1;
      }
      Err(_) => err_count += 1,
    }
  }

  assert_eq!(ok_count, 3,
             "expected exactly 3 debits within 75 MLC period limit");
  assert_eq!(err_count, 7);

  let mut tx = uow.begin().await.unwrap();
  let final_auto = tx.get_wallet_for_update(auto_w.id).await.unwrap().unwrap();
  let final_shop = tx.get_wallet_for_update(shop_w.id).await.unwrap().unwrap();
  let final_allow = tx.get_allowance(allowance.id).await.unwrap().unwrap();
  assert_eq!(final_auto.available.amount, dec("25"));
  assert_eq!(final_shop.available.amount, dec("75"));
  assert_eq!(final_allow.spent_in_period, dec("75"));

  let ledger_cnt: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions").fetch_one(&pool)
                                                                  .await
                                                                  .unwrap();
  assert_eq!(ledger_cnt, 3);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn concurrent_loan_repay_vs_liquidate_no_deadlock_and_exactly_one_wins()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let mlc = CurrencyCode::leuro();

  let lender = AccountId::new(10);
  let borrower = AccountId::new(20);

  let fin = Arc::new(FinanceService::new(uow.clone(), SystemClock));

  // Прогоняем 5 независимых гонок (repay vs liquidate), проверяя порядок блокировок loans -> holds -> wallets ASC
  for round in 0..5
  {
    let lender_w = Wallet::new(lender,
                               Money::new(dec("2000"), mlc.clone()),
                               format!("Банк-{round}"),
                               None).unwrap();
    let borrower_w = Wallet::new(borrower,
                                 Money::new(dec("2500"), mlc.clone()),
                                 format!("Заёмщик-{round}"),
                                 None).unwrap();
    let initial_total = dec("4500");

    {
      let mut tx = uow.begin().await.unwrap();
      tx.save_wallet(&lender_w).await.unwrap();
      tx.save_wallet(&borrower_w).await.unwrap();
      tx.commit().await.unwrap();
    }

    let loan = fin
      .issue_secured_loan(IssueSecuredLoanCommand {
        lender_id: lender,
        borrower_id: borrower,
        lender_wallet_id: lender_w.id,
        borrower_wallet_id: borrower_w.id,
        collateral_wallet_id: borrower_w.id,
        principal: Money::new(dec("1000"), mlc.clone()),
        collateral_amount: Money::new(dec("1500"), mlc.clone()),
        apr: AnnualPercentageRate::from_percent(dec("12")).unwrap(),
        term_game_months: 12,
        max_missed_payments: 3,
        liquidation_ltv_bps: BasisPoints::new(8500).unwrap(),
      })
      .await
      .unwrap();

    let fin_repay = Arc::clone(&fin);
    let fin_liq = Arc::clone(&fin);
    let mlc_c = mlc.clone();

    let (repay_res, liq_res) = tokio::join!(
                                            tokio::spawn(async move {
                                              fin_repay.repay_loan(loan.id,
                                                                   borrower,
                                                                   borrower_w.id,
                                                                   lender_w.id,
                                                                   Some(borrower_w.id),
                                                                   Money::new(dec("1000"), mlc_c))
                                                       .await
                                            }),
                                            tokio::spawn(async move {
                                              fin_liq
          .liquidate_secured_loan(LiquidateLoanCommand {
            loan_id: loan.id,
            debt_in_mlc: dec("1000"),
            collateral_value_in_mlc: dec("1100"),
            borrower_collateral_wallet_id: borrower_w.id,
            lender_receive_wallet_id: lender_w.id,
          })
          .await
                                            })
    );

    let r_ok = repay_res.expect("repay panicked").is_ok();
    let l_ok = liq_res.expect("liquidate panicked").is_ok();
    assert_ne!(r_ok, l_ok,
               "exactly one of repay or liquidate must win (round {round})");

    let mut tx = uow.begin().await.unwrap();
    let lw = tx.get_wallet_for_update(lender_w.id)
               .await
               .unwrap()
               .unwrap();
    let bw = tx.get_wallet_for_update(borrower_w.id)
               .await
               .unwrap()
               .unwrap();
    assert_eq!(bw.held.amount,
               Decimal::ZERO,
               "collateral hold must be fully cleared");
    assert_eq!(lw.available.amount + bw.available.amount,
               initial_total,
               "total money supply must be strictly conserved");
  }
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn concurrent_overlapping_crafts_no_deadlock_and_station_exclusive_lock()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let producer = AccountId::new(42);

  let iron_bp = BlueprintItem::new("Железо".into(),
                                   "Сырьё".into(),
                                   PhotoId(Uuid::now_v7()),
                                   QuantityType::Weight(dec("1")));
  let coal_bp = BlueprintItem::new("Уголь".into(),
                                   "Топливо".into(),
                                   PhotoId(Uuid::now_v7()),
                                   QuantityType::Weight(dec("1")));
  let mut lathe_bp = BlueprintItem::new("Станок".into(),
                                        "Станция".into(),
                                        PhotoId(Uuid::now_v7()),
                                        QuantityType::Pieces(1));
  lathe_bp.station_properties = Some(CraftStation { max_health: 100,
                                                    repair_recipe: vec![],
                                                    max_health_decay_on_repair: 0 });

  // Рецепт A (Iron -> Coal) со станком
  let mut bp_with_station = BlueprintItem::new("Деталь-Станковая".into(),
                                               "Со станком".into(),
                                               PhotoId(Uuid::now_v7()),
                                               QuantityType::Pieces(1));
  bp_with_station.craft_info =
    Some(CraftInfo { crafting_station_id: Some(lathe_bp.id),
                     station_wear: 10,
                     crafting_time: 60,
                     recipe: vec![Ingredient { blueprint_id: iron_bp.id,
                                               amount: QuantityType::Weight(dec("1")) }] });

  // Рецепт B1 (Iron, Coal) и B2 (Coal, Iron) в противоположном порядке без станка
  let mut bp_1 = BlueprintItem::new("Сплав-1".into(),
                                    "Iron+Coal".into(),
                                    PhotoId(Uuid::now_v7()),
                                    QuantityType::Pieces(1));
  bp_1.craft_info =
    Some(CraftInfo { crafting_station_id: None,
                     station_wear: 0,
                     crafting_time: 30,
                     recipe: vec![Ingredient { blueprint_id: iron_bp.id,
                                               amount: QuantityType::Weight(dec("2")) },
                                  Ingredient { blueprint_id: coal_bp.id,
                                               amount: QuantityType::Weight(dec("2")) },] });

  let mut bp_2 = BlueprintItem::new("Сплав-2".into(),
                                    "Coal+Iron".into(),
                                    PhotoId(Uuid::now_v7()),
                                    QuantityType::Pieces(1));
  bp_2.craft_info =
    Some(CraftInfo { crafting_station_id: None,
                     station_wear: 0,
                     crafting_time: 30,
                     recipe: vec![Ingredient { blueprint_id: coal_bp.id,
                                               amount: QuantityType::Weight(dec("2")) },
                                  Ingredient { blueprint_id: iron_bp.id,
                                               amount: QuantityType::Weight(dec("2")) },] });

  let lathe = ItemInstance::new(lathe_bp.id, producer, producer, 100, None).unwrap();
  // Сырья хватит: 1 кг железа на 1 крафт со станком + 12 кг железа и 12 кг угля на 6 крафтов сплавов
  let iron_stock =
    InventoryItem::new(iron_bp.id, producer, QuantityType::Weight(dec("13"))).unwrap();
  let coal_stock =
    InventoryItem::new(coal_bp.id, producer, QuantityType::Weight(dec("12"))).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_blueprint(&iron_bp).await.unwrap();
    tx.save_blueprint(&coal_bp).await.unwrap();
    tx.save_blueprint(&lathe_bp).await.unwrap();
    tx.save_blueprint(&bp_with_station).await.unwrap();
    tx.save_blueprint(&bp_1).await.unwrap();
    tx.save_blueprint(&bp_2).await.unwrap();
    tx.save_item_instance(&lathe).await.unwrap();
    tx.save_inventory_item(&iron_stock).await.unwrap();
    tx.save_inventory_item(&coal_stock).await.unwrap();
    tx.commit().await.unwrap();
  }

  let svc = Arc::new(CraftingService::new(uow.clone(), SystemClock));

  // A. 6 параллельных попыток занять один станок -> ровно 1 успех
  let mut station_handles = Vec::new();
  for _ in 0..6
  {
    let svc_c = Arc::clone(&svc);
    station_handles.push(tokio::spawn(async move {
                           svc_c.start_craft(StartCraftCommand { producer_id: producer,
                                                                 blueprint_id:
                                                                   bp_with_station.id,
                                                                 batch_count: 1,
                                                                 station_instance_id:
                                                                   Some(lathe.id),
                                                                 producer_royalty_wallet_id:
                                                                   None })
                                .await
                         }));
  }
  let mut st_ok = 0usize;
  for h in station_handles
  {
    if h.await.expect("station craft panicked").is_ok()
    {
      st_ok += 1;
    }
  }
  assert_eq!(st_ok, 1,
             "only one concurrent craft job may lock a crafting station");

  // B. 10 параллельных крафтов с противоположным порядком ингредиентов (Iron+Coal vs Coal+Iron)
  // Осталось 12 кг железа и 12 кг угля -> ровно 6 успехов, 0 deadlock
  let mut craft_handles = Vec::new();
  for i in 0..10
  {
    let svc_c = Arc::clone(&svc);
    let target_bp = if i % 2 == 0 { bp_1.id } else { bp_2.id };
    craft_handles.push(tokio::spawn(async move {
                         svc_c.start_craft(StartCraftCommand { producer_id: producer,
                                                               blueprint_id: target_bp,
                                                               batch_count: 1,
                                                               station_instance_id: None,
                                                               producer_royalty_wallet_id: None })
                              .await
                       }));
  }
  let mut alloy_ok = 0usize;
  for h in craft_handles
  {
    if h.await.expect("alloy craft panicked").is_ok()
    {
      alloy_ok += 1;
    }
  }
  assert_eq!(alloy_ok, 6,
             "expected exactly 6 alloy crafts from 12 kg iron and 12 kg coal");

  let mut tx = uow.begin().await.unwrap();
  assert_eq!(tx.get_inventory_item(producer, iron_bp.id)
               .await
               .unwrap()
               .unwrap()
               .available,
             QuantityType::Weight(dec("0")));
  assert_eq!(tx.get_inventory_item(producer, coal_bp.id)
               .await
               .unwrap()
               .unwrap()
               .available,
             QuantityType::Weight(dec("0")));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn concurrent_currency_mints_serialize_and_commodity_backed_reserve_roundtrips()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let mlc = CurrencyCode::leuro();
  let gld = CurrencyCode::try_from("GLD").unwrap();
  let mem = CurrencyCode::try_from("MEM").unwrap();

  let state = AccountId::new(10);
  let alice = AccountId::new(11);
  let bob = AccountId::new(12);

  // 1. CommodityBacked валюта с ReserveVault из ДВУХ типов AssetId (Currency + BlueprintItem)
  let gold_bp = BlueprintItem::new("Золотой слиток".into(),
                                   "Резерв".into(),
                                   PhotoId(Uuid::now_v7()),
                                   QuantityType::Weight(dec("1")));
  let mut gold_curr = Currency::new(gld.clone(), "Голда".into(), dec("10"), state, None).unwrap();
  gold_curr.regime = MonetaryRegime::CommodityBacked { backing_asset:
                                                         AssetId::Blueprint(gold_bp.id),
                                                       units_per_currency: dec("0.1") };
  gold_curr.deposit_reserve(AssetId::Currency(mlc.clone()), dec("500"))
           .unwrap();
  gold_curr.deposit_reserve(AssetId::Blueprint(gold_bp.id), dec("50"))
           .unwrap();

  // 2. HybridFloating валюта для конкурентных mint + transfer
  let mut mem_curr = Currency::new(mem.clone(), "Мемкоин".into(), dec("1.0"), state, None).unwrap();
  mem_curr.deposit_reserve(AssetId::Currency(mlc), dec("1000"))
          .unwrap();
  mem_curr.mint(dec("1000")).unwrap();

  let state_mem_w = Wallet::new(state, Money::zero(mem.clone()), "Казна MEM".into(), None).unwrap();
  let alice_mem_w = Wallet::new(alice,
                                Money::new(dec("500"), mem.clone()),
                                "Алиса MEM".into(),
                                None).unwrap();
  let bob_mem_w = Wallet::new(bob, Money::zero(mem.clone()), "Боб MEM".into(), None).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_blueprint(&gold_bp).await.unwrap();
    tx.save_currency(&gold_curr).await.unwrap();
    tx.save_currency(&mem_curr).await.unwrap();
    tx.save_wallet(&state_mem_w).await.unwrap();
    tx.save_wallet(&alice_mem_w).await.unwrap();
    tx.save_wallet(&bob_mem_w).await.unwrap();
    tx.commit().await.unwrap();
  }

  // Проверяем lossless round-trip multi-asset ReserveVault в JSONB
  {
    let mut tx = uow.begin().await.unwrap();
    let loaded = tx.get_currency(&gld).await.unwrap().unwrap();
    assert_eq!(loaded.reserve_vault
                     .balance_of(&AssetId::Currency(CurrencyCode::leuro())),
               dec("500"));
    assert_eq!(loaded.reserve_vault
                     .balance_of(&AssetId::Blueprint(gold_bp.id)),
               dec("50"));
    assert!(matches!(loaded.regime, MonetaryRegime::CommodityBacked { .. }));
  }

  // 6 параллельных mint (+100 MEM каждый) + 6 параллельных переводов Alice -> Bob (по 10 MEM)
  let ex_svc = Arc::new(ExchangeService::new(uow.clone(), SystemClock));
  let tr_svc = Arc::new(TransferService::new(uow.clone(), SystemClock));

  let mut mint_handles = Vec::new();
  let mut tr_handles = Vec::new();
  for i in 0..6
  {
    let ex_c = Arc::clone(&ex_svc);
    let mem_c = mem.clone();
    mint_handles.push(tokio::spawn(async move {
                        ex_c.mint_currency(MintCurrencyCommand { actor_id: state,
                                                                 currency_code: mem_c,
                                                                 amount: dec("100"),
                                                                 target_wallet_id:
                                                                   state_mem_w.id,
                                                                 reserve_prices_in_mlc:
                                                                   BTreeMap::new(),
                                                                 turnover_mlc_12d: Decimal::ZERO,
                                                                 trust_alpha: dec("0.1") })
                            .await
                      }));

    let tr_c = Arc::clone(&tr_svc);
    let mem_c2 = mem.clone();
    tr_handles.push(tokio::spawn(async move {
                      tr_c.transfer(TransferCommand { actor_id: alice,
                                                      sender_wallet_id: alice_mem_w.id,
                                                      receiver_wallet_id: bob_mem_w.id,
                                                      amount: Money::new(dec("10"), mem_c2),
                                                      note_type: TransferNoteType::Personal,
                                                      tax_jurisdiction_id: None,
                                                      treasury_wallet_id: None,
                                                      description: Some(format!("tx-{i}")) })
                          .await
                    }));
  }

  for h in mint_handles
  {
    h.await.expect("mint panicked").expect("mint failed");
  }
  for h in tr_handles
  {
    h.await
     .expect("transfer panicked")
     .expect("transfer failed");
  }

  let mut tx = uow.begin().await.unwrap();
  let final_mem = tx.get_currency(&mem).await.unwrap().unwrap();
  assert_eq!(final_mem.total_supply, dec("1600"));
  assert_eq!(tx.get_wallet_for_update(state_mem_w.id)
               .await
               .unwrap()
               .unwrap()
               .available
               .amount,
             dec("600"));
  assert_eq!(tx.get_wallet_for_update(alice_mem_w.id)
               .await
               .unwrap()
               .unwrap()
               .available
               .amount,
             dec("440"));
  assert_eq!(tx.get_wallet_for_update(bob_mem_w.id)
               .await
               .unwrap()
               .unwrap()
               .available
               .amount,
             dec("60"));

  let hist_cnt: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM currency_rate_history").fetch_one(&pool)
                                                                    .await
                                                                    .unwrap();
  assert_eq!(hist_cnt, 6);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn outbox_reclaim_stale_leases_recovers_crashed_worker_event()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let outbox = PgOutboxQueue::new(pool.clone());

  // 1. Записываем событие в outbox_events
  let ev = OutboxEvent::new(
    OutboxEventKind::TransferCompleted {
      tx_id: membank_domain::entity::economic::ledger::LedgerTransactionId(Uuid::now_v7()),
      sender_wallet_id: membank_domain::entity::economic::wallet::WalletId(Uuid::now_v7()),
      receiver_wallet_id: membank_domain::entity::economic::wallet::WalletId(Uuid::now_v7()),
      amount: Money::new(dec("10"), CurrencyCode::leuro()),
    },
    None,
  );
  {
    let mut tx = uow.begin().await.unwrap();
    tx.append_outbox_event(&ev).await.unwrap();
    tx.commit().await.unwrap();
  }

  // 2. Первый воркер захватывает событие и «падает» (lease истёк 10 секунд назад)
  let claimed = outbox.claim_pending_batch("worker-crashed", 10, 60)
                      .await
                      .unwrap();
  assert_eq!(claimed.len(), 1);
  assert_eq!(claimed[0].attempts, 1);

  sqlx::query(
    "UPDATE outbox_events SET lease_expires_at = now() - interval '10 seconds' WHERE id = $1",
  )
  .bind(claimed[0].id.0)
  .execute(&pool)
  .await
  .unwrap();

  // Пока lease не возвращён, обычный claim не подбирает processing-строку
  assert!(outbox.claim_pending_batch("worker-2", 10, 60)
                .await
                .unwrap()
                .is_empty());

  // 3. Reclaim возвращает зависшую задачу в pending -> worker-2 подбирает и доставляет
  let reclaimed = outbox.reclaim_stale_leases(5).await.unwrap();
  assert_eq!(reclaimed, 1);

  let recovered = outbox.claim_pending_batch("worker-2", 10, 60)
                        .await
                        .unwrap();
  assert_eq!(recovered.len(), 1);
  assert_eq!(recovered[0].id, claimed[0].id);
  assert_eq!(recovered[0].attempts, 2);
  outbox.mark_delivered(recovered[0].id).await.unwrap();
}
