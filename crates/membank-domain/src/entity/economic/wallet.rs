use chrono::{
  DateTime,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::value::{
  account_id::AccountId,
  currency_code::CurrencyCode,
  money::{
    Money,
    MoneyError,
  },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WalletId(pub Uuid);

impl From<Uuid> for WalletId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<WalletId> for Uuid
{
  fn from(value: WalletId) -> Self { value.0 }
}

/// Назначение кошелька, определяющее политику безопасности.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WalletKind
{
  /// Обычный пользовательский или корпоративный кошелёк.
  Standard,
  /// Выделенный «автокошелёк» для делегированных списаний ботами и API-сервисами.
  OperationalAuto,
  /// Резервное хранилище обеспечения валюты (`ReserveVault`). Делегированные списания запрещены.
  ReserveVault,
  /// Счёт обязательного резервирования коммерческого банка. Делегированные списания запрещены.
  BankMandatoryReserve,
}

impl WalletKind
{
  pub fn supports_delegated_debit(self) -> bool
  {
    matches!(self, Self::Standard | Self::OperationalAuto)
  }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum WalletError
{
  #[error("Insufficient available funds: balance {available}, required {required}")]
  InsufficientFunds
  {
    available: Money, required: Money
  },
  #[error("Insufficient held funds: held {held}, required {required}")]
  InsufficientHeldFunds
  {
    held: Money, required: Money
  },
  #[error("Currency mismatch: wallet uses {expected}, got {actual}")]
  CurrencyMismatch
  {
    expected: CurrencyCode,
    actual: CurrencyCode,
  },
  #[error("Amount must be positive")]
  InvalidAmount,
  #[error("Initial balance cannot be negative")]
  NegativeInitialBalance,
  #[error("Wallet name must contain at least 3 non-whitespace characters")]
  InvalidName,
  #[error("Delegated API debits are forbidden for wallet kind {0:?}")]
  DelegatedDebitForbiddenForKind(WalletKind),
  #[error("Delegated API debits are disabled on this wallet")]
  DelegatedDebitDisabled,
  #[error("Money arithmetic error: {0}")]
  Money(#[from] MoneyError),
}

/// Кошелёк в одной конкретной валюте с разделением на доступный (`available`) и замороженный (`held`) остаток.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wallet
{
  pub id: WalletId,
  pub owner_id: AccountId,
  pub available: Money,
  pub held: Money,
  pub kind: WalletKind,
  pub allow_delegated_debit: bool,
  pub created_at: DateTime<Utc>,
  pub name: String,
  pub description: Option<String>,
}

impl Wallet
{
  fn validate_name(name: &str) -> Result<(), WalletError>
  {
    if name.trim().chars().count() < 3
    {
      return Err(WalletError::InvalidName);
    }
    Ok(())
  }

  pub fn new(owner_id: AccountId,
             initial_balance: Money,
             name: String,
             description: Option<String>)
             -> Result<Self, WalletError>
  {
    Self::new_with_kind(owner_id,
                        initial_balance,
                        WalletKind::Standard,
                        false,
                        name,
                        description)
  }

  /// Создать выделенный «автокошелёк» с разрешёнными делегированными API-списаниями по мандатам.
  pub fn new_auto_wallet(owner_id: AccountId,
                         initial_balance: Money,
                         name: String,
                         description: Option<String>)
                         -> Result<Self, WalletError>
  {
    Self::new_with_kind(owner_id,
                        initial_balance,
                        WalletKind::OperationalAuto,
                        true,
                        name,
                        description)
  }

  /// Создать защищённый кошелёк заданного типа (например, `ReserveVault` или `BankMandatoryReserve`).
  pub fn new_with_kind(owner_id: AccountId,
                       initial_balance: Money,
                       kind: WalletKind,
                       allow_delegated_debit: bool,
                       name: String,
                       description: Option<String>)
                       -> Result<Self, WalletError>
  {
    Self::validate_name(&name)?;
    if initial_balance.is_negative()
    {
      return Err(WalletError::NegativeInitialBalance);
    }
    if allow_delegated_debit && !kind.supports_delegated_debit()
    {
      return Err(WalletError::DelegatedDebitForbiddenForKind(kind));
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    let held = Money::zero(initial_balance.currency_code.clone());

    Ok(Self { id: WalletId::from(uuid_with_utc.0),
              owner_id,
              available: initial_balance,
              held,
              kind,
              allow_delegated_debit,
              created_at: uuid_with_utc.1,
              name,
              description })
  }

  pub fn currency_code(&self) -> &CurrencyCode { &self.available.currency_code }

  /// Суммарный баланс кошелька (`available + held`).
  pub fn total_balance(&self) -> Result<Money, WalletError>
  {
    Ok(self.available.try_add(&self.held)?)
  }

  fn validate_positive_same_currency(&self, amount: &Money) -> Result<(), WalletError>
  {
    if &amount.currency_code != self.currency_code()
    {
      return Err(WalletError::CurrencyMismatch { expected: self.currency_code().clone(),
                                                 actual: amount.currency_code.clone() });
    }
    if !amount.is_positive()
    {
      return Err(WalletError::InvalidAmount);
    }
    Ok(())
  }

  /// Зачислить средства на доступный баланс.
  pub fn deposit(&mut self, amount: &Money) -> Result<Money, WalletError>
  {
    self.validate_positive_same_currency(amount)?;
    self.available = self.available.try_add(amount)?;
    Ok(self.available.clone())
  }

  /// Списать средства с доступного баланса.
  pub fn withdraw(&mut self, amount: &Money) -> Result<Money, WalletError>
  {
    self.validate_positive_same_currency(amount)?;
    if self.available.amount < amount.amount
    {
      return Err(WalletError::InsufficientFunds { available: self.available.clone(),
                                                  required: amount.clone() });
    }
    self.available = self.available.try_sub(amount)?;
    Ok(self.available.clone())
  }

  /// Заморозить часть доступных средств в эскроу (`available -> held`).
  pub fn hold(&mut self, amount: &Money) -> Result<(), WalletError>
  {
    self.validate_positive_same_currency(amount)?;
    if self.available.amount < amount.amount
    {
      return Err(WalletError::InsufficientFunds { available: self.available.clone(),
                                                  required: amount.clone() });
    }
    self.available = self.available.try_sub(amount)?;
    self.held = self.held.try_add(amount)?;
    Ok(())
  }

  /// Разморозить средства обратно на доступный баланс (`held -> available`).
  pub fn release_hold(&mut self, amount: &Money) -> Result<(), WalletError>
  {
    self.validate_positive_same_currency(amount)?;
    if self.held.amount < amount.amount
    {
      return Err(WalletError::InsufficientHeldFunds { held: self.held.clone(),
                                                      required: amount.clone() });
    }
    self.held = self.held.try_sub(amount)?;
    self.available = self.available.try_add(amount)?;
    Ok(())
  }

  /// Окончательно списать ранее замороженные средства при исполнении сделки/залога (`held -> out`).
  pub fn capture_hold(&mut self, amount: &Money) -> Result<(), WalletError>
  {
    self.validate_positive_same_currency(amount)?;
    if self.held.amount < amount.amount
    {
      return Err(WalletError::InsufficientHeldFunds { held: self.held.clone(),
                                                      required: amount.clone() });
    }
    self.held = self.held.try_sub(amount)?;
    Ok(())
  }

  /// Включить или выключить возможность привязки мандатов `SpendingAllowance` к кошельку.
  pub fn set_delegated_debit(&mut self, enabled: bool) -> Result<(), WalletError>
  {
    if enabled && !self.kind.supports_delegated_debit()
    {
      return Err(WalletError::DelegatedDebitForbiddenForKind(self.kind));
    }
    self.allow_delegated_debit = enabled;
    Ok(())
  }

  pub fn ensure_delegated_debit_allowed(&self) -> Result<(), WalletError>
  {
    if !self.kind.supports_delegated_debit()
    {
      return Err(WalletError::DelegatedDebitForbiddenForKind(self.kind));
    }
    if !self.allow_delegated_debit
    {
      return Err(WalletError::DelegatedDebitDisabled);
    }
    Ok(())
  }

  /// Изменить название кошелька.
  pub fn change_name(&mut self, new_name: String) -> Result<(), WalletError>
  {
    Self::validate_name(&new_name)?;
    self.name = new_name;
    Ok(())
  }

  /// Изменить описание кошелька.
  pub fn change_description(&mut self, new_description: Option<String>)
  {
    self.description = new_description;
  }
}
