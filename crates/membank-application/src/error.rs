use membank_domain::{
  entity::{
    economic::{
      allowance::AllowanceError,
      currency::CurrencyError,
      hold::HoldError,
      ledger::LedgerError,
      payment_intent::PaymentIntentError,
      tax::TaxError,
      wallet::WalletError,
    },
    exchange::{
      liquidity_pool::PoolError,
      order_book::OrderBookError,
    },
    finance::{
      deposit::DepositError,
      loan::LoanError,
    },
    trading::{
      blueprint_item::BlueprintError,
      craft_job::CraftJobError,
      item_instance::ItemInstanceError,
    },
  },
  value::{
    asset::AssetError,
    money::MoneyError,
    quantity::QuantityTypeError,
  },
};
use thiserror::Error;

/// Ошибки прикладного слоя (use-cases), объединяющие доменные инварианты и ошибки хранилища.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum AppError
{
  #[error("Entity not found: {0}")]
  NotFound(&'static str),
  #[error("Unauthorized operation: {0}")]
  Unauthorized(&'static str),
  #[error("Validation error: {0}")]
  Validation(&'static str),
  #[error("Conflict: {0}")]
  Conflict(String),
  #[error("Repository error: {0}")]
  Repository(String),

  #[error(transparent)]
  Wallet(#[from] WalletError),
  #[error(transparent)]
  Currency(#[from] CurrencyError),
  #[error(transparent)]
  Hold(#[from] HoldError),
  #[error(transparent)]
  Allowance(#[from] AllowanceError),
  #[error(transparent)]
  PaymentIntent(#[from] PaymentIntentError),
  #[error(transparent)]
  Ledger(#[from] LedgerError),
  #[error(transparent)]
  Tax(#[from] TaxError),
  #[error(transparent)]
  Pool(#[from] PoolError),
  #[error(transparent)]
  OrderBook(#[from] OrderBookError),
  #[error(transparent)]
  Blueprint(#[from] BlueprintError),
  #[error(transparent)]
  ItemInstance(#[from] ItemInstanceError),
  #[error(transparent)]
  CraftJob(#[from] CraftJobError),
  #[error(transparent)]
  Deposit(#[from] DepositError),
  #[error(transparent)]
  Loan(#[from] LoanError),
  #[error(transparent)]
  Money(#[from] MoneyError),
  #[error(transparent)]
  Asset(#[from] AssetError),
  #[error(transparent)]
  Quantity(#[from] QuantityTypeError),
}
