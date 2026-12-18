use std::{
  collections::BTreeMap,
  future::Future,
  pin::Pin,
  str::FromStr,
  sync::{
    Arc,
    Mutex,
  },
  task::{
    Context,
    Poll,
    RawWaker,
    RawWakerVTable,
    Waker,
  },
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
    IdempotencyRecord,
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
      allowance::{
        AllowanceId,
        SpendingAllowance,
      },
      currency::Currency,
      currency_rate_history_item::CurrencyRateHistoryItem,
      hold::{
        Hold,
        HoldId,
      },
      ledger::LedgerTransaction,
      payment_intent::{
        CaptureMode,
        PaymentIntent,
        PaymentIntentId,
      },
      tax::{
        TaxPolicy,
        TaxRates,
      },
      transfer_note::{
        TransferNote,
        TransferNoteType,
      },
      wallet::{
        Wallet,
        WalletError,
        WalletId,
      },
    },
    exchange::{
      liquidity_pool::{
        LiquidityPool,
        PoolId,
      },
      order_book::{
        MarketPair,
        OrderBook,
      },
    },
    macro_econ::analytics::MarketCandle,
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
      craft_job::{
        CraftJob,
        CraftJobError,
        CraftJobId,
      },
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
      BlueprintId,
      ItemInstanceId,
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

/// Минимальный `block_on` на чистом `std` для тестирования немедленно готовых in-memory `Future`.
fn block_on<F: Future>(future: F) -> F::Output
{
  fn noop_clone(_: *const ()) -> RawWaker { RawWaker::new(std::ptr::null(), &VTABLE) }
  fn noop(_: *const ()) {}
  static VTABLE: RawWakerVTable = RawWakerVTable::new(noop_clone, noop, noop, noop);

  let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
  let mut cx = Context::from_waker(&waker);
  let mut pinned = Box::pin(future);
  match Pin::as_mut(&mut pinned).poll(&mut cx)
  {
    Poll::Ready(out) => out,
    Poll::Pending => panic!("InMemoryUnitOfWork future unexpectedly yielded Pending"),
  }
}

#[derive(Clone)]
struct ManualClock
{
  now: Arc<Mutex<DateTime<Utc>>>,
}

impl ManualClock
{
  fn new(ts: DateTime<Utc>) -> Self { Self { now: Arc::new(Mutex::new(ts)) } }

  fn advance(&self, delta: Duration) { *self.now.lock().unwrap() += delta; }
}

impl Clock for ManualClock
{
  fn now(&self) -> DateTime<Utc> { *self.now.lock().unwrap() }
}

#[derive(Default, Clone)]
struct InMemoryStore
{
  wallets: BTreeMap<WalletId, Wallet>,
  currencies: BTreeMap<CurrencyCode, Currency>,
  rate_history: Vec<CurrencyRateHistoryItem>,
  holds: BTreeMap<HoldId, Hold>,
  ledger: Vec<LedgerTransaction>,
  transfer_notes: Vec<TransferNote>,
  allowances: BTreeMap<AllowanceId, SpendingAllowance>,
  payment_intents: BTreeMap<PaymentIntentId, PaymentIntent>,
  idempotency: BTreeMap<(AppClientId, String), IdempotencyRecord>,
  tax_policies: BTreeMap<AccountId, TaxPolicy>,
  pools: BTreeMap<PoolId, LiquidityPool>,
  order_books: BTreeMap<(AssetId, AssetId), OrderBook>,
  candles: Vec<MarketCandle>,
  blueprints: BTreeMap<BlueprintId, BlueprintItem>,
  inventory: BTreeMap<(AccountId, BlueprintId), InventoryItem>,
  instances: BTreeMap<ItemInstanceId, ItemInstance>,
  craft_jobs: BTreeMap<CraftJobId, CraftJob>,
  outbox: Vec<OutboxEvent>,
}

#[derive(Clone, Default)]
struct InMemoryUnitOfWork
{
  state: Arc<Mutex<InMemoryStore>>,
}

impl InMemoryUnitOfWork
{
  fn with_store<R>(&self, f: impl FnOnce(&mut InMemoryStore) -> R) -> R
  {
    let mut guard = self.state.lock().unwrap();
    f(&mut guard)
  }
}

struct InMemoryTx
{
  target: Arc<Mutex<InMemoryStore>>,
  working: InMemoryStore,
}

impl UnitOfWork for InMemoryUnitOfWork
{
  type Tx<'a> = InMemoryTx;

  fn begin(&self) -> impl Future<Output = Result<Self::Tx<'_>, AppError>> + Send
  {
    let snapshot = self.state.lock().unwrap().clone();
    let target = Arc::clone(&self.state);
    async move {
      Ok(InMemoryTx { target,
                      working: snapshot })
    }
  }
}

impl TransactionContext for InMemoryTx
{
  fn get_wallet_for_update(&mut self,
                           id: WalletId)
                           -> impl Future<Output = Result<Option<Wallet>, AppError>> + Send
  {
    let res = self.working.wallets.get(&id).cloned();
    async move { Ok(res) }
  }

  fn get_wallets_for_update(&mut self,
                            ids: &[WalletId])
                            -> impl Future<Output = Result<Vec<Wallet>, AppError>> + Send
  {
    let res: Vec<Wallet> = ids.iter()
                              .filter_map(|id| self.working.wallets.get(id).cloned())
                              .collect();
    async move { Ok(res) }
  }

  fn save_wallet(&mut self,
                 wallet: &Wallet)
                 -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.wallets.insert(wallet.id, wallet.clone());
    async move { Ok(()) }
  }

  fn get_currency(&mut self,
                  code: &CurrencyCode)
                  -> impl Future<Output = Result<Option<Currency>, AppError>> + Send
  {
    let res = self.working.currencies.get(code).cloned();
    async move { Ok(res) }
  }

  fn save_currency(&mut self,
                   currency: &Currency)
                   -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .currencies
        .insert(currency.code.clone(), currency.clone());
    async move { Ok(()) }
  }

  fn append_rate_history(&mut self,
                         item: &CurrencyRateHistoryItem)
                         -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.rate_history.push(item.clone());
    async move { Ok(()) }
  }

  fn get_hold(&mut self,
              id: HoldId)
              -> impl Future<Output = Result<Option<Hold>, AppError>> + Send
  {
    let res = self.working.holds.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_hold(&mut self, hold: &Hold) -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.holds.insert(hold.id, hold.clone());
    async move { Ok(()) }
  }

  fn append_ledger_tx(&mut self,
                      tx: &LedgerTransaction)
                      -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.ledger.push(tx.clone());
    async move { Ok(()) }
  }

  fn append_transfer_note(&mut self,
                          note: &TransferNote)
                          -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.transfer_notes.push(note.clone());
    async move { Ok(()) }
  }

  fn get_allowance(&mut self,
                   id: AllowanceId)
                   -> impl Future<Output = Result<Option<SpendingAllowance>, AppError>> + Send
  {
    let res = self.working.allowances.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_allowance(&mut self,
                    allowance: &SpendingAllowance)
                    -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .allowances
        .insert(allowance.id, allowance.clone());
    async move { Ok(()) }
  }

  fn get_payment_intent(&mut self,
                        id: PaymentIntentId)
                        -> impl Future<Output = Result<Option<PaymentIntent>, AppError>> + Send
  {
    let res = self.working.payment_intents.get(&id).cloned();
    async move { Ok(res) }
  }

  fn find_payment_intent_by_idempotency(&mut self,
                                        app_id: &AppClientId,
                                        idempotency_key: &str)
                                        -> impl Future<Output = Result<Option<PaymentIntent>, AppError>> + Send
  {
    let res = self.working
                  .payment_intents
                  .values()
                  .find(|i| &i.app_id == app_id && i.idempotency_key == idempotency_key)
                  .cloned();
    async move { Ok(res) }
  }

  fn save_payment_intent(&mut self,
                         intent: &PaymentIntent)
                         -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .payment_intents
        .insert(intent.id, intent.clone());
    async move { Ok(()) }
  }

  fn get_idempotency_record(&mut self,
                            app_id: &AppClientId,
                            key: &str)
                            -> impl Future<Output = Result<Option<IdempotencyRecord>, AppError>> + Send
  {
    let res = self.working
                  .idempotency
                  .get(&(app_id.clone(), key.to_string()))
                  .cloned();
    async move { Ok(res) }
  }

  fn save_idempotency_record(&mut self,
                             record: &IdempotencyRecord)
                             -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .idempotency
        .insert((record.app_id.clone(), record.key.clone()), record.clone());
    async move { Ok(()) }
  }

  fn get_tax_policy(&mut self,
                    jurisdiction_id: AccountId)
                    -> impl Future<Output = Result<Option<TaxPolicy>, AppError>> + Send
  {
    let res = self.working.tax_policies.get(&jurisdiction_id).cloned();
    async move { Ok(res) }
  }

  fn get_liquidity_pool(&mut self,
                        id: PoolId)
                        -> impl Future<Output = Result<Option<LiquidityPool>, AppError>> + Send
  {
    let res = self.working.pools.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_liquidity_pool(&mut self,
                         pool: &LiquidityPool)
                         -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.pools.insert(pool.id, pool.clone());
    async move { Ok(()) }
  }

  fn get_order_book(&mut self,
                    pair: &MarketPair)
                    -> impl Future<Output = Result<Option<OrderBook>, AppError>> + Send
  {
    let res = self.working
                  .order_books
                  .get(&(pair.base.clone(), pair.quote.clone()))
                  .cloned();
    async move { Ok(res) }
  }

  fn save_order_book(&mut self,
                     book: &OrderBook)
                     -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .order_books
        .insert((book.pair.base.clone(), book.pair.quote.clone()), book.clone());
    async move { Ok(()) }
  }

  fn upsert_candle(&mut self,
                   candle: &MarketCandle)
                   -> impl Future<Output = Result<(), AppError>> + Send
  {
    if let Some(existing) = self.working.candles.iter_mut().find(|c| {
                              c.pair == candle.pair
                              && c.interval == candle.interval
                              && c.bucket_start == candle.bucket_start
                            })
    {
      existing.apply_tick(candle.close,
                          candle.volume_base,
                          candle.volume_quote,
                          candle.fundamental_rate);
    }
    else
    {
      self.working.candles.push(candle.clone());
    }
    async move { Ok(()) }
  }

  fn get_blueprint(&mut self,
                   id: BlueprintId)
                   -> impl Future<Output = Result<Option<BlueprintItem>, AppError>> + Send
  {
    let res = self.working.blueprints.get(&id).cloned();
    async move { Ok(res) }
  }

  fn get_inventory_item(&mut self,
                        owner_id: AccountId,
                        blueprint_id: BlueprintId)
                        -> impl Future<Output = Result<Option<InventoryItem>, AppError>> + Send
  {
    let res = self.working
                  .inventory
                  .get(&(owner_id, blueprint_id))
                  .cloned();
    async move { Ok(res) }
  }

  fn save_inventory_item(&mut self,
                         item: &InventoryItem)
                         -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .inventory
        .insert((item.owner_id, item.blueprint_id), item.clone());
    async move { Ok(()) }
  }

  fn get_item_instance(&mut self,
                       id: ItemInstanceId)
                       -> impl Future<Output = Result<Option<ItemInstance>, AppError>> + Send
  {
    let res = self.working.instances.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_item_instance(&mut self,
                        instance: &ItemInstance)
                        -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .instances
        .insert(instance.id, instance.clone());
    async move { Ok(()) }
  }

  fn get_craft_job(&mut self,
                   id: CraftJobId)
                   -> impl Future<Output = Result<Option<CraftJob>, AppError>> + Send
  {
    let res = self.working.craft_jobs.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_craft_job(&mut self,
                    job: &CraftJob)
                    -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.craft_jobs.insert(job.id, job.clone());
    async move { Ok(()) }
  }

  fn append_outbox_event(&mut self,
                         event: &OutboxEvent)
                         -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.outbox.push(event.clone());
    async move { Ok(()) }
  }

  fn commit(self) -> impl Future<Output = Result<(), AppError>> + Send
  {
    *self.target.lock().unwrap() = self.working;
    async move { Ok(()) }
  }
}

#[test]
fn transfer_with_sales_tax_and_atomic_rollback_on_failure()
{
  let uow = InMemoryUnitOfWork::default();
  let clock = ManualClock::new(Utc::now());
  let mlc = CurrencyCode::leuro();

  let buyer = AccountId::new(1);
  let seller = AccountId::new(2);
  let state = AccountId::new(100);

  let buyer_w = Wallet::new(buyer, Money::new(dec("1000"), mlc.clone()), "Покупатель".into(), None).unwrap();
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

  let receipt = block_on(svc.transfer(TransferCommand { actor_id: buyer,
                                                        sender_wallet_id: buyer_w.id,
                                                        receiver_wallet_id: seller_w.id,
                                                        amount: Money::new(dec("1000"), mlc.clone()),
                                                        note_type: TransferNoteType::Buying,
                                                        tax_jurisdiction_id: Some(state),
                                                        treasury_wallet_id: Some(treasury_w.id),
                                                        description: Some("Покупка".into()) }))
    .unwrap();

  assert_eq!(receipt.tax_withheld.amount, dec("50"));
  assert_eq!(receipt.net_transferred.amount, dec("950"));

  // Повторный перевод при нулевом балансе откатывается полностью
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
  let shop_w = Wallet::new(shop, Money::zero(mlc.clone()), "Касса магазина".into(), None).unwrap();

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

  let svc = PaymentService::new(uow.clone(), clock.clone());

  // 1. Делегированное списание ботом + повторный запрос с тем же Idempotency-Key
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

  // Списано ровно 1 раз (200 - 30 = 170)
  uow.with_store(|s| {
       assert_eq!(s.wallets[&auto_w.id].available.amount, dec("170"));
       assert_eq!(s.wallets[&shop_w.id].available.amount, dec("30"));
     });

  // 2. Двухфазный PaymentIntent (Hold -> Capture) для интернет-магазина
  let intent_cmd = CreatePaymentIntentCommand { app_id: bot_app.clone(),
                                                merchant_id: shop,
                                                lot: AssetLot::money(Money::new(dec("70"), mlc))
                                                  .unwrap(),
                                                capture_mode: CaptureMode::Hold,
                                                idempotency_key: "order-900".into(),
                                                description: Some("Заказ #900".into()),
                                                expires_at: now + Duration::hours(1) };

  let i1 = block_on(svc.create_payment_intent(intent_cmd.clone())).unwrap();
  let i2 = block_on(svc.create_payment_intent(intent_cmd)).unwrap();
  assert_eq!(i1.id, i2.id); // Идемпотентное создание инвойса

  block_on(svc.authorize_intent_hold(i1.id, player, auto_w.id)).unwrap();
  uow.with_store(|s| {
       assert_eq!(s.wallets[&auto_w.id].available.amount, dec("100"));
       assert_eq!(s.wallets[&auto_w.id].held.amount, dec("70"));
     });

  block_on(svc.capture_intent_hold(i1.id, &bot_app, auto_w.id, shop_w.id)).unwrap();
  uow.with_store(|s| {
       assert_eq!(s.wallets[&auto_w.id].held.amount, dec("0"));
       assert_eq!(s.wallets[&shop_w.id].available.amount, dec("100"));
       // В Outbox лежат: AllowanceDebited + PaymentIntentHoldAuthorized + PaymentIntentSucceeded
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
  let trader_mlc_w = Wallet::new(trader, Money::zero(mlc.clone()), "Трейдер Левро".into(), None).unwrap();

  let mut pool = LiquidityPool::new(AssetId::Currency(kek.clone()),
                                    AssetId::Currency(mlc.clone()),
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

  // Эмиссия +1000 KEK без резервов размывает курс с 1.0 до 0.5
  let hist = block_on(svc.mint_currency(MintCurrencyCommand { actor_id: state,
                                                              currency_code: kek,
                                                              amount: dec("1000"),
                                                              target_wallet_id: state_kek_w.id,
                                                              reserve_prices_in_mlc:
                                                                BTreeMap::new(),
                                                              turnover_mlc_12d: Decimal::ZERO,
                                                              trust_alpha: dec("0.1") }))
    .unwrap();
  assert_eq!(hist.exchange_rate_to_leuro, dec("0.5"));

  // Обмен 100 KEK -> MLC в AMM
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
       assert_eq!(s.wallets[&trader_mlc_w.id].available.amount, quote.amount_out);
       assert_eq!(s.candles.len(), 1);
       assert_eq!(s.rate_history.len(), 1);
       assert_eq!(s.ledger.len(), 2); // Mint + Exchange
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
  gear_bp.regulation = BlueprintRegulation::Copyrighted(Copyright {
    owner_id: patent_owner,
    authorized_accounts: vec![],
    royalty: RoyaltyTerms { per_craft_fee: Some(Money::new(dec("2.5"), mlc.clone())),
                            sale_royalty_bps: BasisPoints::ZERO,
                            open_for_royalty_licensing: true },
    registered_at: start_time - Duration::days(1),
    expires_at: Some(start_time + Duration::days(30)),
  });
  gear_bp.craft_info = Some(CraftInfo { crafting_station_id: Some(lathe_bp.id),
                                        station_wear: 10,
                                        crafting_time: 60,
                                        recipe: vec![Ingredient { blueprint_id: iron_bp.id,
                                                                  amount:
                                                                    QuantityType::Weight(dec("2")) }] });

  let lathe = ItemInstance::new(lathe_bp.id, producer, producer, 50, None).unwrap();
  let iron_stock = InventoryItem::new(iron_bp.id, producer, QuantityType::Weight(dec("20"))).unwrap();
  let prod_w = Wallet::new(producer, Money::new(dec("100"), mlc.clone()), "Завод".into(), None).unwrap();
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

  // Старт партии из 5 шестерней: тратит 10 кг железа, блокирует станок и 12.5 MLC роялти
  let job = block_on(svc.start_craft(StartCraftCommand { producer_id: producer,
                                                         blueprint_id: gear_bp.id,
                                                         batch_count: 5,
                                                         station_instance_id: Some(lathe.id),
                                                         producer_royalty_wallet_id:
                                                           Some(prod_w.id) })).unwrap();

  uow.with_store(|s| {
       assert_eq!(s.inventory[&(producer, iron_bp.id)].available,
                  QuantityType::Weight(dec("10")));
       assert!(s.instances[&lathe.id].is_locked());
       assert_eq!(s.wallets[&prod_w.id].held.amount, dec("12.5"));
     });

  // До завершения (через 100с из 300с) Lazy Claim отклоняется
  clock.advance(Duration::seconds(100));
  let early = block_on(svc.complete_craft(CompleteCraftCommand { job_id: job.id,
                                                                 producer_royalty_wallet_id:
                                                                   Some(prod_w.id),
                                                                 patent_owner_wallet_id:
                                                                   Some(owner_w.id) })).unwrap_err();
  assert!(matches!(early, AppError::CraftJob(CraftJobError::NotReadyYet { .. })));

  // Через 300с крафт завершается: станок изношен до Broken, роялти выплачены, 5 шестерней на складе
  clock.advance(Duration::seconds(200));
  let res = block_on(svc.complete_craft(CompleteCraftCommand { job_id: job.id,
                                                               producer_royalty_wallet_id:
                                                                 Some(prod_w.id),
                                                               patent_owner_wallet_id:
                                                                 Some(owner_w.id) })).unwrap();
  assert_eq!(res.stacked_quantity, Some(QuantityType::Pieces(5)));

  uow.with_store(|s| {
       assert_eq!(s.instances[&lathe.id].condition(), ItemCondition::Broken);
       assert!(!s.instances[&lathe.id].is_locked());
       assert_eq!(s.wallets[&prod_w.id].available.amount, dec("87.5"));
       assert_eq!(s.wallets[&prod_w.id].held.amount, dec("0"));
       assert_eq!(s.wallets[&owner_w.id].available.amount, dec("12.5"));
       assert_eq!(s.inventory[&(producer, gear_bp.id)].available,
                  QuantityType::Pieces(5));
       assert!(matches!(s.outbox.last().unwrap().kind,
                        OutboxEventKind::CraftJobCompleted { batch_count: 5, .. }));
     });
}
