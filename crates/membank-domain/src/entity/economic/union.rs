use std::collections::{
  BTreeMap,
  BTreeSet,
};

use chrono::{
  DateTime,
  Utc,
};
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

use crate::value::{
  account_id::AccountId,
  currency_code::CurrencyCode,
  rate::BasisPoints,
};

/// Модульные экономические договоры объединения, исполняемые ядром НБМ.
/// Состав участников, роли и политические голосования ведутся на стороне Auth-сервера / бюрократической платформы.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnionTreaties
{
  /// Зона свободной торговли между участниками.
  pub free_trade_area: bool,
  /// Льготная внутренняя пошлина внутри ЗСТ (обычно `0 bps`).
  pub internal_tariff_bps: BasisPoints,
  /// Единая внешняя пошлина Таможенного союза (если задана).
  pub common_external_tariff_bps: Option<BasisPoints>,
  /// Код общей валюты Валютного союза (если создан).
  pub shared_currency_code: Option<CurrencyCode>,
  /// Единое пространство патентов (`Copyright`) и лицензий.
  pub shared_jurisdiction: bool,
  /// Субъекты под коллективными экономическими санкциями/эмбарго союза.
  pub sanctioned_accounts: BTreeSet<AccountId>,
}

impl Default for UnionTreaties
{
  fn default() -> Self
  {
    Self { free_trade_area: false,
           internal_tariff_bps: BasisPoints::ZERO,
           common_external_tariff_bps: None,
           shared_currency_code: None,
           shared_jurisdiction: false,
           sanctioned_accounts: BTreeSet::new() }
  }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum UnionError
{
  #[error("Contribution amount must be positive")]
  InvalidContribution,
  #[error("State {0} is not recorded as a member in this union economic profile")]
  NotMember(AccountId),
  #[error("State {state_id} cannot clear exit while owing {outstanding_debt_mlc} MLC to union")]
  OutstandingDebtBlocksExit
  {
    state_id: AccountId, outstanding_debt_mlc: Decimal
  },
  #[error("Account {0} is under collective sanctions of this union")]
  SanctionedAccount(AccountId),
}

/// Экономический профиль межгосударственного объединения на стороне `microcore`.
/// Идентичность союза (`union_account_id`), членство и голосования принадлежат Auth-серверу;
/// банк хранит только экономические договоры, санкции и бухгалтерский учёт вкладов в резервы.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnionEconomicProfile
{
  pub union_account_id: AccountId,
  pub treaties: UnionTreaties,
  /// Кэшированный/синхронизированный из Auth-сервера состав государств-участников.
  pub member_state_ids: BTreeSet<AccountId>,
  /// Бухгалтерский учёт вкладов государств в общий `ReserveVault` / стабфонд союза (в `MLC`).
  pub reserve_contributions_mlc: BTreeMap<AccountId, Decimal>,
  pub updated_at: DateTime<Utc>,
}

impl UnionEconomicProfile
{
  pub fn new(union_account_id: AccountId,
             initial_members: impl IntoIterator<Item = AccountId>,
             treaties: UnionTreaties)
             -> Self
  {
    Self { union_account_id,
           treaties,
           member_state_ids: initial_members.into_iter().collect(),
           reserve_contributions_mlc: BTreeMap::new(),
           updated_at: Utc::now() }
  }

  pub fn is_member(&self, state_id: AccountId) -> bool
  {
    self.member_state_ids.contains(&state_id)
  }

  /// Синхронизировать актуальный состав участников от Auth-сервера (например, по вебхуку/событию).
  pub fn sync_members(&mut self,
                      members: impl IntoIterator<Item = AccountId>,
                      now: DateTime<Utc>)
  {
    self.member_state_ids = members.into_iter().collect();
    self.updated_at = now;
  }

  /// Учесть пополнение общего резерва / стабфонда союза государством-участником.
  pub fn record_reserve_contribution(&mut self,
                                     state_id: AccountId,
                                     amount_mlc: Decimal,
                                     now: DateTime<Utc>)
                                     -> Result<Decimal, UnionError>
  {
    if amount_mlc <= Decimal::ZERO
    {
      return Err(UnionError::InvalidContribution);
    }
    if !self.is_member(state_id)
    {
      return Err(UnionError::NotMember(state_id));
    }

    let entry = self.reserve_contributions_mlc
                    .entry(state_id)
                    .or_insert(Decimal::ZERO);
    *entry += amount_mlc;
    self.updated_at = now;
    Ok(*entry)
  }

  pub fn contribution_of(&self, state_id: AccountId) -> Decimal
  {
    self.reserve_contributions_mlc
        .get(&state_id)
        .copied()
        .unwrap_or(Decimal::ZERO)
  }

  /// Определить применимую таможенную пошлину с учётом ЗСТ, Таможенного союза и санкций.
  pub fn effective_tariff_override(&self,
                                   origin_state: AccountId,
                                   destination_state: AccountId)
                                   -> Result<Option<BasisPoints>, UnionError>
  {
    if self.treaties.sanctioned_accounts.contains(&origin_state)
    {
      return Err(UnionError::SanctionedAccount(origin_state));
    }
    if self.treaties.sanctioned_accounts.contains(&destination_state)
    {
      return Err(UnionError::SanctionedAccount(destination_state));
    }

    let origin_in = self.is_member(origin_state);
    let dest_in = self.is_member(destination_state);

    if origin_in && dest_in
    {
      if self.treaties.free_trade_area || self.treaties.common_external_tariff_bps.is_some()
      {
        return Ok(Some(self.treaties.internal_tariff_bps));
      }
      return Ok(None);
    }

    if (origin_in || dest_in)
      && let Some(cet) = self.treaties.common_external_tariff_bps
    {
      return Ok(Some(cet));
    }

    Ok(None)
  }

  /// Финансовый клиринг при выходе государства из союза (вызывается по запросу Auth/бюрократии):
  /// блокирует расчёт при наличии долга перед союзом и возвращает сумму вклада в резерв к возврату.
  pub fn settle_member_exit(&mut self,
                            state_id: AccountId,
                            outstanding_debt_mlc: Decimal,
                            now: DateTime<Utc>)
                            -> Result<Decimal, UnionError>
  {
    if !self.is_member(state_id)
    {
      return Err(UnionError::NotMember(state_id));
    }
    if outstanding_debt_mlc > Decimal::ZERO
    {
      return Err(UnionError::OutstandingDebtBlocksExit { state_id,
                                                         outstanding_debt_mlc });
    }

    self.member_state_ids.remove(&state_id);
    let returned = self.reserve_contributions_mlc
                       .remove(&state_id)
                       .unwrap_or(Decimal::ZERO);
    self.updated_at = now;
    Ok(returned)
  }
}
