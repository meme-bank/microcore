use std::collections::BTreeMap;

use chrono::{
  DateTime,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use rust_decimal::{
  Decimal,
  RoundingStrategy,
};
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::value::{
  account_id::AccountId,
  asset::{
    AssetId,
    Exchangeable,
  },
  rate::BasisPoints,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PoolId(pub Uuid);

impl From<Uuid> for PoolId
{
  fn from(value: Uuid) -> Self { Self(value) }
}

impl From<PoolId> for Uuid
{
  fn from(value: PoolId) -> Self { value.0 }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum PoolError
{
  #[error("Pool assets must both be fungible")]
  NonFungibleAsset,
  #[error("Pool assets must be distinct")]
  IdenticalAssets,
  #[error("Pool fee {0} bps must be strictly less than 10000 bps (100%)")]
  InvalidFee(u32),
  #[error("Amount must be positive")]
  InvalidAmount,
  #[error("Asset {0:?} does not belong to this liquidity pool")]
  AssetNotInPool(AssetId),
  #[error("Pool has no liquidity")]
  EmptyPool,
  #[error("Insufficient LP shares: available {available}, requested {requested}")]
  InsufficientLpShares
  {
    available: Decimal,
    requested: Decimal,
  },
  #[error("Output amount {actual_out} is below slippage floor {min_amount_out}")]
  SlippageExceeded
  {
    actual_out: Decimal,
    min_amount_out: Decimal,
  },
  #[error("Swap output rounds to zero")]
  ZeroOutput,
  #[error("Arithmetic overflow")]
  Overflow,
}

/// Котировка обмена в AMM-пуле.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapQuote
{
  pub input_asset: AssetId,
  pub output_asset: AssetId,
  pub amount_in: Decimal,
  pub fee_amount: Decimal,
  pub amount_out: Decimal,
  pub effective_price: Decimal,
}

/// AMM-пул ликвидности постоянного произведения (`x * y = k`) для мгновенного обмена
/// любой пары взаимозаменяемых активов (валюты к `MLC`, биржевое сырьё).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiquidityPool
{
  pub id: PoolId,
  pub asset_a: AssetId,
  pub asset_b: AssetId,
  pub reserve_a: Decimal,
  pub reserve_b: Decimal,
  pub fee_bps: BasisPoints,
  pub total_lp_shares: Decimal,
  pub lp_balances: BTreeMap<AccountId, Decimal>,
  pub created_at: DateTime<Utc>,
}

/// Безопасный квадратный корень на `Decimal` методом Ньютона (без `f64`).
fn decimal_sqrt(value: Decimal) -> Result<Decimal, PoolError>
{
  if value < Decimal::ZERO
  {
    return Err(PoolError::InvalidAmount);
  }
  if value.is_zero()
  {
    return Ok(Decimal::ZERO);
  }

  let two = Decimal::from(2);
  let mut guess = if value > Decimal::ONE
  {
    value / two
  }
  else
  {
    Decimal::ONE
  };

  for _ in 0..40
  {
    let next = (guess + value / guess) / two;
    if (next - guess).abs() <= Decimal::new(1, 12)
    {
      return Ok(next.round_dp_with_strategy(8, RoundingStrategy::ToZero));
    }
    guess = next;
  }

  Ok(guess.round_dp_with_strategy(8, RoundingStrategy::ToZero))
}

impl LiquidityPool
{
  /// Создать пустой пул ликвидности (например, с комиссией `30 bps = 0.3%`).
  pub fn new(asset_a: AssetId, asset_b: AssetId, fee_bps: BasisPoints) -> Result<Self, PoolError>
  {
    if !asset_a.is_fungible() || !asset_b.is_fungible()
    {
      return Err(PoolError::NonFungibleAsset);
    }
    if asset_a == asset_b
    {
      return Err(PoolError::IdenticalAssets);
    }
    if fee_bps.value() >= BasisPoints::MAX
    {
      return Err(PoolError::InvalidFee(fee_bps.value()));
    }

    let uuid_with_utc = uuid_v7_with_utc_gen();
    Ok(Self { id: PoolId(uuid_with_utc.0),
              asset_a,
              asset_b,
              reserve_a: Decimal::ZERO,
              reserve_b: Decimal::ZERO,
              fee_bps,
              total_lp_shares: Decimal::ZERO,
              lp_balances: BTreeMap::new(),
              created_at: uuid_with_utc.1 })
  }

  pub fn invariant_k(&self) -> Result<Decimal, PoolError>
  {
    self.reserve_a
        .checked_mul(self.reserve_b)
        .ok_or(PoolError::Overflow)
  }

  /// Спот-цена 1 единицы `asset_a` в единицах `asset_b` (`reserve_b / reserve_a`).
  pub fn spot_price_a_in_b(&self) -> Result<Decimal, PoolError>
  {
    if self.reserve_a.is_zero() || self.reserve_b.is_zero()
    {
      return Err(PoolError::EmptyPool);
    }
    self.reserve_b
        .checked_div(self.reserve_a)
        .ok_or(PoolError::Overflow)
  }

  /// Спот-цена 1 единицы `asset_b` в единицах `asset_a` (`reserve_a / reserve_b`).
  pub fn spot_price_b_in_a(&self) -> Result<Decimal, PoolError>
  {
    if self.reserve_a.is_zero() || self.reserve_b.is_zero()
    {
      return Err(PoolError::EmptyPool);
    }
    self.reserve_a
        .checked_div(self.reserve_b)
        .ok_or(PoolError::Overflow)
  }

  pub fn lp_balance_of(&self, account_id: AccountId) -> Decimal
  {
    self.lp_balances
        .get(&account_id)
        .copied()
        .unwrap_or(Decimal::ZERO)
  }

  /// Пополнить ликвидность пула и начислить LP-доли провайдеру.
  pub fn add_liquidity(&mut self,
                       provider_id: AccountId,
                       amount_a: Decimal,
                       amount_b: Decimal)
                       -> Result<Decimal, PoolError>
  {
    if amount_a <= Decimal::ZERO || amount_b <= Decimal::ZERO
    {
      return Err(PoolError::InvalidAmount);
    }

    let minted_lp = if self.total_lp_shares.is_zero()
    {
      let product = amount_a.checked_mul(amount_b).ok_or(PoolError::Overflow)?;
      decimal_sqrt(product)?
    }
    else
    {
      let lp_from_a = amount_a.checked_mul(self.total_lp_shares)
                              .ok_or(PoolError::Overflow)?
                              .checked_div(self.reserve_a)
                              .ok_or(PoolError::Overflow)?;
      let lp_from_b = amount_b.checked_mul(self.total_lp_shares)
                              .ok_or(PoolError::Overflow)?
                              .checked_div(self.reserve_b)
                              .ok_or(PoolError::Overflow)?;
      lp_from_a.min(lp_from_b)
               .round_dp_with_strategy(8, RoundingStrategy::ToZero)
    };

    if minted_lp <= Decimal::ZERO
    {
      return Err(PoolError::ZeroOutput);
    }

    self.reserve_a = self.reserve_a
                         .checked_add(amount_a)
                         .ok_or(PoolError::Overflow)?;
    self.reserve_b = self.reserve_b
                         .checked_add(amount_b)
                         .ok_or(PoolError::Overflow)?;
    self.total_lp_shares = self.total_lp_shares
                               .checked_add(minted_lp)
                               .ok_or(PoolError::Overflow)?;

    let balance = self.lp_balances.entry(provider_id).or_insert(Decimal::ZERO);
    *balance = balance.checked_add(minted_lp).ok_or(PoolError::Overflow)?;

    Ok(minted_lp)
  }

  /// Изъять долю ликвидности (включая накопленные торговые комиссии), сжигая LP-доли.
  pub fn remove_liquidity(&mut self,
                          provider_id: AccountId,
                          lp_shares: Decimal)
                          -> Result<(Decimal, Decimal), PoolError>
  {
    if lp_shares <= Decimal::ZERO
    {
      return Err(PoolError::InvalidAmount);
    }
    if self.total_lp_shares.is_zero()
    {
      return Err(PoolError::EmptyPool);
    }

    let available = self.lp_balance_of(provider_id);
    if available < lp_shares
    {
      return Err(PoolError::InsufficientLpShares { available,
                                                   requested: lp_shares });
    }

    let out_a = self.reserve_a
                    .checked_mul(lp_shares)
                    .ok_or(PoolError::Overflow)?
                    .checked_div(self.total_lp_shares)
                    .ok_or(PoolError::Overflow)?
                    .round_dp_with_strategy(8, RoundingStrategy::ToZero);
    let out_b = self.reserve_b
                    .checked_mul(lp_shares)
                    .ok_or(PoolError::Overflow)?
                    .checked_div(self.total_lp_shares)
                    .ok_or(PoolError::Overflow)?
                    .round_dp_with_strategy(8, RoundingStrategy::ToZero);

    self.reserve_a -= out_a;
    self.reserve_b -= out_b;
    self.total_lp_shares -= lp_shares;

    let remaining = available - lp_shares;
    if remaining.is_zero()
    {
      self.lp_balances.remove(&provider_id);
    }
    else
    {
      self.lp_balances.insert(provider_id, remaining);
    }

    Ok((out_a, out_b))
  }

  /// Рассчитать котировку обмена без изменения резервов.
  /// Округление выдачи строго вниз (`ToZero`), чтобы инвариант `k_new >= k_old` никогда не нарушался.
  pub fn quote_swap(&self,
                    input_asset: &AssetId,
                    amount_in: Decimal)
                    -> Result<SwapQuote, PoolError>
  {
    if amount_in <= Decimal::ZERO
    {
      return Err(PoolError::InvalidAmount);
    }
    if self.reserve_a.is_zero() || self.reserve_b.is_zero()
    {
      return Err(PoolError::EmptyPool);
    }

    let (reserve_in, reserve_out, output_asset) = if input_asset == &self.asset_a
    {
      (self.reserve_a, self.reserve_b, self.asset_b.clone())
    }
    else if input_asset == &self.asset_b
    {
      (self.reserve_b, self.reserve_a, self.asset_a.clone())
    }
    else
    {
      return Err(PoolError::AssetNotInPool(input_asset.clone()));
    };

    let fee_ratio = self.fee_bps.as_ratio();
    let fee_amount = amount_in.checked_mul(fee_ratio)
                              .ok_or(PoolError::Overflow)?;
    let effective_in = amount_in - fee_amount;

    let numerator = reserve_out.checked_mul(effective_in)
                               .ok_or(PoolError::Overflow)?;
    let denominator = reserve_in.checked_add(effective_in)
                                .ok_or(PoolError::Overflow)?;
    let amount_out = numerator.checked_div(denominator)
                              .ok_or(PoolError::Overflow)?
                              .round_dp_with_strategy(8, RoundingStrategy::ToZero);

    if amount_out <= Decimal::ZERO || amount_out >= reserve_out
    {
      return Err(PoolError::ZeroOutput);
    }

    let effective_price = amount_out.checked_div(amount_in)
                                    .ok_or(PoolError::Overflow)?;

    Ok(SwapQuote { input_asset: input_asset.clone(),
                   output_asset,
                   amount_in,
                   fee_amount,
                   amount_out,
                   effective_price })
  }

  /// Выполнить обмен с защитой от проскальзывания (`amount_out >= min_amount_out`).
  /// Вся сумма `amount_in` (включая комиссию) остаётся в пуле, увеличивая доходность LP-долей.
  pub fn execute_swap(&mut self,
                      input_asset: &AssetId,
                      amount_in: Decimal,
                      min_amount_out: Decimal)
                      -> Result<SwapQuote, PoolError>
  {
    let quote = self.quote_swap(input_asset, amount_in)?;
    if quote.amount_out < min_amount_out
    {
      return Err(PoolError::SlippageExceeded { actual_out: quote.amount_out,
                                               min_amount_out });
    }

    if input_asset == &self.asset_a
    {
      self.reserve_a = self.reserve_a
                           .checked_add(amount_in)
                           .ok_or(PoolError::Overflow)?;
      self.reserve_b -= quote.amount_out;
    }
    else
    {
      self.reserve_b = self.reserve_b
                           .checked_add(amount_in)
                           .ok_or(PoolError::Overflow)?;
      self.reserve_a -= quote.amount_out;
    }

    Ok(quote)
  }
}
