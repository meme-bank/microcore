use std::collections::BTreeMap;

use chrono::{
  DateTime,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::value::{
  account_id::{
    AccountId,
    AppClientId,
  },
  asset::{
    AssetAmount,
    AssetId,
    AssetLot,
  },
  quantity::QuantityType,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LedgerTransactionId(pub Uuid);

impl From<Uuid> for LedgerTransactionId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<LedgerTransactionId> for Uuid
{
  fn from(value: LedgerTransactionId) -> Self { value.0 }
}

/// Направление движения актива в бухгалтерской проводке.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedgerEntryDirection
{
  /// Списание / уход актива с аккаунта.
  Debit,
  /// Зачисление / приход актива на аккаунт.
  Credit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedgerTransactionKind
{
  Transfer,
  Exchange,
  Mint,
  Burn,
  Tax,
  Royalty,
  CraftTransform,
  Extraction,
  PaymentIntent,
  DelegatedDebit,
  Subscription,
  Interest,
  Dividend,
  LoanDisbursement,
  LoanRepayment,
  Liquidation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry
{
  pub account_id: AccountId,
  pub direction: LedgerEntryDirection,
  pub lot: AssetLot,
}

impl LedgerEntry
{
  pub fn debit(account_id: AccountId, lot: AssetLot) -> Self
  {
    Self { account_id,
           direction: LedgerEntryDirection::Debit,
           lot }
  }

  pub fn credit(account_id: AccountId, lot: AssetLot) -> Self
  {
    Self { account_id,
           direction: LedgerEntryDirection::Credit,
           lot }
  }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum LedgerError
{
  #[error("Ledger transaction must contain at least 2 entries")]
  InsufficientEntries,
  #[error("Unbalanced ledger transaction for asset {asset:?}")]
  UnbalancedAsset
  {
    asset: AssetId
  },
  #[error("Conflicting quantity unit types for blueprint asset {asset:?}")]
  ConflictingQuantityUnits
  {
    asset: AssetId
  },
  #[error("Mint/Extraction transaction must debit AccountId::SYSTEM")]
  MissingSystemDebit,
  #[error("Burn transaction must credit AccountId::SYSTEM")]
  MissingSystemCredit,
  #[error("Arithmetic overflow during balance verification")]
  Overflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignedAssetBalance
{
  Currency(Decimal),
  Pieces(i128),
  Weight(Decimal),
  Volume(Decimal),
  Shares(i128),
  Unique(i64),
}

impl SignedAssetBalance
{
  fn from_amount(amount: AssetAmount, direction: LedgerEntryDirection) -> Self
  {
    let sign: i64 = match direction
    {
      LedgerEntryDirection::Debit => -1,
      LedgerEntryDirection::Credit => 1,
    };
    let sign_dec = Decimal::from(sign);

    match amount
    {
      AssetAmount::Currency(v) => Self::Currency(v * sign_dec),
      AssetAmount::Quantity(QuantityType::Pieces(v)) => Self::Pieces(i128::from(v) * i128::from(sign)),
      AssetAmount::Quantity(QuantityType::Weight(v)) => Self::Weight(v * sign_dec),
      AssetAmount::Quantity(QuantityType::Volume(v)) => Self::Volume(v * sign_dec),
      AssetAmount::Shares(v) => Self::Shares(i128::from(v) * i128::from(sign)),
      AssetAmount::Unique => Self::Unique(sign),
    }
  }

  fn try_merge(self, other: Self, asset: &AssetId) -> Result<Self, LedgerError>
  {
    match (self, other)
    {
      (Self::Currency(a), Self::Currency(b)) => a.checked_add(b)
                                                 .map(Self::Currency)
                                                 .ok_or(LedgerError::Overflow),
      (Self::Pieces(a), Self::Pieces(b)) => a.checked_add(b)
                                             .map(Self::Pieces)
                                             .ok_or(LedgerError::Overflow),
      (Self::Weight(a), Self::Weight(b)) => a.checked_add(b)
                                             .map(Self::Weight)
                                             .ok_or(LedgerError::Overflow),
      (Self::Volume(a), Self::Volume(b)) => a.checked_add(b)
                                             .map(Self::Volume)
                                             .ok_or(LedgerError::Overflow),
      (Self::Shares(a), Self::Shares(b)) => a.checked_add(b)
                                             .map(Self::Shares)
                                             .ok_or(LedgerError::Overflow),
      (Self::Unique(a), Self::Unique(b)) => a.checked_add(b)
                                             .map(Self::Unique)
                                             .ok_or(LedgerError::Overflow),
      _ => Err(LedgerError::ConflictingQuantityUnits { asset: asset.clone() }),
    }
  }

  fn is_zero(self) -> bool
  {
    match self
    {
      Self::Currency(v) | Self::Weight(v) | Self::Volume(v) => v.is_zero(),
      Self::Pieces(v) | Self::Shares(v) => v == 0,
      Self::Unique(v) => v == 0,
    }
  }
}

/// Неизменяемая бухгалтерская транзакция двойной записи.
/// Инвариант: по каждому `AssetId` сумма дебетов строго равна сумме кредитов.
/// Для `Mint`/`Extraction` балансирующий дебет проводится по `AccountId::SYSTEM`,
/// для `Burn` — балансирующий кредит по `AccountId::SYSTEM`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerTransaction
{
  pub id: LedgerTransactionId,
  pub kind: LedgerTransactionKind,
  pub entries: Vec<LedgerEntry>,
  pub initiated_by_app_id: Option<AppClientId>,
  pub reference_id: Option<Uuid>,
  pub description: Option<String>,
  pub recorded_at: DateTime<Utc>,
}

impl LedgerTransaction
{
  pub fn new(kind: LedgerTransactionKind,
             entries: Vec<LedgerEntry>,
             initiated_by_app_id: Option<AppClientId>,
             reference_id: Option<Uuid>,
             description: Option<String>)
             -> Result<Self, LedgerError>
  {
    if entries.len() < 2
    {
      return Err(LedgerError::InsufficientEntries);
    }

    match kind
    {
      LedgerTransactionKind::Mint | LedgerTransactionKind::Extraction =>
      {
        let has_sys_debit = entries.iter().any(|e| {
                                            e.account_id.is_system()
                                            && e.direction == LedgerEntryDirection::Debit
                                          });
        if !has_sys_debit
        {
          return Err(LedgerError::MissingSystemDebit);
        }
      }
      LedgerTransactionKind::Burn =>
      {
        let has_sys_credit = entries.iter().any(|e| {
                                             e.account_id.is_system()
                                             && e.direction == LedgerEntryDirection::Credit
                                           });
        if !has_sys_credit
        {
          return Err(LedgerError::MissingSystemCredit);
        }
      }
      _ => {}
    }

    let mut balances: BTreeMap<AssetId, SignedAssetBalance> = BTreeMap::new();
    for entry in &entries
    {
      let delta = SignedAssetBalance::from_amount(entry.lot.amount, entry.direction);
      match balances.get(&entry.lot.asset).copied()
      {
        Some(existing) =>
        {
          let merged = existing.try_merge(delta, &entry.lot.asset)?;
          balances.insert(entry.lot.asset.clone(), merged);
        }
        None =>
        {
          balances.insert(entry.lot.asset.clone(), delta);
        }
      }
    }

    for (asset, balance) in balances
    {
      if !balance.is_zero()
      {
        return Err(LedgerError::UnbalancedAsset { asset });
      }
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();

    Ok(Self { id: LedgerTransactionId(uuid_with_utc.0),
              kind,
              entries,
              initiated_by_app_id,
              reference_id,
              description,
              recorded_at: uuid_with_utc.1 })
  }

  /// Удобный конструктор для простого двустороннего перевода одного актива.
  pub fn simple_transfer(kind: LedgerTransactionKind,
                         from: AccountId,
                         to: AccountId,
                         lot: AssetLot,
                         initiated_by_app_id: Option<AppClientId>,
                         reference_id: Option<Uuid>,
                         description: Option<String>)
                         -> Result<Self, LedgerError>
  {
    Self::new(kind,
              vec![LedgerEntry::debit(from, lot.clone()),
                   LedgerEntry::credit(to, lot)],
              initiated_by_app_id,
              reference_id,
              description)
  }
}
