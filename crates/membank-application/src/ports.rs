use std::future::Future;

use chrono::{
  DateTime,
  Utc,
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
      BlueprintId,
      ItemInstanceId,
      SecurityId,
    },
    currency_code::CurrencyCode,
  },
};
use serde::{
  Deserialize,
  Serialize,
};

use crate::{
  error::AppError,
  events::OutboxEvent,
};

/// Источник времени (для продакшна — `SystemClock`, для детерминированных тестов — фиксированные часы).
pub trait Clock: Send + Sync
{
  fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock
{
  fn now(&self) -> DateTime<Utc> { Utc::now() }
}

/// Запись ключа идемпотентности для защиты платёжного API от двойных списаний при ретраях.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdempotencyRecord
{
  pub app_id: AppClientId,
  pub key: String,
  pub response_json: String,
  pub created_at: DateTime<Utc>,
}

/// Единица работы (`UnitOfWork`), открывающая атомарную транзакцию хранилища (`sqlx::Transaction` в PostgreSQL).
pub trait UnitOfWork: Send + Sync
{
  type Tx<'a>: TransactionContext + Send where Self: 'a;

  fn begin(&self) -> impl Future<Output = Result<Self::Tx<'_>, AppError>> + Send;
}

/// Контекст открытой транзакции БД.
/// При уничтожении (`Drop`) без вызова `commit()` реализация обязана откатить изменения.
pub trait TransactionContext: Send
{
  // --- Кошельки (с пессимистической блокировкой и защитой от deadlock) ---

  fn get_wallet_for_update(&mut self,
                           id: WalletId)
                           -> impl Future<Output = Result<Option<Wallet>, AppError>> + Send;

  /// Заблокировать набор кошельков (`SELECT ... FOR UPDATE`).
  /// Инвариант реализации: перед блокировкой ID сортируются по возрастанию (`id ASC`),
  /// что исключает deadlock при встречных переводах.
  fn get_wallets_for_update(&mut self,
                            ids: &[WalletId])
                            -> impl Future<Output = Result<Vec<Wallet>, AppError>> + Send;

  fn save_wallet(&mut self, wallet: &Wallet) -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Валюты и история курсов ---

  /// Чтение валюты без блокировки строки (для расчёта курса при переводах без сериализации).
  fn get_currency(&mut self,
                  code: &CurrencyCode)
                  -> impl Future<Output = Result<Option<Currency>, AppError>> + Send;

  /// Чтение валюты с пессимистической блокировкой (`FOR UPDATE`) для `mint`/`burn`/изменения резервов.
  fn get_currency_for_update(&mut self,
                             code: &CurrencyCode)
                             -> impl Future<Output = Result<Option<Currency>, AppError>> + Send;

  fn save_currency(&mut self,
                   currency: &Currency)
                   -> impl Future<Output = Result<(), AppError>> + Send;

  fn append_rate_history(&mut self,
                         item: &CurrencyRateHistoryItem)
                         -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Эскроу, двойная бухгалтерия и чеки ---

  fn get_hold(&mut self, id: HoldId)
              -> impl Future<Output = Result<Option<Hold>, AppError>> + Send;

  fn save_hold(&mut self, hold: &Hold) -> impl Future<Output = Result<(), AppError>> + Send;

  fn append_ledger_tx(&mut self,
                      tx: &LedgerTransaction)
                      -> impl Future<Output = Result<(), AppError>> + Send;

  fn append_transfer_note(&mut self,
                          note: &TransferNote)
                          -> impl Future<Output = Result<(), AppError>> + Send;

  // --- API-интеграции: мандаты автокошельков, инвойсы и идемпотентность ---

  fn get_allowance(&mut self,
                   id: AllowanceId)
                   -> impl Future<Output = Result<Option<SpendingAllowance>, AppError>> + Send;

  fn save_allowance(&mut self,
                    allowance: &SpendingAllowance)
                    -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_payment_intent(&mut self,
                        id: PaymentIntentId)
                        -> impl Future<Output = Result<Option<PaymentIntent>, AppError>> + Send;

  fn find_payment_intent_by_idempotency(
    &mut self,
    app_id: &AppClientId,
    idempotency_key: &str)
    -> impl Future<Output = Result<Option<PaymentIntent>, AppError>> + Send;

  fn save_payment_intent(&mut self,
                         intent: &PaymentIntent)
                         -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_idempotency_record(
    &mut self,
    app_id: &AppClientId,
    key: &str)
    -> impl Future<Output = Result<Option<IdempotencyRecord>, AppError>> + Send;

  fn save_idempotency_record(&mut self,
                             record: &IdempotencyRecord)
                             -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Налоги ---

  fn get_tax_policy(&mut self,
                    jurisdiction_id: AccountId)
                    -> impl Future<Output = Result<Option<TaxPolicy>, AppError>> + Send;

  fn save_tax_policy(&mut self,
                     policy: &TaxPolicy)
                     -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Обмен: AMM, стакан, витрины, свечи ---

  fn get_liquidity_pool(&mut self,
                        id: PoolId)
                        -> impl Future<Output = Result<Option<LiquidityPool>, AppError>> + Send;

  fn save_liquidity_pool(&mut self,
                         pool: &LiquidityPool)
                         -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_order_book(&mut self,
                    pair: &MarketPair)
                    -> impl Future<Output = Result<Option<OrderBook>, AppError>> + Send;

  fn save_order_book(&mut self,
                     book: &OrderBook)
                     -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_listing(&mut self,
                 id: ListingId)
                 -> impl Future<Output = Result<Option<Listing>, AppError>> + Send;

  fn save_listing(&mut self,
                  listing: &Listing)
                  -> impl Future<Output = Result<(), AppError>> + Send;

  fn upsert_candle(&mut self,
                   candle: &MarketCandle)
                   -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Реальный сектор: чертежи, склад, станции, крафт, добыча, услуги, подписки ---

  fn get_blueprint(&mut self,
                   id: BlueprintId)
                   -> impl Future<Output = Result<Option<BlueprintItem>, AppError>> + Send;

  fn save_blueprint(&mut self,
                    blueprint: &BlueprintItem)
                    -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_inventory_item(&mut self,
                        owner_id: AccountId,
                        blueprint_id: BlueprintId)
                        -> impl Future<Output = Result<Option<InventoryItem>, AppError>> + Send;

  fn save_inventory_item(&mut self,
                         item: &InventoryItem)
                         -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_item_instance(&mut self,
                       id: ItemInstanceId)
                       -> impl Future<Output = Result<Option<ItemInstance>, AppError>> + Send;

  fn save_item_instance(&mut self,
                        instance: &ItemInstance)
                        -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_craft_job(&mut self,
                   id: CraftJobId)
                   -> impl Future<Output = Result<Option<CraftJob>, AppError>> + Send;

  fn save_craft_job(&mut self, job: &CraftJob)
                    -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_resource_node(&mut self,
                       id: ResourceNodeId)
                       -> impl Future<Output = Result<Option<ResourceNode>, AppError>> + Send;

  fn save_resource_node(&mut self,
                        node: &ResourceNode)
                        -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_service_contract(
    &mut self,
    id: ServiceContractId)
    -> impl Future<Output = Result<Option<ServiceContract>, AppError>> + Send;

  fn save_service_contract(&mut self,
                           contract: &ServiceContract)
                           -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_subscription(&mut self,
                      id: SubscriptionId)
                      -> impl Future<Output = Result<Option<Subscription>, AppError>> + Send;

  fn save_subscription(&mut self,
                       sub: &Subscription)
                       -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Финансовый сектор: банки, депозиты, кредиты, скоринг, акции ---

  fn get_bank_profile(&mut self,
                      organization_id: AccountId)
                      -> impl Future<Output = Result<Option<BankProfile>, AppError>> + Send;

  fn save_bank_profile(&mut self,
                       bank: &BankProfile)
                       -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_deposit(&mut self,
                 id: DepositId)
                 -> impl Future<Output = Result<Option<Deposit>, AppError>> + Send;

  fn save_deposit(&mut self,
                  deposit: &Deposit)
                  -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_loan(&mut self, id: LoanId)
              -> impl Future<Output = Result<Option<Loan>, AppError>> + Send;

  fn save_loan(&mut self, loan: &Loan) -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_credit_score(&mut self,
                      account_id: AccountId)
                      -> impl Future<Output = Result<Option<CreditScore>, AppError>> + Send;

  fn save_credit_score(&mut self,
                       account_id: AccountId,
                       score: CreditScore)
                       -> impl Future<Output = Result<(), AppError>> + Send;

  fn get_equity_share(&mut self,
                      id: SecurityId)
                      -> impl Future<Output = Result<Option<EquityShare>, AppError>> + Send;

  fn save_equity_share(&mut self,
                       share: &EquityShare)
                       -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Макроэкономика и статистика ---

  fn get_state_demographics(
    &mut self,
    state_id: AccountId)
    -> impl Future<Output = Result<Option<StateDemographics>, AppError>> + Send;

  fn save_state_demographics(&mut self,
                             demographics: &StateDemographics)
                             -> impl Future<Output = Result<(), AppError>> + Send;

  fn save_macro_snapshot(&mut self,
                         snapshot: &MacroSnapshot)
                         -> impl Future<Output = Result<(), AppError>> + Send;

  fn save_net_worth_snapshot(&mut self,
                             snapshot: &AccountNetWorthSnapshot)
                             -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Transactional Outbox ---

  fn append_outbox_event(&mut self,
                         event: &OutboxEvent)
                         -> impl Future<Output = Result<(), AppError>> + Send;

  // --- Фиксация транзакции ---

  fn commit(self) -> impl Future<Output = Result<(), AppError>> + Send;
}
