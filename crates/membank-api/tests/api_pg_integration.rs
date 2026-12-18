//! Сквозные HTTP + GraphQL интеграционные тесты `membank-api` против живого PostgreSQL.

//! Запуск:
//!   DATABASE_URL=postgres://membank:pass@127.0.0.1:5432/membank \
//!   cargo test --package membank-api --test api_pg_integration -- --ignored --test-threads=1

use std::{
  env,
  net::SocketAddr,
  str::FromStr,
};

use membank_api::build_app;
use membank_application::ports::{
  TransactionContext,
  UnitOfWork,
};
use membank_data::{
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
      currency::Currency,
      tax::{
        TaxPolicy,
        TaxRates,
      },
      wallet::Wallet,
    },
    exchange::liquidity_pool::LiquidityPool,
    trading::{
      blueprint_item::{
        BlueprintItem,
        CraftInfo,
        Ingredient,
      },
      inventory_item::InventoryItem,
    },
  },
  value::{
    account_id::{
      AccountId,
      AppClientId,
    },
    asset::AssetId,
    currency_code::CurrencyCode,
    money::Money,
    quantity::QuantityType,
    rate::BasisPoints,
  },
};
use reqwest::{
  Client,
  StatusCode,
};
use rust_decimal::Decimal;
use serde_json::{
  Value,
  json,
};
use sqlx::{
  PgPool,
  postgres::PgPoolOptions,
};
use uuid::Uuid;

fn dec(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

async fn setup_pg() -> PgPool
{
  let url = env::var("DATABASE_URL")
    .expect("DATABASE_URL must be set to run membank-api integration tests");
  let pool = PgPoolOptions::new().max_connections(16)
                                 .connect(&url)
                                 .await
                                 .expect("failed to connect to PostgreSQL");
  run_migrations(&pool).await.expect("migrations failed");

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

async fn spawn_server(pool: PgPool, allow_dev_auth: bool) -> String
{
  let app = build_app(pool, allow_dev_auth, false);
  let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
    .await
    .expect("failed to bind ephemeral loopback port");
  let addr = listener.local_addr().unwrap();
  tokio::spawn(async move {
    axum::serve(listener, app).await.expect("axum serve failed");
  });
  format!("http://{addr}")
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn rest_healthz_search_and_payments_end_to_end_over_http()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let search_repo = PgSearchRepository::new(pool.clone());
  let mlc = CurrencyCode::leuro();

  let player = AccountId::new(1);
  let shop = AccountId::new(50);
  let bot_app = AppClientId::try_from("http-shop-bot").unwrap();

  let auto_w = Wallet::new_auto_wallet(player,
                                       Money::new(dec("100"), mlc.clone()),
                                       "Автокошелёк".into(),
                                       None).unwrap();
  let shop_w = Wallet::new(shop, Money::zero(mlc), "Магазин".into(), None).unwrap();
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

  search_repo.upsert_document(&SearchDocument { entity_type: "state".into(),
                                                entity_id: "100".into(),
                                                title: "Ловушкинск".into(),
                                                subtitle: Some("Государство".into()),
                                                body: Some("Налоги и торговля".into()),
                                                icon_id: None,
                                                popularity: 50. })
             .await
             .unwrap();

  let base = spawn_server(pool.clone(), true).await;
  let client = Client::new();

  // 1. GET /healthz
  let health: Value = client.get(format!("{base}/healthz"))
                            .send()
                            .await
                            .unwrap()
                            .error_for_status()
                            .unwrap()
                            .json()
                            .await
                            .unwrap();
  assert_eq!(health["status"], "ok");
  assert_eq!(health["database_ok"], true);

  // 2. GET /api/v1/search (с опечаткой и фильтром entity_type)
  let hits: Value = client.get(format!("{base}/api/v1/search"))
                          .query(&[("q", "Ловушкнск"), ("entity_type", "state")])
                          .send()
                          .await
                          .unwrap()
                          .error_for_status()
                          .unwrap()
                          .json()
                          .await
                          .unwrap();
  assert_eq!(hits.as_array().unwrap().len(), 1);
  assert_eq!(hits[0]["title"], "Ловушкинск");

  // 3. POST /api/v1/payments/allowance-debit без Idempotency-Key -> 400 Bad Request
  let debit_body = json!({
    "allowance_id": allowance.id.0,
    "recipient_wallet_id": shop_w.id.0,
    "amount": "30",
    "currency_code": "MLC",
    "description": "Покупка через HTTP"
  });
  let missing_idem = client.post(format!("{base}/api/v1/payments/allowance-debit"))
                           .header("x-dev-app-id", bot_app.as_str())
                           .json(&debit_body)
                           .send()
                           .await
                           .unwrap();
  assert_eq!(missing_idem.status(), StatusCode::BAD_REQUEST);

  // 4. С Idempotency-Key -> первый запрос списывает, повторный идемпотентно реплеит
  let d1: Value = client.post(format!("{base}/api/v1/payments/allowance-debit"))
                        .header("x-dev-app-id", bot_app.as_str())
                        .header("idempotency-key", "http-idem-1")
                        .json(&debit_body)
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
  assert_eq!(d1["replayed"], false);
  assert_eq!(d1["amount"], "30");

  let d2: Value = client.post(format!("{base}/api/v1/payments/allowance-debit"))
                        .header("x-dev-app-id", bot_app.as_str())
                        .header("idempotency-key", "http-idem-1")
                        .json(&debit_body)
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
  assert_eq!(d2["replayed"], true);
  assert_eq!(d1["ledger_tx_id"], d2["ledger_tx_id"]);

  // 5. PaymentIntent (Hold): create -> authorize-hold -> capture
  let intent_hold: Value = client.post(format!("{base}/api/v1/payments/intents"))
                                 .header("x-dev-app-id", bot_app.as_str())
                                 .header("idempotency-key", "http-intent-hold-1")
                                 .json(&json!({
                                         "merchant_id": shop.0,
                                         "amount": "45",
                                         "currency_code": "MLC",
                                         "capture_mode": "Hold",
                                         "description": "Заказ с холдом",
                                         "expires_in_minutes": 30
                                       }))
                                 .send()
                                 .await
                                 .unwrap()
                                 .error_for_status()
                                 .unwrap()
                                 .json()
                                 .await
                                 .unwrap();
  let hold_intent_id = intent_hold["id"].as_str().unwrap();

  let auth_res: Value =
    client.post(format!("{base}/api/v1/payments/intents/{hold_intent_id}/authorize-hold"))
          .header("x-dev-account-id", player.0.to_string())
          .json(&json!({ "payer_wallet_id": auto_w.id.0 }))
          .send()
          .await
          .unwrap()
          .error_for_status()
          .unwrap()
          .json()
          .await
          .unwrap();
  assert!(auth_res["hold_id"].as_str().is_some());

  let cap_res: Value =
    client.post(format!("{base}/api/v1/payments/intents/{hold_intent_id}/capture"))
          .header("x-dev-app-id", bot_app.as_str())
          .header("idempotency-key", "http-cap-1")
          .json(&json!({
                  "payer_wallet_id": auto_w.id.0,
                  "merchant_wallet_id": shop_w.id.0
                }))
          .send()
          .await
          .unwrap()
          .error_for_status()
          .unwrap()
          .json()
          .await
          .unwrap();
  assert!(cap_res["ledger_tx_id"].as_str().is_some());

  // 6. PaymentIntent (Immediate): create -> pay
  let intent_imm: Value = client.post(format!("{base}/api/v1/payments/intents"))
                                .header("x-dev-app-id", bot_app.as_str())
                                .header("idempotency-key", "http-intent-imm-1")
                                .json(&json!({
                                        "merchant_id": shop.0,
                                        "amount": "10",
                                        "currency_code": "MLC",
                                        "capture_mode": "Immediate",
                                        "description": "Мгновенный заказ"
                                      }))
                                .send()
                                .await
                                .unwrap()
                                .error_for_status()
                                .unwrap()
                                .json()
                                .await
                                .unwrap();
  let imm_intent_id = intent_imm["id"].as_str().unwrap();

  let pay_res: Value = client.post(format!("{base}/api/v1/payments/intents/{imm_intent_id}/pay"))
                             .header("x-dev-account-id", player.0.to_string())
                             .json(&json!({
                                     "payer_wallet_id": auto_w.id.0,
                                     "merchant_wallet_id": shop_w.id.0
                                   }))
                             .send()
                             .await
                             .unwrap()
                             .error_for_status()
                             .unwrap()
                             .json()
                             .await
                             .unwrap();
  assert!(pay_res["ledger_tx_id"].as_str().is_some());

  // Итоговые балансы: 100 - 30 - 45 - 10 = 15 у игрока, 85 у магазина
  let mut tx = uow.begin().await.unwrap();
  assert_eq!(tx.get_wallet_for_update(auto_w.id)
               .await
               .unwrap()
               .unwrap()
               .available
               .amount,
             dec("15"));
  assert_eq!(tx.get_wallet_for_update(shop_w.id)
               .await
               .unwrap()
               .unwrap()
               .available
               .amount,
             dec("85"));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing to PostgreSQL"]
async fn graphql_queries_mutations_auth_rbac_and_dos_limits_over_http()
{
  let pool = setup_pg().await;
  let uow = PgUnitOfWork::new(pool.clone());
  let search_repo = PgSearchRepository::new(pool.clone());
  let mlc = CurrencyCode::leuro();
  let kek = CurrencyCode::try_from("KEK").unwrap();

  let alice = AccountId::new(1);
  let bob = AccountId::new(2);
  let state = AccountId::new(100);

  let mut kek_curr = Currency::new(kek.clone(), "Кеккоин".into(), dec("1.0"), state, None).unwrap();
  kek_curr.deposit_reserve(AssetId::Currency(mlc.clone()), dec("1000"))
          .unwrap();
  kek_curr.mint(dec("1000")).unwrap();

  let alice_mlc = Wallet::new(alice,
                              Money::new(dec("500"), mlc.clone()),
                              "Алиса MLC".into(),
                              None).unwrap();
  let bob_mlc = Wallet::new(bob, Money::zero(mlc.clone()), "Боб MLC".into(), None).unwrap();
  let treasury_mlc = Wallet::new(state, Money::zero(mlc.clone()), "Казна".into(), None).unwrap();
  let alice_kek = Wallet::new(alice,
                              Money::new(dec("200"), kek.clone()),
                              "Алиса KEK".into(),
                              None).unwrap();

  let policy = TaxPolicy::new(state,
                              state,
                              TaxRates { sales_tax: BasisPoints::new(500).unwrap(),
                                         ..Default::default() },
                              BasisPoints::new(5000).unwrap()).unwrap();

  let mut amm = LiquidityPool::new(AssetId::Currency(kek.clone()),
                                   AssetId::Currency(mlc),
                                   BasisPoints::new(30).unwrap()).unwrap();
  amm.add_liquidity(state, dec("1000"), dec("1000")).unwrap();

  let iron_bp = BlueprintItem::new("Железо".into(),
                                   "Сырьё".into(),
                                   PhotoId(Uuid::now_v7()),
                                   QuantityType::Weight(dec("1")));
  let mut nail_bp = BlueprintItem::new("Гвоздь".into(),
                                       "Деталь".into(),
                                       PhotoId(Uuid::now_v7()),
                                       QuantityType::Pieces(1));
  nail_bp.craft_info = Some(CraftInfo { crafting_station_id: None,
                                        station_wear: 0,
                                        crafting_time: 0,
                                        recipe: vec![Ingredient { blueprint_id: iron_bp.id,
                                                                  amount:
                                                                    QuantityType::Weight(dec("1")) }] });
  let iron_stock = InventoryItem::new(iron_bp.id, alice, QuantityType::Weight(dec("10"))).unwrap();

  {
    let mut tx = uow.begin().await.unwrap();
    tx.save_currency(&kek_curr).await.unwrap();
    tx.save_wallet(&alice_mlc).await.unwrap();
    tx.save_wallet(&bob_mlc).await.unwrap();
    tx.save_wallet(&treasury_mlc).await.unwrap();
    tx.save_wallet(&alice_kek).await.unwrap();
    tx.save_tax_policy(&policy).await.unwrap();
    tx.save_liquidity_pool(&amm).await.unwrap();
    tx.save_blueprint(&iron_bp).await.unwrap();
    tx.save_blueprint(&nail_bp).await.unwrap();
    tx.save_inventory_item(&iron_stock).await.unwrap();
    tx.commit().await.unwrap();
  }

  search_repo.upsert_document(&SearchDocument { entity_type: "currency".into(),
                                                entity_id: "KEK".into(),
                                                title: "Кеккоин".into(),
                                                subtitle: Some("Валюта".into()),
                                                body: None,
                                                icon_id: None,
                                                popularity: 10. })
             .await
             .unwrap();

  let base = spawn_server(pool.clone(), true).await;
  let strict_base = spawn_server(pool.clone(), false).await;
  let client = Client::new();

  // 1. Query без авторизации -> me == null; с dev-заголовками -> accountId + adminRole
  let anon: Value = client.post(format!("{base}/graphql"))
                          .json(&json!({ "query": "{ apiVersion me { accountId adminRole } }" }))
                          .send()
                          .await
                          .unwrap()
                          .json()
                          .await
                          .unwrap();
  assert_eq!(anon["data"]["apiVersion"], "microcore-v0.1");
  assert!(anon["data"]["me"].is_null());

  let reg: Value =
    client.post(format!("{base}/graphql"))
          .header("x-dev-account-id", alice.0.to_string())
          .header("x-dev-admin-role", "regulator")
          .json(&json!({ "query": "{ me { accountId tier maxWallets adminRole } currency(code: \"KEK\") { code totalSupply } search(query: \"Кеккоин\") { entityType entityId } }" }))
          .send()
          .await
          .unwrap()
          .json()
          .await
          .unwrap();
  assert_eq!(reg["data"]["me"]["accountId"], 1);
  assert_eq!(reg["data"]["me"]["tier"], "Free");
  assert_eq!(reg["data"]["me"]["adminRole"], "Regulator");
  assert_eq!(reg["data"]["currency"]["code"], "KEK");
  assert_eq!(reg["data"]["search"][0]["entityId"], "KEK");

  // 2. allow_dev_auth = false строго игнорирует X-Dev-Account-Id
  let strict_me: Value = client.post(format!("{strict_base}/graphql"))
                               .header("x-dev-account-id", "1")
                               .header("x-dev-admin-role", "superadmin")
                               .json(&json!({ "query": "{ me { accountId } }" }))
                               .send()
                               .await
                               .unwrap()
                               .json()
                               .await
                               .unwrap();
  assert!(strict_me["data"]["me"].is_null());

  // 3. Mutation transfer: без авторизации и от чужого аккаунта -> ошибка; от Alice с налогом -> успех
  let transfer_q = format!("mutation {{ transfer(senderWalletId: \"{}\", receiverWalletId: \"{}\", amount: \"100\", currencyCode: \"MLC\", taxJurisdictionId: {}, treasuryWalletId: \"{}\", description: \"GQL\") {{ ledgerTxId netTransferred taxWithheld currencyCode }} }}",
                           alice_mlc.id.0, bob_mlc.id.0, state.0, treasury_mlc.id.0);

  let no_auth: Value = client.post(format!("{base}/graphql"))
                             .json(&json!({ "query": transfer_q }))
                             .send()
                             .await
                             .unwrap()
                             .json()
                             .await
                             .unwrap();
  assert!(no_auth["errors"].as_array().is_some_and(|e| !e.is_empty()));

  let wrong_actor: Value = client.post(format!("{base}/graphql"))
                                 .header("x-dev-account-id", bob.0.to_string())
                                 .json(&json!({ "query": transfer_q }))
                                 .send()
                                 .await
                                 .unwrap()
                                 .json()
                                 .await
                                 .unwrap();
  assert!(wrong_actor["errors"].as_array()
                               .is_some_and(|e| !e.is_empty()));

  let tr_ok: Value = client.post(format!("{base}/graphql"))
                           .header("x-dev-account-id", alice.0.to_string())
                           .json(&json!({ "query": transfer_q }))
                           .send()
                           .await
                           .unwrap()
                           .json()
                           .await
                           .unwrap();
  assert!(tr_ok["errors"].is_null(),
          "unexpected GraphQL errors: {tr_ok}");
  assert_eq!(tr_ok["data"]["transfer"]["netTransferred"], "95");
  assert_eq!(tr_ok["data"]["transfer"]["taxWithheld"], "5");

  // 4. Mutation swapInPool (KEK -> MLC)
  let swap_q = format!("mutation {{ swapInPool(poolId: \"{}\", inputWalletId: \"{}\", outputWalletId: \"{}\", amountIn: \"50\", minAmountOut: \"40\") {{ amountIn amountOut feeAmount }} }}",
                       amm.id.0, alice_kek.id.0, alice_mlc.id.0);
  let swap_ok: Value = client.post(format!("{base}/graphql"))
                             .header("x-dev-account-id", alice.0.to_string())
                             .json(&json!({ "query": swap_q }))
                             .send()
                             .await
                             .unwrap()
                             .json()
                             .await
                             .unwrap();
  assert!(swap_ok["errors"].is_null(),
          "unexpected swap error: {swap_ok}");
  assert_eq!(swap_ok["data"]["swapInPool"]["amountIn"], "50");

  // 5. Mutations startCraft -> completeCraft через GraphQL
  let start_q = format!("mutation {{ startCraft(blueprintId: \"{}\", batchCount: 3) }}",
                        nail_bp.id.0);
  let start_ok: Value = client.post(format!("{base}/graphql"))
                              .header("x-dev-account-id", alice.0.to_string())
                              .json(&json!({ "query": start_q }))
                              .send()
                              .await
                              .unwrap()
                              .json()
                              .await
                              .unwrap();
  assert!(start_ok["errors"].is_null(),
          "unexpected startCraft error: {start_ok}");
  let job_id = start_ok["data"]["startCraft"].as_str().unwrap();

  let complete_q = format!("mutation {{ completeCraft(jobId: \"{job_id}\") }}");
  let complete_ok: Value = client.post(format!("{base}/graphql"))
                                 .header("x-dev-account-id", alice.0.to_string())
                                 .json(&json!({ "query": complete_q }))
                                 .send()
                                 .await
                                 .unwrap()
                                 .json()
                                 .await
                                 .unwrap();
  assert!(complete_ok["errors"].is_null(),
          "unexpected completeCraft error: {complete_ok}");

  {
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(tx.get_inventory_item(alice, nail_bp.id)
                 .await
                 .unwrap()
                 .unwrap()
                 .available,
               QuantityType::Pieces(3));
  }

  // 6. Защита GraphQL от DoS: запрос глубже лимита 8 обязан быть отклонён
  let too_deep = "{ __schema { types { fields { type { ofType { ofType { ofType { ofType { ofType { name } } } } } } } } } }";
  let deep_res: Value = client.post(format!("{base}/graphql"))
                              .json(&json!({ "query": too_deep }))
                              .send()
                              .await
                              .unwrap()
                              .json()
                              .await
                              .unwrap();
  let err_msg = deep_res["errors"][0]["message"].as_str().unwrap_or("");
  assert!(err_msg.contains("nested too deep"),
          "expected depth limit error, got: {deep_res}");
}
