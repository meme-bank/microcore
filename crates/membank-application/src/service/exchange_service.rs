use std::collections::BTreeMap;

use chrono::{
  DateTime,
  Timelike,
  Utc,
};
use membank_domain::{
  entity::{
    economic::{
      currency_rate_history_item::CurrencyRateHistoryItem,
      ledger::{
        LedgerEntry,
        LedgerTransaction,
        LedgerTransactionKind,
      },
      wallet::WalletId,
    },
    exchange::{
      liquidity_pool::{
        PoolId,
        SwapQuote,
      },
      order_book::{
        MarketPair,
        Order,
        OrderBook,
        TradeExecution,
      },
    },
    macro_econ::analytics::{
      CandleInterval,
      MarketCandle,
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      AssetLot,
    },
    currency_code::CurrencyCode,
    money::Money,
  },
};
use rust_decimal::Decimal;

use crate::{
  error::AppError,
  events::{
    OutboxEvent,
    OutboxEventKind,
  },
  ports::{
    Clock,
    TransactionContext,
    UnitOfWork,
  },
  service::lock_wallets_sorted,
};

#[derive(Debug, Clone)]
pub struct MintCurrencyCommand
{
  pub actor_id: AccountId,
  pub currency_code: CurrencyCode,
  pub amount: Decimal,
  pub target_wallet_id: WalletId,
  pub reserve_prices_in_mlc: BTreeMap<AssetId, Decimal>,
  pub turnover_mlc_12d: Decimal,
  pub trust_alpha: Decimal,
}

#[derive(Debug, Clone)]
pub struct AmmCurrencySwapCommand
{
  pub trader_id: AccountId,
  pub pool_id: PoolId,
  pub input_wallet_id: WalletId,
  pub output_wallet_id: WalletId,
  pub amount_in: Decimal,
  pub min_amount_out: Decimal,
}

/// Сервис монетарных операций (эмиссия с размытием) и биржевого/AMM обмена.
pub struct ExchangeService<U, C>
{
  uow: U,
  clock: C,
}

impl<U, C> ExchangeService<U, C>
  where U: UnitOfWork,
        C: Clock
{
  pub fn new(uow: U, clock: C) -> Self { Self { uow, clock } }

  /// Эмиссия валюты эмитентом с мгновенным инфляционным размытием курса,
  /// записью в `CurrencyRateHistoryItem`, двойной бухгалтерией (дебет `AccountId::SYSTEM`) и `Outbox`.
  pub async fn mint_currency(&self,
                             cmd: MintCurrencyCommand)
                             -> Result<CurrencyRateHistoryItem, AppError>
  {
    let mut tx = self.uow.begin().await?;

    let mut currency = tx.get_currency(&cmd.currency_code)
                         .await?
                         .ok_or(AppError::NotFound("currency"))?;
    if currency.issuer_id != cmd.actor_id
    {
      return Err(AppError::Unauthorized("only currency issuer can mint"));
    }

    let mut target_wallet = tx.get_wallet_for_update(cmd.target_wallet_id)
                              .await?
                              .ok_or(AppError::NotFound("target wallet"))?;

    let history_item = currency.mint_with_dilution(cmd.amount,
                                                   &cmd.reserve_prices_in_mlc,
                                                   cmd.turnover_mlc_12d,
                                                   cmd.trust_alpha)?;

    let minted_money = Money::new_positive(cmd.amount, cmd.currency_code.clone())?;
    target_wallet.deposit(&minted_money)?;

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Mint,
                                                       AccountId::SYSTEM,
                                                       target_wallet.owner_id,
                                                       AssetLot::money(minted_money)?,
                                                       None,
                                                       None,
                                                       Some("Currency mint".into()))?;

    tx.save_currency(&currency).await?;
    tx.save_wallet(&target_wallet).await?;
    tx.append_rate_history(&history_item).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::CurrencyRateUpdated { currency_code:
                                                                                      currency.code,
                                                                                    official_rate:
                                                                                      history_item
                                                                                        .exchange_rate_to_leuro,
                                                                                    fundamental_rate:
                                                                                      history_item
                                                                                        .fundamental_rate_to_leuro },
                                             None))
      .await?;

    tx.commit().await?;
    Ok(history_item)
  }

  /// Атомарный валютный обмен через AMM-пул (`LiquidityPool`) с обновлением свечи `MarketCandle`
  /// и записью двойной бухгалтерии (`LedgerTransaction`).
  pub async fn swap_currency_in_pool(&self,
                                     cmd: AmmCurrencySwapCommand)
                                     -> Result<SwapQuote, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut pool = tx.get_liquidity_pool(cmd.pool_id)
                     .await?
                     .ok_or(AppError::NotFound("liquidity pool"))?;

    let mut wallets = lock_wallets_sorted(&mut tx, &[cmd.input_wallet_id, cmd.output_wallet_id]).await?;
    let mut input_wallet = wallets.remove(&cmd.input_wallet_id)
                                  .ok_or(AppError::NotFound("input wallet"))?;
    let mut output_wallet = wallets.remove(&cmd.output_wallet_id)
                                   .ok_or(AppError::NotFound("output wallet"))?;

    if input_wallet.owner_id != cmd.trader_id || output_wallet.owner_id != cmd.trader_id
    {
      return Err(AppError::Unauthorized("trader must own both swap wallets"));
    }

    let input_asset = AssetId::Currency(input_wallet.currency_code().clone());
    let quote = pool.execute_swap(&input_asset, cmd.amount_in, cmd.min_amount_out)?;

    let out_code = match &quote.output_asset
    {
      AssetId::Currency(code) => code.clone(),
      _ => return Err(AppError::Validation("AMM currency swap requires currency output asset")),
    };

    let money_in = Money::new_positive(quote.amount_in, input_wallet.currency_code().clone())?;
    let money_out = Money::new_positive(quote.amount_out, out_code)?;

    input_wallet.withdraw(&money_in)?;
    output_wallet.deposit(&money_out)?;

    // Пул учитывается как контрагент клиринга (`AccountId::SYSTEM`) в журнале проводок
    let ledger_tx = LedgerTransaction::new(LedgerTransactionKind::Exchange,
                                           vec![LedgerEntry::debit(cmd.trader_id,
                                                                   AssetLot::money(money_in)?),
                                                LedgerEntry::credit(AccountId::SYSTEM,
                                                                    AssetLot::money(Money::new(quote.amount_in,
                                                                                               input_wallet
                                                                                                 .currency_code()
                                                                                                 .clone()))?),
                                                LedgerEntry::debit(AccountId::SYSTEM,
                                                                   AssetLot::money(money_out.clone())?),
                                                LedgerEntry::credit(cmd.trader_id,
                                                                    AssetLot::money(money_out)?)],
                                           None,
                                           Some(pool.id.0),
                                           Some("AMM LiquidityPool swap".into()))?;

    // Обновляем суточную (= 1 игровой месяц) свечу для графиков
    let pair = MarketPair::new(pool.asset_a.clone(), pool.asset_b.clone())?;
    let spot = pool.spot_price_a_in_b()?;
    let (vol_base, vol_quote) = if input_asset == pool.asset_a
    {
      (quote.amount_in, quote.amount_out)
    }
    else
    {
      (quote.amount_out, quote.amount_in)
    };
    let candle = MarketCandle::new(pair,
                                   CandleInterval::Day1,
                                   truncate_to_day(now),
                                   spot,
                                   vol_base,
                                   vol_quote,
                                   None);

    tx.save_liquidity_pool(&pool).await?;
    tx.save_wallet(&input_wallet).await?;
    tx.save_wallet(&output_wallet).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.upsert_candle(&candle).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::AmmSwapExecuted { pool_id: pool.id,
                                                                                trader_id:
                                                                                  cmd.trader_id,
                                                                                input_asset:
                                                                                  quote.input_asset
                                                                                       .clone(),
                                                                                output_asset:
                                                                                  quote.output_asset
                                                                                       .clone(),
                                                                                amount_in:
                                                                                  quote.amount_in,
                                                                                amount_out:
                                                                                  quote.amount_out },
                                             None))
      .await?;

    tx.commit().await?;
    Ok(quote)
  }

  /// Разместить ордер в биржевом стакане `OrderBook`, сохранить обновлённый стакан,
  /// обновить свечу по VWAP и опубликовать событие торгов в `Outbox`.
  pub async fn place_order(&self,
                           order: Order)
                           -> Result<(Order, Vec<TradeExecution>), AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let pair = order.pair.clone();
    let mut book = tx.get_order_book(&pair)
                     .await?
                     .unwrap_or_else(|| OrderBook::new(pair.clone()));

    let (resulting_order, executions) = book.place_order(order, now)?;

    tx.save_order_book(&book).await?;

    if !executions.is_empty()
    {
      let vwap = OrderBook::calculate_vwap(&executions);
      let total_base: Decimal = executions.iter().map(|e| e.base_quantity).sum();
      let total_quote: Decimal = executions.iter().map(|e| e.quote_quantity).sum();

      if let Some(price) = vwap
      {
        let candle = MarketCandle::new(pair.clone(),
                                       CandleInterval::Day1,
                                       truncate_to_day(now),
                                       price,
                                       total_base,
                                       total_quote,
                                       None);
        tx.upsert_candle(&candle).await?;
      }

      tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::OrderBookTraded { pair,
                                                                                  trade_count:
                                                                                    executions.len(),
                                                                                  vwap },
                                               None))
        .await?;
    }

    tx.commit().await?;
    Ok((resulting_order, executions))
  }
}

fn truncate_to_day(dt: DateTime<Utc>) -> DateTime<Utc>
{
  dt.with_hour(0)
    .and_then(|d| d.with_minute(0))
    .and_then(|d| d.with_second(0))
    .and_then(|d| d.with_nanosecond(0))
    .unwrap_or(dt)
}
