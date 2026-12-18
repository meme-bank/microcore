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
  events::OutboxEvent,
  ports::{
    Clock,
    IdempotencyRecord,
    TransactionContext,
    UnitOfWork,
  },
};
use membank_domain::{
  entity::{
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
        PaymentIntent,
        PaymentIntentId,
      },
      tax::TaxPolicy,
      transfer_note::TransferNote,
      wallet::{
        Wallet,
        WalletId,
      },
    },
    exchange::{
      liquidity_pool::{
        LiquidityPool,
        PoolId,
      },
      listing::{
        Listing,
        ListingId,
      },
      order_book::{
        MarketPair,
        OrderBook,
      },
    },
    finance::{
      bank::BankProfile,
      deposit::{
        Deposit,
        DepositId,
      },
      loan::{
        CreditScore,
        Loan,
        LoanId,
      },
      security::EquityShare,
    },
    macro_econ::{
      analytics::{
        AccountNetWorthSnapshot,
        MarketCandle,
      },
      demographics::StateDemographics,
      snapshot::MacroSnapshot,
    },
    trading::{
      blueprint_item::BlueprintItem,
      craft_job::{
        CraftJob,
        CraftJobId,
      },
      inventory_item::InventoryItem,
      item_instance::ItemInstance,
      resource_node::{
        ResourceNode,
        ResourceNodeId,
      },
      service_contract::{
        ServiceContract,
        ServiceContractId,
      },
      subscription::{
        Subscription,
        SubscriptionId,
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
      BlueprintId,
      ItemInstanceId,
      SecurityId,
    },
    currency_code::CurrencyCode,
  },
};
use rust_decimal::Decimal;

pub fn dec(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

pub fn block_on<F: Future>(future: F) -> F::Output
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
pub struct ManualClock
{
  now: Arc<Mutex<DateTime<Utc>>>,
}

impl ManualClock
{
  pub fn new(ts: DateTime<Utc>) -> Self { Self { now: Arc::new(Mutex::new(ts)) } }

  pub fn advance(&self, delta: Duration) { *self.now.lock().unwrap() += delta; }
}

impl Clock for ManualClock
{
  fn now(&self) -> DateTime<Utc> { *self.now.lock().unwrap() }
}

#[derive(Default, Clone)]
pub struct InMemoryStore
{
  pub wallets: BTreeMap<WalletId, Wallet>,
  pub currencies: BTreeMap<CurrencyCode, Currency>,
  pub rate_history: Vec<CurrencyRateHistoryItem>,
  pub holds: BTreeMap<HoldId, Hold>,
  pub ledger: Vec<LedgerTransaction>,
  pub transfer_notes: Vec<TransferNote>,
  pub allowances: BTreeMap<AllowanceId, SpendingAllowance>,
  pub payment_intents: BTreeMap<PaymentIntentId, PaymentIntent>,
  pub idempotency: BTreeMap<(AppClientId, String), IdempotencyRecord>,
  pub tax_policies: BTreeMap<AccountId, TaxPolicy>,
  pub pools: BTreeMap<PoolId, LiquidityPool>,
  pub order_books: BTreeMap<(AssetId, AssetId), OrderBook>,
  pub listings: BTreeMap<ListingId, Listing>,
  pub candles: Vec<MarketCandle>,
  pub blueprints: BTreeMap<BlueprintId, BlueprintItem>,
  pub inventory: BTreeMap<(AccountId, BlueprintId), InventoryItem>,
  pub instances: BTreeMap<ItemInstanceId, ItemInstance>,
  pub craft_jobs: BTreeMap<CraftJobId, CraftJob>,
  pub resource_nodes: BTreeMap<ResourceNodeId, ResourceNode>,
  pub service_contracts: BTreeMap<ServiceContractId, ServiceContract>,
  pub subscriptions: BTreeMap<SubscriptionId, Subscription>,
  pub banks: BTreeMap<AccountId, BankProfile>,
  pub deposits: BTreeMap<DepositId, Deposit>,
  pub loans: BTreeMap<LoanId, Loan>,
  pub credit_scores: BTreeMap<AccountId, CreditScore>,
  pub equity_shares: BTreeMap<SecurityId, EquityShare>,
  pub demographics: BTreeMap<AccountId, StateDemographics>,
  pub macro_snapshots: Vec<MacroSnapshot>,
  pub net_worth_snapshots: Vec<AccountNetWorthSnapshot>,
  pub outbox: Vec<OutboxEvent>,
}

#[derive(Clone, Default)]
pub struct InMemoryUnitOfWork
{
  state: Arc<Mutex<InMemoryStore>>,
}

impl InMemoryUnitOfWork
{
  pub fn with_store<R>(&self, f: impl FnOnce(&mut InMemoryStore) -> R) -> R
  {
    let mut guard = self.state.lock().unwrap();
    f(&mut guard)
  }
}

pub struct InMemoryTx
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

  fn save_wallet(&mut self, wallet: &Wallet) -> impl Future<Output = Result<(), AppError>> + Send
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

  fn get_currency_for_update(&mut self,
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

  fn get_hold(&mut self, id: HoldId)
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

  fn find_payment_intent_by_idempotency(
    &mut self,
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

  fn get_idempotency_record(
    &mut self,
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

  fn save_tax_policy(&mut self,
                     policy: &TaxPolicy)
                     -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .tax_policies
        .insert(policy.jurisdiction_id, policy.clone());
    async move { Ok(()) }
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
        .insert((book.pair.base.clone(), book.pair.quote.clone()),
                book.clone());
    async move { Ok(()) }
  }

  fn get_listing(&mut self,
                 id: ListingId)
                 -> impl Future<Output = Result<Option<Listing>, AppError>> + Send
  {
    let res = self.working.listings.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_listing(&mut self, listing: &Listing)
                  -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.listings.insert(listing.id, listing.clone());
    async move { Ok(()) }
  }

  fn upsert_candle(&mut self,
                   candle: &MarketCandle)
                   -> impl Future<Output = Result<(), AppError>> + Send
  {
    if let Some(existing) = self.working.candles.iter_mut().find(|c| {
                                                             c.pair == candle.pair
                                                             && c.interval == candle.interval
                                                             && c.bucket_start
                                                                == candle.bucket_start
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

  fn save_blueprint(&mut self,
                    blueprint: &BlueprintItem)
                    -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .blueprints
        .insert(blueprint.id, blueprint.clone());
    async move { Ok(()) }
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
    self.working.instances.insert(instance.id, instance.clone());
    async move { Ok(()) }
  }

  fn get_craft_job(&mut self,
                   id: CraftJobId)
                   -> impl Future<Output = Result<Option<CraftJob>, AppError>> + Send
  {
    let res = self.working.craft_jobs.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_craft_job(&mut self, job: &CraftJob)
                    -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.craft_jobs.insert(job.id, job.clone());
    async move { Ok(()) }
  }

  fn get_resource_node(&mut self,
                       id: ResourceNodeId)
                       -> impl Future<Output = Result<Option<ResourceNode>, AppError>> + Send
  {
    let res = self.working.resource_nodes.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_resource_node(&mut self,
                        node: &ResourceNode)
                        -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.resource_nodes.insert(node.id, node.clone());
    async move { Ok(()) }
  }

  fn get_service_contract(
    &mut self,
    id: ServiceContractId)
    -> impl Future<Output = Result<Option<ServiceContract>, AppError>> + Send
  {
    let res = self.working.service_contracts.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_service_contract(&mut self,
                           contract: &ServiceContract)
                           -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .service_contracts
        .insert(contract.id, contract.clone());
    async move { Ok(()) }
  }

  fn get_subscription(&mut self,
                      id: SubscriptionId)
                      -> impl Future<Output = Result<Option<Subscription>, AppError>> + Send
  {
    let res = self.working.subscriptions.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_subscription(&mut self,
                       sub: &Subscription)
                       -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.subscriptions.insert(sub.id, sub.clone());
    async move { Ok(()) }
  }

  fn get_bank_profile(&mut self,
                      organization_id: AccountId)
                      -> impl Future<Output = Result<Option<BankProfile>, AppError>> + Send
  {
    let res = self.working.banks.get(&organization_id).cloned();
    async move { Ok(res) }
  }

  fn save_bank_profile(&mut self,
                       bank: &BankProfile)
                       -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .banks
        .insert(bank.organization_id, bank.clone());
    async move { Ok(()) }
  }

  fn get_deposit(&mut self,
                 id: DepositId)
                 -> impl Future<Output = Result<Option<Deposit>, AppError>> + Send
  {
    let res = self.working.deposits.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_deposit(&mut self, deposit: &Deposit)
                  -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.deposits.insert(deposit.id, deposit.clone());
    async move { Ok(()) }
  }

  fn get_loan(&mut self, id: LoanId)
              -> impl Future<Output = Result<Option<Loan>, AppError>> + Send
  {
    let res = self.working.loans.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_loan(&mut self, loan: &Loan) -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.loans.insert(loan.id, loan.clone());
    async move { Ok(()) }
  }

  fn get_credit_score(&mut self,
                      account_id: AccountId)
                      -> impl Future<Output = Result<Option<CreditScore>, AppError>> + Send
  {
    let res = self.working.credit_scores.get(&account_id).copied();
    async move { Ok(res) }
  }

  fn save_credit_score(&mut self,
                       account_id: AccountId,
                       score: CreditScore)
                       -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.credit_scores.insert(account_id, score);
    async move { Ok(()) }
  }

  fn get_equity_share(&mut self,
                      id: SecurityId)
                      -> impl Future<Output = Result<Option<EquityShare>, AppError>> + Send
  {
    let res = self.working.equity_shares.get(&id).cloned();
    async move { Ok(res) }
  }

  fn save_equity_share(&mut self,
                       share: &EquityShare)
                       -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.equity_shares.insert(share.id, share.clone());
    async move { Ok(()) }
  }

  fn get_state_demographics(
    &mut self,
    state_id: AccountId)
    -> impl Future<Output = Result<Option<StateDemographics>, AppError>> + Send
  {
    let res = self.working.demographics.get(&state_id).cloned();
    async move { Ok(res) }
  }

  fn save_state_demographics(&mut self,
                             demographics: &StateDemographics)
                             -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working
        .demographics
        .insert(demographics.state_id, demographics.clone());
    async move { Ok(()) }
  }

  fn save_macro_snapshot(&mut self,
                         snapshot: &MacroSnapshot)
                         -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.macro_snapshots.push(snapshot.clone());
    async move { Ok(()) }
  }

  fn save_net_worth_snapshot(&mut self,
                             snapshot: &AccountNetWorthSnapshot)
                             -> impl Future<Output = Result<(), AppError>> + Send
  {
    self.working.net_worth_snapshots.push(snapshot.clone());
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
