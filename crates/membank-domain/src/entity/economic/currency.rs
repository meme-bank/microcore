use std::collections::BTreeMap;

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
use uuid::Uuid;

use crate::{
  entity::economic::currency_rate_history_item::CurrencyRateHistoryItem,
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      Exchangeable,
    },
    currency_code::CurrencyCode,
    rate::BasisPoints,
  },
};

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum CurrencyError
{
  #[error("Invalid currency code: {0}")]
  InvalidCode(String),
  #[error("Exchange rate must be positive")]
  InvalidExchangeRate,
  #[error("Operation amount must be positive")]
  InvalidAmount,
  #[error("Cannot burn {requested} units of currency. Total supply: {supply}")]
  InsufficientSupplyForBurn
  {
    requested: Decimal, supply: Decimal
  },
  #[error("Asset {0:?} is not fungible and cannot be stored in a reserve vault")]
  NonFungibleReserveAsset(AssetId),
  #[error("Insufficient reserve of {asset:?}: available {available}, requested {requested}")]
  InsufficientReserve
  {
    asset: AssetId,
    available: Decimal,
    requested: Decimal,
  },
  #[error("Missing MLC valuation price for reserve asset {0:?}")]
  MissingAssetPrice(AssetId),
  #[error("Invalid hybrid rate parameter: {0}")]
  InvalidRateParameter(&'static str),
  #[error("Backing reserve insufficient for mint: required {required} of {asset:?}, available {available}")]
  InsufficientBackingReserve
  {
    asset: AssetId,
    required: Decimal,
    available: Decimal,
  },
  #[error("Pegged currency can only break peg when in ManagedPeg regime")]
  NotPegged,
  #[error("Leuro (MLC) exchange rate to itself is fixed at 1.0")]
  CannotChangeLeuroRate,
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Монетарный режим валюты.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonetaryRegime
{
  /// Гибридный плавающий курс: резервный якорь + авторазмытие при эмиссии + рыночный AMM/стакан.
  HybridFloating,
  /// Жёсткое 100%+ обеспечение в конкретном `Fungible`-активе (`MLC` или товарном `Blueprint`).
  /// Эмиссия заблокирована при нехватке резерва; держатели могут погашать валюту в резервный актив.
  CommodityBacked
  {
    backing_asset: AssetId,
    /// Сколько единиц `backing_asset` должно приходиться на 1 единицу валюты.
    units_per_currency: Decimal,
  },
  /// Привязка к целевому курсу к Левро в заданном коридоре (`target ± band_bps`).
  ManagedPeg
  {
    target_rate_to_leuro: Decimal,
    band_bps: BasisPoints,
  },
}

mod holdings_as_vec
{
  use std::collections::BTreeMap;

  use rust_decimal::Decimal;
  use serde::{
    Deserialize,
    Deserializer,
    Serialize,
    Serializer,
  };

  use crate::value::asset::AssetId;

  #[derive(Serialize, Deserialize)]
  struct HoldingEntry
  {
    asset: AssetId,
    amount: Decimal,
  }

  pub fn serialize<S>(map: &BTreeMap<AssetId, Decimal>, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer
  {
    let entries: Vec<HoldingEntry> = map.iter()
                                        .map(|(asset, amount)| {
                                          HoldingEntry { asset: asset.clone(),
                                                         amount: *amount }
                                        })
                                        .collect();
    entries.serialize(serializer)
  }

  pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<AssetId, Decimal>, D::Error>
    where D: Deserializer<'de>
  {
    let entries = Vec::<HoldingEntry>::deserialize(deserializer)?;
    Ok(entries.into_iter().map(|e| (e.asset, e.amount)).collect())
  }
}

/// Резервное хранилище обеспечения валюты (`ReserveVault`).
/// Поддерживает хранение Левро (`MLC`), других ликвидных валют и `Fungible` товарных активов (золотой стандарт).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReserveVault
{
  #[serde(with = "holdings_as_vec")]
  pub holdings: BTreeMap<AssetId, Decimal>,
}

impl ReserveVault
{
  pub fn new() -> Self { Self::default() }

  pub fn balance_of(&self, asset: &AssetId) -> Decimal
  {
    self.holdings.get(asset).copied().unwrap_or(Decimal::ZERO)
  }

  /// Пополнить резерв взаимозаменяемым активом.
  pub fn deposit(&mut self, asset: AssetId, amount: Decimal) -> Result<Decimal, CurrencyError>
  {
    if !asset.is_fungible()
    {
      return Err(CurrencyError::NonFungibleReserveAsset(asset));
    }
    if amount <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidAmount);
    }

    let current = self.balance_of(&asset);
    let updated = current.checked_add(amount).ok_or(CurrencyError::Overflow)?;
    self.holdings.insert(asset, updated);
    Ok(updated)
  }

  /// Изъять актив из резерва (например, при погашении или интервенции ЦБ).
  pub fn withdraw(&mut self, asset: &AssetId, amount: Decimal) -> Result<Decimal, CurrencyError>
  {
    if amount <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidAmount);
    }

    let available = self.balance_of(asset);
    if available < amount
    {
      return Err(CurrencyError::InsufficientReserve { asset: asset.clone(),
                                                      available,
                                                      requested: amount });
    }

    let updated = available - amount;
    if updated.is_zero()
    {
      self.holdings.remove(asset);
    }
    else
    {
      self.holdings.insert(asset.clone(), updated);
    }
    Ok(updated)
  }

  /// Оценить общую стоимость резервов в Левро (`MLC`).
  /// Для `AssetId::Currency(MLC)` цена автоматически равна `1.0`.
  pub fn total_value_in_leuro(&self,
                              prices_in_mlc: &BTreeMap<AssetId, Decimal>)
                              -> Result<Decimal, CurrencyError>
  {
    let mut total = Decimal::ZERO;

    for (asset, &qty) in &self.holdings
    {
      if qty.is_zero()
      {
        continue;
      }

      let unit_price = match asset
      {
        AssetId::Currency(code) if code.is_leuro() => Decimal::ONE,
        _ =>
        {
          let price = prices_in_mlc.get(asset)
                                   .copied()
                                   .ok_or_else(|| CurrencyError::MissingAssetPrice(asset.clone()))?;
          if price <= Decimal::ZERO
          {
            return Err(CurrencyError::InvalidExchangeRate);
          }
          price
        }
      };

      let asset_value = qty.checked_mul(unit_price).ok_or(CurrencyError::Overflow)?;
      total = total.checked_add(asset_value)
                   .ok_or(CurrencyError::Overflow)?;
    }

    Ok(total)
  }
}

/// Входные параметры для пересчёта гибридного курса (`HybridFloating`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridRateParams
{
  /// Подтверждённый реальный торговый оборот в этой валюте за последние 12 дней (1 игровой год) в `MLC`.
  pub turnover_mlc_12d: Decimal,
  /// Коэффициент экономического доверия `alpha` (обычно `0.05..=0.25`).
  pub trust_alpha: Decimal,
  /// Рыночный курс `R_market` (комбинация стакана VWAP и AMM TWAP), если были торги/ликвидность.
  pub market_rate: Option<Decimal>,
  /// Суммарная ликвидность/объём торгов `L` в `MLC` за последний игровой месяц.
  pub market_liquidity_mlc: Decimal,
  /// Калибровочный порог ликвидности `L_0` в `MLC` (при `L = L_0` вес рынка = `w_max / 2`).
  pub liquidity_anchor_l0: Decimal,
  /// Максимальный вес рынка `w_max` в `(0, 1]` (по умолчанию `0.85`).
  pub max_market_weight: Decimal,
}

impl HybridRateParams
{
  pub fn validate(&self) -> Result<(), CurrencyError>
  {
    if self.turnover_mlc_12d < Decimal::ZERO
    {
      return Err(CurrencyError::InvalidRateParameter("turnover_mlc_12d cannot be negative"));
    }
    if self.trust_alpha < Decimal::ZERO || self.trust_alpha > Decimal::ONE
    {
      return Err(CurrencyError::InvalidRateParameter("trust_alpha must be within [0, 1]"));
    }
    if let Some(mr) = self.market_rate
       && mr <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidExchangeRate);
    }
    if self.market_liquidity_mlc < Decimal::ZERO
    {
      return Err(CurrencyError::InvalidRateParameter("market_liquidity_mlc cannot be negative"));
    }
    if self.liquidity_anchor_l0 <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidRateParameter("liquidity_anchor_l0 must be positive"));
    }
    if self.max_market_weight <= Decimal::ZERO || self.max_market_weight > Decimal::ONE
    {
      return Err(CurrencyError::InvalidRateParameter("max_market_weight must be within (0, 1]"));
    }
    Ok(())
  }
}

/// Валюта, которая может быть использована в системе.
/// Каждая валюта имеет код (например, `MLC`, `TEH`, `KEK`), эмитента (государство, союз или
/// организацию), монетарный режим, резервное хранилище и курс к Левро (`MLC`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Currency
{
  pub code: CurrencyCode,
  pub issuer_id: AccountId,
  pub name: String,
  pub regime: MonetaryRegime,
  pub reserve_vault: ReserveVault,
  pub exchange_rate_to_leuro: Decimal,
  pub fundamental_rate_to_leuro: Option<Decimal>,
  pub total_supply: Decimal,
  pub monochrome_icon_id: Option<Uuid>,
  pub created_at: DateTime<Utc>,
  pub last_rate_update: DateTime<Utc>,
  pub legal_tender_ids: Vec<AccountId>,
}

impl Currency
{
  /// Создать новую валюту в режиме по умолчанию (`HybridFloating`).
  pub fn new(code: CurrencyCode,
             name: String,
             exchange_rate_to_leuro: Decimal,
             issuer_id: AccountId,
             symbol_icon_id: Option<Uuid>)
             -> Result<Self, CurrencyError>
  {
    Self::new_with_regime(code,
                          name,
                          exchange_rate_to_leuro,
                          issuer_id,
                          MonetaryRegime::HybridFloating,
                          symbol_icon_id)
  }

  /// Создать новую валюту с заданным монетарным режимом.
  pub fn new_with_regime(code: CurrencyCode,
                         name: String,
                         exchange_rate_to_leuro: Decimal,
                         issuer_id: AccountId,
                         regime: MonetaryRegime,
                         symbol_icon_id: Option<Uuid>)
                         -> Result<Self, CurrencyError>
  {
    if exchange_rate_to_leuro <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidExchangeRate);
    }

    match &regime
    {
      MonetaryRegime::CommodityBacked { backing_asset,
                                        units_per_currency, } =>
      {
        if !backing_asset.is_fungible()
        {
          return Err(CurrencyError::NonFungibleReserveAsset(backing_asset.clone()));
        }
        if *units_per_currency <= Decimal::ZERO
        {
          return Err(CurrencyError::InvalidAmount);
        }
      }
      MonetaryRegime::ManagedPeg { target_rate_to_leuro,
                                   .. } =>
      {
        if *target_rate_to_leuro <= Decimal::ZERO
        {
          return Err(CurrencyError::InvalidExchangeRate);
        }
      }
      MonetaryRegime::HybridFloating =>
      {}
    }

    let normalized_rate = if code.is_leuro()
    {
      Decimal::ONE
    }
    else
    {
      exchange_rate_to_leuro
    };

    let now = Utc::now();

    Ok(Self { code,
              name,
              regime,
              reserve_vault: ReserveVault::new(),
              exchange_rate_to_leuro: normalized_rate,
              fundamental_rate_to_leuro: None,
              issuer_id,
              monochrome_icon_id: symbol_icon_id,
              created_at: now,
              last_rate_update: now,
              total_supply: Decimal::ZERO,
              legal_tender_ids: Vec::new() })
  }

  /// Добавить государство, где эта валюта является законным платёжным средством.
  pub fn add_legal_tender(&mut self, legal_tender_id: AccountId)
  {
    if !self.legal_tender_ids.contains(&legal_tender_id)
    {
      self.legal_tender_ids.push(legal_tender_id);
    }
  }

  /// Удалить государство из списка юрисдикций законного платёжного средства.
  pub fn remove_legal_tender(&mut self, legal_tender_id: AccountId)
  {
    self.legal_tender_ids.retain(|&id| id != legal_tender_id);
  }

  /// Изменить эмитента валюты.
  pub fn change_issuer(&mut self, new_issuer_id: AccountId) { self.issuer_id = new_issuer_id; }

  /// Изменить название валюты.
  pub fn change_name(&mut self, new_name: String) { self.name = new_name; }

  /// Изменить иконку валюты.
  pub fn change_icon(&mut self, new_icon_id: Option<Uuid>)
  {
    self.monochrome_icon_id = new_icon_id;
  }

  /// Пополнить резервное хранилище валюты.
  pub fn deposit_reserve(&mut self,
                         asset: AssetId,
                         amount: Decimal)
                         -> Result<Decimal, CurrencyError>
  {
    self.reserve_vault.deposit(asset, amount)
  }

  /// Изъять резервный актив (для `CommodityBacked` проверяет сохранение 100% покрытия).
  pub fn withdraw_reserve(&mut self,
                          asset: &AssetId,
                          amount: Decimal)
                          -> Result<Decimal, CurrencyError>
  {
    if let MonetaryRegime::CommodityBacked { backing_asset,
                                             units_per_currency, } = &self.regime
       && backing_asset == asset
    {
      let required = self.total_supply
                         .checked_mul(*units_per_currency)
                         .ok_or(CurrencyError::Overflow)?;
      let available = self.reserve_vault.balance_of(asset);
      if available < amount || available - amount < required
      {
        return Err(CurrencyError::InsufficientBackingReserve { asset: asset.clone(),
                                                               required,
                                                               available:
                                                                 available.saturating_sub(amount) });
      }
    }

    self.reserve_vault.withdraw(asset, amount)
  }

  /// Вычислить фундаментальный курс `R_fund = (V_reserves + alpha * V_turnover) / S_total`.
  pub fn calculate_fundamental_rate(&self,
                                    reserve_value_mlc: Decimal,
                                    turnover_mlc_12d: Decimal,
                                    trust_alpha: Decimal)
                                    -> Result<Decimal, CurrencyError>
  {
    if self.code.is_leuro()
    {
      return Ok(Decimal::ONE);
    }
    if reserve_value_mlc < Decimal::ZERO
    {
      return Err(CurrencyError::InvalidRateParameter("reserve_value_mlc cannot be negative"));
    }
    if turnover_mlc_12d < Decimal::ZERO
    {
      return Err(CurrencyError::InvalidRateParameter("turnover_mlc_12d cannot be negative"));
    }
    if trust_alpha < Decimal::ZERO || trust_alpha > Decimal::ONE
    {
      return Err(CurrencyError::InvalidRateParameter("trust_alpha must be within [0, 1]"));
    }
    if self.total_supply.is_zero()
    {
      return Ok(self.exchange_rate_to_leuro);
    }

    let anchor = turnover_mlc_12d.checked_mul(trust_alpha)
                                 .ok_or(CurrencyError::Overflow)?;
    let numerator = reserve_value_mlc.checked_add(anchor)
                                     .ok_or(CurrencyError::Overflow)?;
    numerator.checked_div(self.total_supply)
             .ok_or(CurrencyError::Overflow)
  }

  /// Пересчитать официальный курс по гибридной формуле (`R_official = w * R_market + (1 - w) * R_fund`)
  /// с учётом монетарного режима валюты.
  pub fn recalculate_exchange_rate(&mut self,
                                   prices_in_mlc: &BTreeMap<AssetId, Decimal>,
                                   params: &HybridRateParams)
                                   -> Result<CurrencyRateHistoryItem, CurrencyError>
  {
    if self.code.is_leuro()
    {
      return Ok(CurrencyRateHistoryItem::with_fundamental(self.code.clone(),
                                                          Decimal::ONE,
                                                          Some(Decimal::ONE)));
    }
    params.validate()?;

    let reserve_value_mlc = self.reserve_vault.total_value_in_leuro(prices_in_mlc)?;
    let r_fund = self.calculate_fundamental_rate(reserve_value_mlc,
                                                 params.turnover_mlc_12d,
                                                 params.trust_alpha)?;

    let r_official = match &self.regime
    {
      MonetaryRegime::HybridFloating =>
      {
        match params.market_rate
        {
          Some(r_market) if params.market_liquidity_mlc > Decimal::ZERO =>
          {
            let denom = params.market_liquidity_mlc
                              .checked_add(params.liquidity_anchor_l0)
                              .ok_or(CurrencyError::Overflow)?;
            let w = params.max_market_weight
                          .checked_mul(params.market_liquidity_mlc)
                          .ok_or(CurrencyError::Overflow)?
                          .checked_div(denom)
                          .ok_or(CurrencyError::Overflow)?;
            let one_minus_w = Decimal::ONE - w;
            let market_part = w.checked_mul(r_market).ok_or(CurrencyError::Overflow)?;
            let fund_part = one_minus_w.checked_mul(r_fund)
                                       .ok_or(CurrencyError::Overflow)?;
            market_part.checked_add(fund_part)
                       .ok_or(CurrencyError::Overflow)?
          }
          _ => r_fund,
        }
      }
      MonetaryRegime::CommodityBacked { backing_asset,
                                        units_per_currency, } =>
      {
        let unit_price = match backing_asset
        {
          AssetId::Currency(code) if code.is_leuro() => Decimal::ONE,
          _ =>
          {
            prices_in_mlc.get(backing_asset)
                         .copied()
                         .ok_or_else(|| CurrencyError::MissingAssetPrice(backing_asset.clone()))?
          }
        };
        units_per_currency.checked_mul(unit_price)
                          .ok_or(CurrencyError::Overflow)?
      }
      MonetaryRegime::ManagedPeg { target_rate_to_leuro,
                                   band_bps, } =>
      {
        let band_ratio = band_bps.as_ratio();
        let lower = target_rate_to_leuro.checked_mul(Decimal::ONE - band_ratio)
                                        .ok_or(CurrencyError::Overflow)?;
        let upper = target_rate_to_leuro.checked_mul(Decimal::ONE + band_ratio)
                                        .ok_or(CurrencyError::Overflow)?;
        let raw = params.market_rate.unwrap_or(*target_rate_to_leuro);
        raw.clamp(lower, upper)
      }
    };

    if r_official <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidExchangeRate);
    }

    self.exchange_rate_to_leuro = r_official;
    self.fundamental_rate_to_leuro = Some(r_fund);
    self.last_rate_update = Utc::now();

    Ok(CurrencyRateHistoryItem::with_fundamental(self.code.clone(), r_official, Some(r_fund)))
  }

  /// Ручное обновление курса (запрещено для Левро `MLC`).
  pub fn update_exchange_rate(&mut self,
                              new_rate: Decimal)
                              -> Result<CurrencyRateHistoryItem, CurrencyError>
  {
    if self.code.is_leuro()
    {
      return Err(CurrencyError::CannotChangeLeuroRate);
    }
    if new_rate <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidExchangeRate);
    }
    self.exchange_rate_to_leuro = new_rate;
    self.last_rate_update = Utc::now();
    Ok(CurrencyRateHistoryItem::with_fundamental(self.code.clone(),
                                                 new_rate,
                                                 self.fundamental_rate_to_leuro))
  }

  /// Срыв привязки курса (валютный кризис при исчерпании интервенционного резерва):
  /// переводит валюту из `ManagedPeg` в `HybridFloating`.
  pub fn break_peg(&mut self) -> Result<(), CurrencyError>
  {
    if !matches!(self.regime, MonetaryRegime::ManagedPeg { .. })
    {
      return Err(CurrencyError::NotPegged);
    }
    self.regime = MonetaryRegime::HybridFloating;
    Ok(())
  }

  /// Проверить достаточность резервов перед эмиссией в режиме `CommodityBacked`.
  fn ensure_backing_for_supply(&self, target_supply: Decimal) -> Result<(), CurrencyError>
  {
    if let MonetaryRegime::CommodityBacked { backing_asset,
                                             units_per_currency, } = &self.regime
    {
      let required = target_supply.checked_mul(*units_per_currency)
                                  .ok_or(CurrencyError::Overflow)?;
      let available = self.reserve_vault.balance_of(backing_asset);
      if available < required
      {
        return Err(CurrencyError::InsufficientBackingReserve { asset: backing_asset.clone(),
                                                               required,
                                                               available });
      }
    }
    Ok(())
  }

  /// Эмитировать новую валюту, увеличивая общий объём предложения.
  /// В режиме `CommodityBacked` блокирует печать при нехватке обеспечения в `ReserveVault`.
  pub fn mint(&mut self, amount: Decimal) -> Result<(), CurrencyError>
  {
    if amount <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidAmount);
    }
    let new_supply = self.total_supply
                         .checked_add(amount)
                         .ok_or(CurrencyError::Overflow)?;
    self.ensure_backing_for_supply(new_supply)?;
    self.total_supply = new_supply;
    Ok(())
  }

  /// Эмитировать валюту с мгновенным инфляционным размытием курса и записью истории.
  pub fn mint_with_dilution(&mut self,
                            amount: Decimal,
                            prices_in_mlc: &BTreeMap<AssetId, Decimal>,
                            turnover_mlc_12d: Decimal,
                            trust_alpha: Decimal)
                            -> Result<CurrencyRateHistoryItem, CurrencyError>
  {
    let old_supply = self.total_supply;
    self.mint(amount)?;

    if self.code.is_leuro()
    {
      return Ok(CurrencyRateHistoryItem::with_fundamental(self.code.clone(),
                                                          Decimal::ONE,
                                                          Some(Decimal::ONE)));
    }

    let reserve_value_mlc = self.reserve_vault.total_value_in_leuro(prices_in_mlc)?;
    let r_fund = self.calculate_fundamental_rate(reserve_value_mlc, turnover_mlc_12d, trust_alpha)?;
    self.fundamental_rate_to_leuro = Some(r_fund);

    // В режиме HybridFloating необеспеченная допэмиссия мгновенно размывает курс
    // пропорционально S_old / S_new (если до этого уже была денежная масса).
    if matches!(self.regime, MonetaryRegime::HybridFloating) && old_supply > Decimal::ZERO
    {
      let dilution_factor = old_supply.checked_div(self.total_supply)
                                      .ok_or(CurrencyError::Overflow)?;
      let diluted_rate = self.exchange_rate_to_leuro
                             .checked_mul(dilution_factor)
                             .ok_or(CurrencyError::Overflow)?;
      // Курс не падает ниже фактического резервного обеспечения `r_fund`.
      self.exchange_rate_to_leuro = diluted_rate.max(r_fund);
    }

    self.last_rate_update = Utc::now();
    Ok(CurrencyRateHistoryItem::with_fundamental(self.code.clone(),
                                                 self.exchange_rate_to_leuro,
                                                 Some(r_fund)))
  }

  /// Вычислить количество резервного актива к выдаче при погашении валюты (`CommodityBacked`).
  pub fn redemption_amount(&self,
                           currency_amount: Decimal)
                           -> Result<(AssetId, Decimal), CurrencyError>
  {
    if currency_amount <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidAmount);
    }
    match &self.regime
    {
      MonetaryRegime::CommodityBacked { backing_asset,
                                        units_per_currency, } =>
      {
        let out = currency_amount.checked_mul(*units_per_currency)
                                 .ok_or(CurrencyError::Overflow)?;
        Ok((backing_asset.clone(), out))
      }
      _ =>
      {
        Err(CurrencyError::InvalidRateParameter("redemption is only available for CommodityBacked currencies"))
      }
    }
  }

  /// Сжечь валюту, уменьшая общий объём предложения.
  pub fn burn(&mut self, amount: Decimal) -> Result<(), CurrencyError>
  {
    if amount <= Decimal::ZERO
    {
      return Err(CurrencyError::InvalidAmount);
    }
    if amount > self.total_supply
    {
      return Err(CurrencyError::InsufficientSupplyForBurn { requested: amount,
                                                            supply: self.total_supply });
    }
    self.total_supply -= amount;
    Ok(())
  }
}

impl Exchangeable for Currency
{
  fn asset_id(&self) -> AssetId { AssetId::Currency(self.code.clone()) }

  fn is_fungible(&self) -> bool { true }

  fn is_divisible(&self) -> bool { true }
}
