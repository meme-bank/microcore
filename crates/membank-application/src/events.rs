use chrono::{
  DateTime,
  Utc,
};
use membank_domain::{
  entity::{
    economic::{
      allowance::AllowanceId,
      hold::HoldId,
      ledger::LedgerTransactionId,
      payment_intent::PaymentIntentId,
      wallet::WalletId,
    },
    exchange::{
      liquidity_pool::PoolId,
      order_book::MarketPair,
    },
    finance::{
      deposit::DepositId,
      loan::LoanId,
    },
    trading::{
      craft_job::CraftJobId,
      service_contract::ServiceContractId,
      subscription::SubscriptionId,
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
      SecurityId,
    },
    currency_code::CurrencyCode,
    money::Money,
  },
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OutboxEventId(pub Uuid);

/// Типизированное событие `Transactional Outbox`, записываемое в одной SQL-транзакции с операцией.
/// `membank-worker` асинхронно доставляет его как HMAC-вебхук магазинам/ботам или в GraphQL Subscriptions/SSE.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutboxEventKind
{
  TransferCompleted
  {
    tx_id: LedgerTransactionId,
    sender_wallet_id: WalletId,
    receiver_wallet_id: WalletId,
    amount: Money,
  },
  PaymentIntentSucceeded
  {
    intent_id: PaymentIntentId,
    app_id: AppClientId,
    merchant_id: AccountId,
    payer_id: AccountId,
    lot: AssetLot,
  },
  PaymentIntentHoldAuthorized
  {
    intent_id: PaymentIntentId,
    app_id: AppClientId,
    hold_id: HoldId,
    payer_id: AccountId,
    lot: AssetLot,
  },
  PaymentIntentCancelled
  {
    intent_id: PaymentIntentId,
    app_id: AppClientId,
  },
  AllowanceDebited
  {
    allowance_id: AllowanceId,
    app_id: AppClientId,
    wallet_id: WalletId,
    recipient_id: AccountId,
    amount: Money,
  },
  CurrencyRateUpdated
  {
    currency_code: CurrencyCode,
    official_rate: Decimal,
    fundamental_rate: Option<Decimal>,
  },
  AmmSwapExecuted
  {
    pool_id: PoolId,
    trader_id: AccountId,
    input_asset: AssetId,
    output_asset: AssetId,
    amount_in: Decimal,
    amount_out: Decimal,
  },
  OrderBookTraded
  {
    pair: MarketPair,
    trade_count: usize,
    vwap: Option<Decimal>,
  },
  CraftJobCompleted
  {
    job_id: CraftJobId,
    producer_id: AccountId,
    blueprint_id: BlueprintId,
    batch_count: u32,
  },
  ServiceContractCompleted
  {
    contract_id: ServiceContractId,
    client_id: AccountId,
    contractor_id: AccountId,
  },
  SubscriptionPaused
  {
    subscription_id: SubscriptionId,
    payer_id: AccountId,
    payee_id: AccountId,
  },
  BankInsolvencyDeclared
  {
    bank_id: AccountId,
    triggering_deposit_id: DepositId,
  },
  LoanLiquidated
  {
    loan_id: LoanId,
    borrower_id: AccountId,
    lender_id: AccountId,
    seized_hold_id: HoldId,
  },
  LoanDefaulted
  {
    loan_id: LoanId,
    borrower_id: AccountId,
    lender_id: AccountId,
  },
  DividendsDistributed
  {
    security_id: SecurityId,
    issuer_org_id: AccountId,
    total_gross: Money,
    shareholders_count: usize,
  },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEvent
{
  pub id: OutboxEventId,
  pub kind: OutboxEventKind,
  pub target_app_id: Option<AppClientId>,
  pub created_at: DateTime<Utc>,
}

impl OutboxEvent
{
  pub fn new(kind: OutboxEventKind, target_app_id: Option<AppClientId>) -> Self
  {
    let uuid_with_utc = uuid_v7_with_utc_gen();
    Self { id: OutboxEventId(uuid_with_utc.0),
           kind,
           target_app_id,
           created_at: uuid_with_utc.1 }
  }
}
