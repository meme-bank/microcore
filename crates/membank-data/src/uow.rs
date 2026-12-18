use chrono::{
  DateTime,
  Utc,
};
use membank_application::{
  error::AppError,
  events::OutboxEvent,
  ports::{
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
        AllowanceStatus,
        SpendingAllowance,
      },
      currency::{
        Currency,
        MonetaryRegime,
        ReserveVault,
      },
      currency_rate_history_item::CurrencyRateHistoryItem,
      hold::{
        Hold,
        HoldId,
        HoldReason,
        HoldStatus,
      },
      ledger::{
        LedgerEntryDirection,
        LedgerTransaction,
      },
      payment_intent::{
        CaptureMode,
        PaymentIntent,
        PaymentIntentId,
        PaymentIntentStatus,
      },
      tax::{
        PendingTaxChange,
        TaxPolicy,
        TaxRates,
      },
      transfer_note::TransferNote,
      wallet::{
        Wallet,
        WalletId,
        WalletKind,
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
        ListingStatus,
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
        DepositStatus,
      },
      loan::{
        CreditScore,
        Loan,
        LoanId,
        LoanStatus,
      },
      security::EquityShare,
    },
    macro_econ::{
      analytics::{
        AccountNetWorthSnapshot,
        CandleInterval,
        MarketCandle,
      },
      demographics::StateDemographics,
      snapshot::{
        MacroScope,
        MacroSnapshot,
      },
    },
    trading::{
      blueprint_item::BlueprintItem,
      craft_job::{
        CraftJob,
        CraftJobId,
        CraftJobStatus,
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
        SubscriptionStatus,
      },
    },
  },
  value::{
    account_id::{
      AccountId,
      AppClientId,
    },
    asset::{
      AssetLot,
      BlueprintId,
      ItemInstanceId,
      SecurityId,
    },
    currency_code::CurrencyCode,
    money::Money,
    quantity::QuantityType,
    rate::BasisPoints,
  },
};
use rust_decimal::Decimal;
use sqlx::{
  PgPool,
  Postgres,
  Row,
  Transaction,
  types::Json,
};
use uuid::Uuid;

fn db_err(e: sqlx::Error) -> AppError { AppError::Repository(e.to_string()) }

fn json_err(e: serde_json::Error) -> AppError
{
  AppError::Repository(format!("json serialization error: {e}"))
}

fn pair_key(pair: &MarketPair) -> Result<String, AppError>
{
  serde_json::to_string(pair).map_err(json_err)
}

fn scope_key(scope: MacroScope) -> String
{
  match scope
  {
    MacroScope::World => "world".to_string(),
    MacroScope::State(id) => format!("state:{}", id.0),
    MacroScope::Union(id) => format!("union:{}", id.0),
  }
}

fn wallet_kind_to_str(kind: WalletKind) -> &'static str
{
  match kind
  {
    WalletKind::Standard => "Standard",
    WalletKind::OperationalAuto => "OperationalAuto",
    WalletKind::ReserveVault => "ReserveVault",
    WalletKind::BankMandatoryReserve => "BankMandatoryReserve",
  }
}

fn wallet_kind_from_str(s: &str) -> Result<WalletKind, AppError>
{
  match s
  {
    "Standard" => Ok(WalletKind::Standard),
    "OperationalAuto" => Ok(WalletKind::OperationalAuto),
    "ReserveVault" => Ok(WalletKind::ReserveVault),
    "BankMandatoryReserve" => Ok(WalletKind::BankMandatoryReserve),
    other => Err(AppError::Repository(format!("unknown wallet kind: {other}"))),
  }
}

fn map_wallet_row(row: &sqlx::postgres::PgRow) -> Result<Wallet, AppError>
{
  let id: Uuid = row.try_get("id").map_err(db_err)?;
  let owner_id: i64 = row.try_get("owner_id").map_err(db_err)?;
  let code_raw: String = row.try_get("currency_code").map_err(db_err)?;
  let code = CurrencyCode::try_from(code_raw.trim())
    .map_err(|e| AppError::Repository(format!("invalid stored currency code: {e}")))?;
  let available: Decimal = row.try_get("available").map_err(db_err)?;
  let held: Decimal = row.try_get("held").map_err(db_err)?;
  let kind_raw: String = row.try_get("kind").map_err(db_err)?;
  let kind = wallet_kind_from_str(&kind_raw)?;
  let allow_delegated_debit: bool = row.try_get("allow_delegated_debit").map_err(db_err)?;
  let created_at: DateTime<Utc> = row.try_get("created_at").map_err(db_err)?;
  let name: String = row.try_get("name").map_err(db_err)?;
  let description: Option<String> = row.try_get("description").map_err(db_err)?;

  Ok(Wallet { id: WalletId(id),
              owner_id: AccountId(owner_id),
              available: Money::new(available, code.clone()),
              held: Money::new(held, code),
              kind,
              allow_delegated_debit,
              created_at,
              name,
              description })
}

/// PostgreSQL-реализация `UnitOfWork` поверх `sqlx::PgPool`.
#[derive(Clone)]
pub struct PgUnitOfWork
{
  pool: PgPool,
}

impl PgUnitOfWork
{
  pub fn new(pool: PgPool) -> Self { Self { pool } }

  pub fn pool(&self) -> &PgPool { &self.pool }
}

/// Открытая транзакция PostgreSQL (`sqlx::Transaction`).
/// Если уничтожается (`Drop`) без вызова `commit()`, PostgreSQL автоматически откатывает транзакцию.
pub struct PgTx<'a>
{
  tx: Transaction<'a, Postgres>,
}

impl<'a> PgTx<'a>
{
  /// Доступ к нижележащему `&mut PgConnection` внутри текущей транзакции (например, для
  /// транзакционного обновления `search_index` вместе с доменной сущностью).
  pub fn conn(&mut self) -> &mut sqlx::PgConnection { &mut self.tx }

  async fn fetch_currency(&mut self,
                          code: &CurrencyCode,
                          for_update: bool)
                          -> Result<Option<Currency>, AppError>
  {
    let sql = if for_update
    {
      "SELECT code, issuer_id, name, regime_json, reserve_vault_json, exchange_rate_to_leuro, \
       fundamental_rate_to_leuro, total_supply, monochrome_icon_id, legal_tender_ids, \
       created_at, last_rate_update \
       FROM currencies WHERE code = $1 FOR UPDATE"
    }
    else
    {
      "SELECT code, issuer_id, name, regime_json, reserve_vault_json, exchange_rate_to_leuro, \
       fundamental_rate_to_leuro, total_supply, monochrome_icon_id, legal_tender_ids, \
       created_at, last_rate_update \
       FROM currencies WHERE code = $1"
    };

    let row = sqlx::query(sql).bind(code.as_str())
                              .fetch_optional(&mut *self.tx)
                              .await
                              .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let code_raw: String = row.try_get("code").map_err(db_err)?;
    let parsed_code =
      CurrencyCode::try_from(code_raw.trim()).map_err(|e| AppError::Repository(e.to_string()))?;
    let regime: Json<MonetaryRegime> = row.try_get("regime_json").map_err(db_err)?;
    let reserve_vault: Json<ReserveVault> = row.try_get("reserve_vault_json").map_err(db_err)?;
    let legal_tender_raw: Vec<i64> = row.try_get("legal_tender_ids").map_err(db_err)?;

    Ok(Some(Currency { code: parsed_code,
                       issuer_id: AccountId(row.try_get("issuer_id").map_err(db_err)?),
                       name: row.try_get("name").map_err(db_err)?,
                       regime: regime.0,
                       reserve_vault: reserve_vault.0,
                       exchange_rate_to_leuro: row.try_get("exchange_rate_to_leuro")
                                                  .map_err(db_err)?,
                       fundamental_rate_to_leuro: row.try_get("fundamental_rate_to_leuro")
                                                     .map_err(db_err)?,
                       total_supply: row.try_get("total_supply").map_err(db_err)?,
                       monochrome_icon_id: row.try_get("monochrome_icon_id").map_err(db_err)?,
                       created_at: row.try_get("created_at").map_err(db_err)?,
                       last_rate_update: row.try_get("last_rate_update").map_err(db_err)?,
                       legal_tender_ids: legal_tender_raw.into_iter().map(AccountId).collect() }))
  }
}

impl UnitOfWork for PgUnitOfWork
{
  type Tx<'a> = PgTx<'a>;

  async fn begin(&self) -> Result<Self::Tx<'_>, AppError>
  {
    let tx = self.pool.begin().await.map_err(db_err)?;
    Ok(PgTx { tx })
  }
}

impl<'a> TransactionContext for PgTx<'a>
{
  async fn get_wallet_for_update(&mut self, id: WalletId) -> Result<Option<Wallet>, AppError>
  {
    let row = sqlx::query(
      "SELECT id, owner_id, currency_code, available, held, kind, allow_delegated_debit, \
       created_at, name, description \
       FROM wallets WHERE id = $1 FOR UPDATE",
    )
    .bind(id.0)
    .fetch_optional(&mut *self.tx)
    .await
    .map_err(db_err)?;

    row.as_ref().map(map_wallet_row).transpose()
  }

  async fn get_wallets_for_update(&mut self, ids: &[WalletId]) -> Result<Vec<Wallet>, AppError>
  {
    let mut raw_ids: Vec<Uuid> = ids.iter().map(|w| w.0).collect();
    raw_ids.sort();
    raw_ids.dedup();

    // Детерминированная сортировка `ORDER BY id ASC FOR UPDATE` исключает deadlock при встречных переводах
    let rows = sqlx::query(
      "SELECT id, owner_id, currency_code, available, held, kind, allow_delegated_debit, \
       created_at, name, description \
       FROM wallets WHERE id = ANY($1) ORDER BY id ASC FOR UPDATE",
    )
    .bind(&raw_ids)
    .fetch_all(&mut *self.tx)
    .await
    .map_err(db_err)?;

    rows.iter().map(map_wallet_row).collect()
  }

  async fn save_wallet(&mut self, wallet: &Wallet) -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO wallets \
       (id, owner_id, currency_code, available, held, kind, allow_delegated_debit, name, description, created_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
       ON CONFLICT (id) DO UPDATE SET \
         available = EXCLUDED.available, \
         held = EXCLUDED.held, \
         allow_delegated_debit = EXCLUDED.allow_delegated_debit, \
         name = EXCLUDED.name, \
         description = EXCLUDED.description",
    )
    .bind(wallet.id.0)
    .bind(wallet.owner_id.0)
    .bind(wallet.currency_code().as_str())
    .bind(wallet.available.amount)
    .bind(wallet.held.amount)
    .bind(wallet_kind_to_str(wallet.kind))
    .bind(wallet.allow_delegated_debit)
    .bind(&wallet.name)
    .bind(&wallet.description)
    .bind(wallet.created_at)
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn get_currency(&mut self, code: &CurrencyCode) -> Result<Option<Currency>, AppError>
  {
    self.fetch_currency(code, false).await
  }

  async fn get_currency_for_update(&mut self,
                                   code: &CurrencyCode)
                                   -> Result<Option<Currency>, AppError>
  {
    self.fetch_currency(code, true).await
  }

  async fn save_currency(&mut self, currency: &Currency) -> Result<(), AppError>
  {
    let legal_tenders: Vec<i64> = currency.legal_tender_ids.iter().map(|a| a.0).collect();

    sqlx::query(
                "INSERT INTO currencies \
       (code, issuer_id, name, regime_json, reserve_vault_json, exchange_rate_to_leuro, \
        fundamental_rate_to_leuro, total_supply, monochrome_icon_id, legal_tender_ids, \
        created_at, last_rate_update) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
       ON CONFLICT (code) DO UPDATE SET \
         issuer_id = EXCLUDED.issuer_id, \
         name = EXCLUDED.name, \
         regime_json = EXCLUDED.regime_json, \
         reserve_vault_json = EXCLUDED.reserve_vault_json, \
         exchange_rate_to_leuro = EXCLUDED.exchange_rate_to_leuro, \
         fundamental_rate_to_leuro = EXCLUDED.fundamental_rate_to_leuro, \
         total_supply = EXCLUDED.total_supply, \
         monochrome_icon_id = EXCLUDED.monochrome_icon_id, \
         legal_tender_ids = EXCLUDED.legal_tender_ids, \
         last_rate_update = EXCLUDED.last_rate_update",
    ).bind(currency.code.as_str())
     .bind(currency.issuer_id.0)
     .bind(&currency.name)
     .bind(Json(&currency.regime))
     .bind(Json(&currency.reserve_vault))
     .bind(currency.exchange_rate_to_leuro)
     .bind(currency.fundamental_rate_to_leuro)
     .bind(currency.total_supply)
     .bind(currency.monochrome_icon_id)
     .bind(&legal_tenders)
     .bind(currency.created_at)
     .bind(currency.last_rate_update)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn append_rate_history(&mut self, item: &CurrencyRateHistoryItem) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO currency_rate_history \
       (id, currency_code, exchange_rate_to_leuro, fundamental_rate_to_leuro, recorded_at) \
       VALUES ($1, $2, $3, $4, $5)",
    ).bind(item.id)
     .bind(item.currency_id.as_str())
     .bind(item.exchange_rate_to_leuro)
     .bind(item.fundamental_rate_to_leuro)
     .bind(item.timestamp)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_hold(&mut self, id: HoldId) -> Result<Option<Hold>, AppError>
  {
    let row =
      sqlx::query(
                  "SELECT id, owner_id, lot_json, reason_json, status_json, created_at, expires_at \
       FROM holds WHERE id = $1 FOR UPDATE",
      ).bind(id.0)
       .fetch_optional(&mut *self.tx)
       .await
       .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let lot: Json<AssetLot> = row.try_get("lot_json").map_err(db_err)?;
    let reason: Json<HoldReason> = row.try_get("reason_json").map_err(db_err)?;
    let status: Json<HoldStatus> = row.try_get("status_json").map_err(db_err)?;

    Ok(Some(Hold { id: HoldId(row.try_get("id").map_err(db_err)?),
                   owner_id: AccountId(row.try_get("owner_id").map_err(db_err)?),
                   lot: lot.0,
                   reason: reason.0,
                   status: status.0,
                   created_at: row.try_get("created_at").map_err(db_err)?,
                   expires_at: row.try_get("expires_at").map_err(db_err)? }))
  }

  async fn save_hold(&mut self, hold: &Hold) -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO holds (id, owner_id, lot_json, reason_json, status_json, is_active, created_at, expires_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
       ON CONFLICT (id) DO UPDATE SET \
         status_json = EXCLUDED.status_json, \
         is_active = EXCLUDED.is_active",
    )
    .bind(hold.id.0)
    .bind(hold.owner_id.0)
    .bind(Json(&hold.lot))
    .bind(Json(&hold.reason))
    .bind(Json(&hold.status))
    .bind(hold.is_active())
    .bind(hold.created_at)
    .bind(hold.expires_at)
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn append_ledger_tx(&mut self, tx: &LedgerTransaction) -> Result<(), AppError>
  {
    let kind_str = format!("{:?}", tx.kind);
    sqlx::query(
                "INSERT INTO ledger_transactions \
       (id, kind, initiated_by_app_id, reference_id, description, recorded_at) \
       VALUES ($1, $2, $3, $4, $5, $6)",
    ).bind(tx.id.0)
     .bind(kind_str)
     .bind(tx.initiated_by_app_id.as_ref().map(AppClientId::as_str))
     .bind(tx.reference_id)
     .bind(&tx.description)
     .bind(tx.recorded_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;

    for entry in &tx.entries
    {
      let dir = match entry.direction
      {
        LedgerEntryDirection::Debit => "Debit",
        LedgerEntryDirection::Credit => "Credit",
      };
      sqlx::query(
        "INSERT INTO ledger_entries (transaction_id, account_id, direction, asset_json, amount_json) \
         VALUES ($1, $2, $3, $4, $5)",
      )
      .bind(tx.id.0)
      .bind(entry.account_id.0)
      .bind(dir)
      .bind(Json(&entry.lot.asset))
      .bind(Json(&entry.lot.amount))
      .execute(&mut *self.tx)
      .await
      .map_err(db_err)?;
    }

    Ok(())
  }

  async fn append_transfer_note(&mut self, note: &TransferNote) -> Result<(), AppError>
  {
    let note_type_str = format!("{:?}", note.note_type);
    sqlx::query(
                "INSERT INTO transfer_notes \
       (id, note_type, sender_wallet_id, receiver_wallet_id, amount, currency_code, \
        exchange_rate_at_transfer, initiated_by_app_id, reference_id, description, noted_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    ).bind(note.id)
     .bind(note_type_str)
     .bind(note.sender_id.0)
     .bind(note.receiver_id.0)
     .bind(note.amount.amount)
     .bind(note.amount.currency_code.as_str())
     .bind(note.exchange_rate_at_transfer)
     .bind(note.initiated_by_app_id.as_ref().map(AppClientId::as_str))
     .bind(note.reference_id)
     .bind(&note.description)
     .bind(note.noted_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_allowance(&mut self, id: AllowanceId)
                         -> Result<Option<SpendingAllowance>, AppError>
  {
    let row =
      sqlx::query(
                  "SELECT id, wallet_id, owner_id, app_id, currency_code, allowed_recipient, \
       max_per_tx, max_per_period, period_days, period_window_start, spent_in_period, \
       total_cap, spent_total, can_hold, status_json, created_at, expires_at \
       FROM spending_allowances WHERE id = $1 FOR UPDATE",
      ).bind(id.0)
       .fetch_optional(&mut *self.tx)
       .await
       .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let app_raw: String = row.try_get("app_id").map_err(db_err)?;
    let app_id = AppClientId::try_from(app_raw).map_err(|e| AppError::Repository(e.to_string()))?;
    let code_raw: String = row.try_get("currency_code").map_err(db_err)?;
    let currency_code =
      CurrencyCode::try_from(code_raw.trim()).map_err(|e| AppError::Repository(e.to_string()))?;
    let status: Json<AllowanceStatus> = row.try_get("status_json").map_err(db_err)?;
    let period_days: i32 = row.try_get("period_days").map_err(db_err)?;
    let allowed_recipient: Option<i64> = row.try_get("allowed_recipient").map_err(db_err)?;

    Ok(Some(SpendingAllowance { id: AllowanceId(row.try_get("id").map_err(db_err)?),
                                wallet_id: WalletId(row.try_get("wallet_id")
                                                       .map_err(db_err)?),
                                owner_id: AccountId(row.try_get("owner_id").map_err(db_err)?),
                                app_id,
                                currency_code,
                                allowed_recipient: allowed_recipient.map(AccountId),
                                max_per_tx: row.try_get("max_per_tx").map_err(db_err)?,
                                max_per_period: row.try_get("max_per_period")
                                                   .map_err(db_err)?,
                                period_days: period_days as u32,
                                period_window_start: row.try_get("period_window_start")
                                                        .map_err(db_err)?,
                                spent_in_period: row.try_get("spent_in_period")
                                                    .map_err(db_err)?,
                                total_cap: row.try_get("total_cap").map_err(db_err)?,
                                spent_total: row.try_get("spent_total").map_err(db_err)?,
                                can_hold: row.try_get("can_hold").map_err(db_err)?,
                                created_at: row.try_get("created_at").map_err(db_err)?,
                                expires_at: row.try_get("expires_at").map_err(db_err)?,
                                status: status.0 }))
  }

  async fn save_allowance(&mut self, allowance: &SpendingAllowance) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO spending_allowances \
       (id, wallet_id, owner_id, app_id, currency_code, allowed_recipient, max_per_tx, \
        max_per_period, period_days, period_window_start, spent_in_period, total_cap, \
        spent_total, can_hold, status_json, created_at, expires_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17) \
       ON CONFLICT (id) DO UPDATE SET \
         period_window_start = EXCLUDED.period_window_start, \
         spent_in_period = EXCLUDED.spent_in_period, \
         spent_total = EXCLUDED.spent_total, \
         status_json = EXCLUDED.status_json",
    ).bind(allowance.id.0)
     .bind(allowance.wallet_id.0)
     .bind(allowance.owner_id.0)
     .bind(allowance.app_id.as_str())
     .bind(allowance.currency_code.as_str())
     .bind(allowance.allowed_recipient.map(|a| a.0))
     .bind(allowance.max_per_tx)
     .bind(allowance.max_per_period)
     .bind(allowance.period_days as i32)
     .bind(allowance.period_window_start)
     .bind(allowance.spent_in_period)
     .bind(allowance.total_cap)
     .bind(allowance.spent_total)
     .bind(allowance.can_hold)
     .bind(Json(&allowance.status))
     .bind(allowance.created_at)
     .bind(allowance.expires_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_payment_intent(&mut self,
                              id: PaymentIntentId)
                              -> Result<Option<PaymentIntent>, AppError>
  {
    let row = sqlx::query(
      "SELECT id, app_id, merchant_id, lot_json, capture_mode, idempotency_key, description, \
       status_json, created_at, expires_at \
       FROM payment_intents WHERE id = $1 FOR UPDATE",
    )
    .bind(id.0)
    .fetch_optional(&mut *self.tx)
    .await
    .map_err(db_err)?;

    row.as_ref().map(map_payment_intent_row).transpose()
  }

  async fn find_payment_intent_by_idempotency(&mut self,
                                              app_id: &AppClientId,
                                              idempotency_key: &str)
                                              -> Result<Option<PaymentIntent>, AppError>
  {
    let row = sqlx::query(
      "SELECT id, app_id, merchant_id, lot_json, capture_mode, idempotency_key, description, \
       status_json, created_at, expires_at \
       FROM payment_intents WHERE app_id = $1 AND idempotency_key = $2",
    )
    .bind(app_id.as_str())
    .bind(idempotency_key)
    .fetch_optional(&mut *self.tx)
    .await
    .map_err(db_err)?;

    row.as_ref().map(map_payment_intent_row).transpose()
  }

  async fn save_payment_intent(&mut self, intent: &PaymentIntent) -> Result<(), AppError>
  {
    let mode = match intent.capture_mode
    {
      CaptureMode::Immediate => "Immediate",
      CaptureMode::Hold => "Hold",
    };

    sqlx::query(
                "INSERT INTO payment_intents \
       (id, app_id, merchant_id, lot_json, capture_mode, idempotency_key, description, \
        status_json, created_at, expires_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
       ON CONFLICT (id) DO UPDATE SET \
         status_json = EXCLUDED.status_json",
    ).bind(intent.id.0)
     .bind(intent.app_id.as_str())
     .bind(intent.merchant_id.0)
     .bind(Json(&intent.lot))
     .bind(mode)
     .bind(&intent.idempotency_key)
     .bind(&intent.description)
     .bind(Json(&intent.status))
     .bind(intent.created_at)
     .bind(intent.expires_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_idempotency_record(&mut self,
                                  app_id: &AppClientId,
                                  key: &str)
                                  -> Result<Option<IdempotencyRecord>, AppError>
  {
    let row = sqlx::query(
                          "SELECT app_id, key, response_json, created_at \
       FROM idempotency_keys WHERE app_id = $1 AND key = $2",
    ).bind(app_id.as_str())
              .bind(key)
              .fetch_optional(&mut *self.tx)
              .await
              .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let app_raw: String = row.try_get("app_id").map_err(db_err)?;
    let parsed_app =
      AppClientId::try_from(app_raw).map_err(|e| AppError::Repository(e.to_string()))?;
    let payload: Json<serde_json::Value> = row.try_get("response_json").map_err(db_err)?;

    Ok(Some(IdempotencyRecord { app_id: parsed_app,
                                key: row.try_get("key").map_err(db_err)?,
                                response_json:
                                  serde_json::to_string(&payload.0).map_err(json_err)?,
                                created_at: row.try_get("created_at").map_err(db_err)? }))
  }

  async fn save_idempotency_record(&mut self, record: &IdempotencyRecord) -> Result<(), AppError>
  {
    let val: serde_json::Value = serde_json::from_str(&record.response_json).map_err(json_err)?;
    sqlx::query(
                "INSERT INTO idempotency_keys (app_id, key, response_json, created_at) \
       VALUES ($1, $2, $3, $4) \
       ON CONFLICT (app_id, key) DO NOTHING",
    ).bind(record.app_id.as_str())
     .bind(&record.key)
     .bind(Json(val))
     .bind(record.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_tax_policy(&mut self,
                          jurisdiction_id: AccountId)
                          -> Result<Option<TaxPolicy>, AppError>
  {
    let row = sqlx::query(
      "SELECT jurisdiction_id, treasury_account_id, active_rates_json, pending_change_json, \
       max_allowed_tax_bps, notice_period_hours \
       FROM tax_policies WHERE jurisdiction_id = $1",
    )
    .bind(jurisdiction_id.0)
    .fetch_optional(&mut *self.tx)
    .await
    .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let active_rates: Json<TaxRates> = row.try_get("active_rates_json").map_err(db_err)?;
    let pending: Option<Json<PendingTaxChange>> =
      row.try_get("pending_change_json").map_err(db_err)?;
    let ceiling_raw: i32 = row.try_get("max_allowed_tax_bps").map_err(db_err)?;

    Ok(Some(TaxPolicy { jurisdiction_id: AccountId(row.try_get("jurisdiction_id")
                                                      .map_err(db_err)?),
                        treasury_account_id: AccountId(row.try_get("treasury_account_id")
                                                          .map_err(db_err)?),
                        active_rates: active_rates.0,
                        pending_change: pending.map(|p| p.0),
                        max_allowed_tax_bps: BasisPoints::new(ceiling_raw as u32)?,
                        notice_period_hours: row.try_get("notice_period_hours")
                                                .map_err(db_err)? }))
  }

  async fn save_tax_policy(&mut self, policy: &TaxPolicy) -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO tax_policies (jurisdiction_id, treasury_account_id, active_rates_json, \
       pending_change_json, max_allowed_tax_bps, notice_period_hours) \
       VALUES ($1, $2, $3, $4, $5, $6) \
       ON CONFLICT (jurisdiction_id) DO UPDATE SET \
         treasury_account_id = EXCLUDED.treasury_account_id, \
         active_rates_json = EXCLUDED.active_rates_json, \
         pending_change_json = EXCLUDED.pending_change_json, \
         max_allowed_tax_bps = EXCLUDED.max_allowed_tax_bps, \
         notice_period_hours = EXCLUDED.notice_period_hours",
    )
    .bind(policy.jurisdiction_id.0)
    .bind(policy.treasury_account_id.0)
    .bind(Json(&policy.active_rates))
    .bind(policy.pending_change.as_ref().map(Json))
    .bind(policy.max_allowed_tax_bps.value() as i32)
    .bind(policy.notice_period_hours)
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn get_liquidity_pool(&mut self, id: PoolId) -> Result<Option<LiquidityPool>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM liquidity_pools WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<LiquidityPool> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_liquidity_pool(&mut self, pool: &LiquidityPool) -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO liquidity_pools (id, asset_a, asset_b, state_json, created_at, updated_at) \
       VALUES ($1, $2, $3, $4, $5, now()) \
       ON CONFLICT (id) DO UPDATE SET state_json = EXCLUDED.state_json, updated_at = now()",
    )
    .bind(pool.id.0)
    .bind(Json(&pool.asset_a))
    .bind(Json(&pool.asset_b))
    .bind(Json(pool))
    .bind(pool.created_at)
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn get_order_book(&mut self, pair: &MarketPair) -> Result<Option<OrderBook>, AppError>
  {
    let key = pair_key(pair)?;
    let row = sqlx::query("SELECT state_json FROM order_books WHERE pair_key = $1 FOR UPDATE")
      .bind(key)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<OrderBook> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_order_book(&mut self, book: &OrderBook) -> Result<(), AppError>
  {
    let key = pair_key(&book.pair)?;
    sqlx::query(
                "INSERT INTO order_books (pair_key, pair_json, state_json, updated_at) \
       VALUES ($1, $2, $3, now()) \
       ON CONFLICT (pair_key) DO UPDATE SET state_json = EXCLUDED.state_json, updated_at = now()",
    ).bind(key)
     .bind(Json(&book.pair))
     .bind(Json(book))
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_listing(&mut self, id: ListingId) -> Result<Option<Listing>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM listings WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<Listing> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_listing(&mut self, listing: &Listing) -> Result<(), AppError>
  {
    let is_active = matches!(listing.status, ListingStatus::Active);
    sqlx::query(
                "INSERT INTO listings \
       (id, seller_id, jurisdiction_id, remaining_stock, is_active, state_json, created_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7) \
       ON CONFLICT (id) DO UPDATE SET \
         remaining_stock = EXCLUDED.remaining_stock, \
         is_active = EXCLUDED.is_active, \
         state_json = EXCLUDED.state_json",
    ).bind(listing.id.0)
     .bind(listing.seller_id.0)
     .bind(listing.jurisdiction_id.map(|a| a.0))
     .bind(listing.remaining_stock as i32)
     .bind(is_active)
     .bind(Json(listing))
     .bind(listing.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn upsert_candle(&mut self, candle: &MarketCandle) -> Result<(), AppError>
  {
    let key = pair_key(&candle.pair)?;
    let interval = match candle.interval
    {
      CandleInterval::Hour1 => "Hour1",
      CandleInterval::Day1 => "Day1",
    };

    sqlx::query(
                "INSERT INTO market_candles \
       (pair_key, interval_kind, bucket_start, pair_json, open_price, high_price, low_price, \
        close_price, volume_base, volume_quote, fundamental_rate) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
       ON CONFLICT (pair_key, interval_kind, bucket_start) DO UPDATE SET \
         high_price = GREATEST(market_candles.high_price, EXCLUDED.high_price), \
         low_price = LEAST(market_candles.low_price, EXCLUDED.low_price), \
         close_price = EXCLUDED.close_price, \
         volume_base = market_candles.volume_base + EXCLUDED.volume_base, \
         volume_quote = market_candles.volume_quote + EXCLUDED.volume_quote, \
         fundamental_rate = COALESCE(EXCLUDED.fundamental_rate, market_candles.fundamental_rate)",
    ).bind(key)
     .bind(interval)
     .bind(candle.bucket_start)
     .bind(Json(&candle.pair))
     .bind(candle.open)
     .bind(candle.high)
     .bind(candle.low)
     .bind(candle.close)
     .bind(candle.volume_base)
     .bind(candle.volume_quote)
     .bind(candle.fundamental_rate)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_blueprint(&mut self, id: BlueprintId) -> Result<Option<BlueprintItem>, AppError>
  {
    let row =
      sqlx::query("SELECT state_json FROM blueprints WHERE id = $1").bind(id.0)
                                                                    .fetch_optional(&mut *self.tx)
                                                                    .await
                                                                    .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<BlueprintItem> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_blueprint(&mut self, blueprint: &BlueprintItem) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO blueprints (id, name, rarity, state_json, created_at) \
       VALUES ($1, $2, $3, $4, $5) \
       ON CONFLICT (id) DO UPDATE SET \
         name = EXCLUDED.name, \
         rarity = EXCLUDED.rarity, \
         state_json = EXCLUDED.state_json",
    ).bind(blueprint.id.0)
     .bind(&blueprint.name)
     .bind(blueprint.rarity as i16)
     .bind(Json(blueprint))
     .bind(blueprint.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_inventory_item(&mut self,
                              owner_id: AccountId,
                              blueprint_id: BlueprintId)
                              -> Result<Option<InventoryItem>, AppError>
  {
    let row = sqlx::query(
                          "SELECT owner_id, blueprint_id, available_json, held_json, owned_since \
       FROM inventory_items WHERE owner_id = $1 AND blueprint_id = $2 FOR UPDATE",
    ).bind(owner_id.0)
              .bind(blueprint_id.0)
              .fetch_optional(&mut *self.tx)
              .await
              .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let available: Json<QuantityType> = row.try_get("available_json").map_err(db_err)?;
    let held: Json<QuantityType> = row.try_get("held_json").map_err(db_err)?;

    Ok(Some(InventoryItem { blueprint_id: BlueprintId(row.try_get("blueprint_id")
                                                         .map_err(db_err)?),
                            owner_id: AccountId(row.try_get("owner_id").map_err(db_err)?),
                            available: available.0,
                            held: held.0,
                            owned_since: row.try_get("owned_since").map_err(db_err)? }))
  }

  async fn save_inventory_item(&mut self, item: &InventoryItem) -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO inventory_items (owner_id, blueprint_id, available_json, held_json, owned_since) \
       VALUES ($1, $2, $3, $4, $5) \
       ON CONFLICT (owner_id, blueprint_id) DO UPDATE SET \
         available_json = EXCLUDED.available_json, \
         held_json = EXCLUDED.held_json",
    )
    .bind(item.owner_id.0)
    .bind(item.blueprint_id.0)
    .bind(Json(&item.available))
    .bind(Json(&item.held))
    .bind(item.owned_since)
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn get_item_instance(&mut self,
                             id: ItemInstanceId)
                             -> Result<Option<ItemInstance>, AppError>
  {
    let row = sqlx::query(
      "SELECT id, blueprint_id, owner_id, creator_id, current_health, max_health, hold_id, \
       serial_number, created_at \
       FROM item_instances WHERE id = $1 FOR UPDATE",
    )
    .bind(id.0)
    .fetch_optional(&mut *self.tx)
    .await
    .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let hold_raw: Option<Uuid> = row.try_get("hold_id").map_err(db_err)?;

    Ok(Some(ItemInstance { id: ItemInstanceId(row.try_get("id").map_err(db_err)?),
                           blueprint_id: BlueprintId(row.try_get("blueprint_id")
                                                        .map_err(db_err)?),
                           owner_id: AccountId(row.try_get("owner_id").map_err(db_err)?),
                           creator_id: AccountId(row.try_get("creator_id").map_err(db_err)?),
                           current_health: row.try_get("current_health").map_err(db_err)?,
                           max_health: row.try_get("max_health").map_err(db_err)?,
                           hold_id: hold_raw.map(HoldId),
                           serial_number: row.try_get("serial_number").map_err(db_err)?,
                           created_at: row.try_get("created_at").map_err(db_err)? }))
  }

  async fn save_item_instance(&mut self, instance: &ItemInstance) -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO item_instances \
       (id, blueprint_id, owner_id, creator_id, current_health, max_health, hold_id, serial_number, created_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
       ON CONFLICT (id) DO UPDATE SET \
         owner_id = EXCLUDED.owner_id, \
         current_health = EXCLUDED.current_health, \
         max_health = EXCLUDED.max_health, \
         hold_id = EXCLUDED.hold_id",
    )
    .bind(instance.id.0)
    .bind(instance.blueprint_id.0)
    .bind(instance.owner_id.0)
    .bind(instance.creator_id.0)
    .bind(instance.current_health)
    .bind(instance.max_health)
    .bind(instance.hold_id.map(|h| h.0))
    .bind(&instance.serial_number)
    .bind(instance.created_at)
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn get_craft_job(&mut self, id: CraftJobId) -> Result<Option<CraftJob>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM craft_jobs WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<CraftJob> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_craft_job(&mut self, job: &CraftJob) -> Result<(), AppError>
  {
    let status_kind = match job.status
    {
      CraftJobStatus::InProgress => "in_progress",
      CraftJobStatus::Completed { .. } => "completed",
      CraftJobStatus::Cancelled { .. } => "cancelled",
    };

    sqlx::query(
                "INSERT INTO craft_jobs \
       (id, producer_id, blueprint_id, status_kind, completes_at, state_json, started_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7) \
       ON CONFLICT (id) DO UPDATE SET \
         status_kind = EXCLUDED.status_kind, \
         state_json = EXCLUDED.state_json",
    ).bind(job.id.0)
     .bind(job.producer_id.0)
     .bind(job.blueprint_id.0)
     .bind(status_kind)
     .bind(job.completes_at)
     .bind(Json(job))
     .bind(job.started_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_resource_node(&mut self,
                             id: ResourceNodeId)
                             -> Result<Option<ResourceNode>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM resource_nodes WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<ResourceNode> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_resource_node(&mut self, node: &ResourceNode) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO resource_nodes \
       (id, jurisdiction_state_id, resource_blueprint_id, name, state_json, created_at) \
       VALUES ($1, $2, $3, $4, $5, $6) \
       ON CONFLICT (id) DO UPDATE SET \
         name = EXCLUDED.name, \
         state_json = EXCLUDED.state_json",
    ).bind(node.id.0)
     .bind(node.jurisdiction_state_id.0)
     .bind(node.resource_blueprint_id.0)
     .bind(&node.name)
     .bind(Json(node))
     .bind(node.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_service_contract(&mut self,
                                id: ServiceContractId)
                                -> Result<Option<ServiceContract>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM service_contracts WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<ServiceContract> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_service_contract(&mut self, contract: &ServiceContract) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO service_contracts \
       (id, client_id, contractor_id, arbiter_id, deadline_at, state_json, created_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7) \
       ON CONFLICT (id) DO UPDATE SET state_json = EXCLUDED.state_json",
    ).bind(contract.id.0)
     .bind(contract.client_id.0)
     .bind(contract.contractor_id.0)
     .bind(contract.arbiter_id.map(|a| a.0))
     .bind(contract.deadline_at)
     .bind(Json(contract))
     .bind(contract.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_subscription(&mut self, id: SubscriptionId)
                            -> Result<Option<Subscription>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM subscriptions WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<Subscription> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_subscription(&mut self, sub: &Subscription) -> Result<(), AppError>
  {
    let is_chargeable = matches!(sub.status,
                                 SubscriptionStatus::Active | SubscriptionStatus::PastDue { .. });
    sqlx::query(
                "INSERT INTO subscriptions \
       (id, payer_id, payee_id, is_chargeable, next_charge_at, state_json, created_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7) \
       ON CONFLICT (id) DO UPDATE SET \
         is_chargeable = EXCLUDED.is_chargeable, \
         next_charge_at = EXCLUDED.next_charge_at, \
         state_json = EXCLUDED.state_json",
    ).bind(sub.id.0)
     .bind(sub.payer_id.0)
     .bind(sub.payee_id.0)
     .bind(is_chargeable)
     .bind(sub.next_charge_at)
     .bind(Json(sub))
     .bind(sub.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_bank_profile(&mut self,
                            organization_id: AccountId)
                            -> Result<Option<BankProfile>, AppError>
  {
    let row =
      sqlx::query("SELECT state_json FROM bank_profiles WHERE organization_id = $1 FOR UPDATE")
        .bind(organization_id.0)
        .fetch_optional(&mut *self.tx)
        .await
        .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<BankProfile> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_bank_profile(&mut self, bank: &BankProfile) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO bank_profiles \
       (organization_id, regulator_jurisdiction_id, state_json, licensed_at) \
       VALUES ($1, $2, $3, $4) \
       ON CONFLICT (organization_id) DO UPDATE SET state_json = EXCLUDED.state_json",
    ).bind(bank.organization_id.0)
     .bind(bank.regulator_jurisdiction_id.0)
     .bind(Json(bank))
     .bind(bank.licensed_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_deposit(&mut self, id: DepositId) -> Result<Option<Deposit>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM deposits WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<Deposit> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_deposit(&mut self, deposit: &Deposit) -> Result<(), AppError>
  {
    let is_active = matches!(deposit.status, DepositStatus::Active);
    sqlx::query(
      "INSERT INTO deposits (id, bank_id, depositor_id, is_active, state_json, opened_at) \
       VALUES ($1, $2, $3, $4, $5, $6) \
       ON CONFLICT (id) DO UPDATE SET \
         is_active = EXCLUDED.is_active, \
         state_json = EXCLUDED.state_json",
    )
    .bind(deposit.id.0)
    .bind(deposit.bank_id.0)
    .bind(deposit.depositor_id.0)
    .bind(is_active)
    .bind(Json(deposit))
    .bind(deposit.opened_at)
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn get_loan(&mut self, id: LoanId) -> Result<Option<Loan>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM loans WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<Loan> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_loan(&mut self, loan: &Loan) -> Result<(), AppError>
  {
    let is_active = matches!(loan.status, LoanStatus::Active);
    sqlx::query(
                "INSERT INTO loans (id, lender_id, borrower_id, is_active, state_json, created_at) \
       VALUES ($1, $2, $3, $4, $5, $6) \
       ON CONFLICT (id) DO UPDATE SET \
         is_active = EXCLUDED.is_active, \
         state_json = EXCLUDED.state_json",
    ).bind(loan.id.0)
     .bind(loan.lender_id.0)
     .bind(loan.borrower_id.0)
     .bind(is_active)
     .bind(Json(loan))
     .bind(loan.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_credit_score(&mut self,
                            account_id: AccountId)
                            -> Result<Option<CreditScore>, AppError>
  {
    let row = sqlx::query("SELECT score FROM credit_scores WHERE account_id = $1")
      .bind(account_id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    let Some(row) = row
    else
    {
      return Ok(None);
    };

    let raw: i16 = row.try_get("score").map_err(db_err)?;
    let val = serde_json::from_value::<CreditScore>(serde_json::json!(raw)).map_err(json_err)?;
    Ok(Some(val))
  }

  async fn save_credit_score(&mut self,
                             account_id: AccountId,
                             score: CreditScore)
                             -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO credit_scores (account_id, score, updated_at) \
       VALUES ($1, $2, now()) \
       ON CONFLICT (account_id) DO UPDATE SET score = EXCLUDED.score, updated_at = now()",
    ).bind(account_id.0)
     .bind(score.value() as i16)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_equity_share(&mut self, id: SecurityId) -> Result<Option<EquityShare>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM equity_shares WHERE id = $1 FOR UPDATE")
      .bind(id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<EquityShare> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_equity_share(&mut self, share: &EquityShare) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO equity_shares (id, issuer_org_id, ticker, state_json, created_at) \
       VALUES ($1, $2, $3, $4, $5) \
       ON CONFLICT (id) DO UPDATE SET state_json = EXCLUDED.state_json",
    ).bind(share.id.0)
     .bind(share.issuer_org_id.0)
     .bind(&share.ticker)
     .bind(Json(share))
     .bind(share.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn get_state_demographics(&mut self,
                                  state_id: AccountId)
                                  -> Result<Option<StateDemographics>, AppError>
  {
    let row = sqlx::query("SELECT state_json FROM state_demographics WHERE state_id = $1")
      .bind(state_id.0)
      .fetch_optional(&mut *self.tx)
      .await
      .map_err(db_err)?;

    match row
    {
      Some(r) =>
      {
        let state: Json<StateDemographics> = r.try_get("state_json").map_err(db_err)?;
        Ok(Some(state.0))
      }
      None => Ok(None),
    }
  }

  async fn save_state_demographics(&mut self,
                                   demographics: &StateDemographics)
                                   -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO state_demographics (state_id, population, wellbeing, state_json, updated_at) \
       VALUES ($1, $2, $3, $4, now()) \
       ON CONFLICT (state_id) DO UPDATE SET \
         population = EXCLUDED.population, \
         wellbeing = EXCLUDED.wellbeing, \
         state_json = EXCLUDED.state_json, \
         updated_at = now()",
    )
    .bind(demographics.state_id.0)
    .bind(demographics.population as i64)
    .bind(demographics.wellbeing)
    .bind(Json(demographics))
    .execute(&mut *self.tx)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  async fn save_macro_snapshot(&mut self, snapshot: &MacroSnapshot) -> Result<(), AppError>
  {
    let sk = scope_key(snapshot.scope);
    sqlx::query(
                "INSERT INTO macro_snapshots (game_month_id, scope_key, state_json, recorded_at) \
       VALUES ($1, $2, $3, $4) \
       ON CONFLICT (game_month_id, scope_key) DO UPDATE SET \
         state_json = EXCLUDED.state_json, \
         recorded_at = EXCLUDED.recorded_at",
    ).bind(snapshot.game_month_id as i64)
     .bind(sk)
     .bind(Json(snapshot))
     .bind(snapshot.recorded_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn save_net_worth_snapshot(&mut self,
                                   snapshot: &AccountNetWorthSnapshot)
                                   -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO account_net_worth_snapshots \
       (account_id, game_month_id, wallets_mlc, deposits_mlc, securities_mlc, inventory_mlc, \
        debts_mlc, recorded_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
       ON CONFLICT (account_id, game_month_id) DO UPDATE SET \
         wallets_mlc = EXCLUDED.wallets_mlc, \
         deposits_mlc = EXCLUDED.deposits_mlc, \
         securities_mlc = EXCLUDED.securities_mlc, \
         inventory_mlc = EXCLUDED.inventory_mlc, \
         debts_mlc = EXCLUDED.debts_mlc, \
         recorded_at = EXCLUDED.recorded_at",
    ).bind(snapshot.account_id.0)
     .bind(snapshot.game_month_id as i64)
     .bind(snapshot.wallets_mlc)
     .bind(snapshot.deposits_mlc)
     .bind(snapshot.securities_mlc)
     .bind(snapshot.inventory_mlc)
     .bind(snapshot.debts_mlc)
     .bind(snapshot.recorded_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn append_outbox_event(&mut self, event: &OutboxEvent) -> Result<(), AppError>
  {
    sqlx::query(
                "INSERT INTO outbox_events (id, kind_json, target_app_id, created_at) \
       VALUES ($1, $2, $3, $4)",
    ).bind(event.id.0)
     .bind(Json(&event.kind))
     .bind(event.target_app_id.as_ref().map(AppClientId::as_str))
     .bind(event.created_at)
     .execute(&mut *self.tx)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  async fn commit(self) -> Result<(), AppError>
  {
    self.tx.commit().await.map_err(db_err)?;
    Ok(())
  }
}

fn map_payment_intent_row(row: &sqlx::postgres::PgRow) -> Result<PaymentIntent, AppError>
{
  let app_raw: String = row.try_get("app_id").map_err(db_err)?;
  let app_id = AppClientId::try_from(app_raw).map_err(|e| AppError::Repository(e.to_string()))?;
  let lot: Json<AssetLot> = row.try_get("lot_json").map_err(db_err)?;
  let status: Json<PaymentIntentStatus> = row.try_get("status_json").map_err(db_err)?;
  let mode_raw: String = row.try_get("capture_mode").map_err(db_err)?;
  let capture_mode = match mode_raw.as_str()
  {
    "Immediate" => CaptureMode::Immediate,
    "Hold" => CaptureMode::Hold,
    other =>
    {
      return Err(AppError::Repository(format!("unknown capture_mode: {other}")));
    }
  };

  Ok(PaymentIntent { id: PaymentIntentId(row.try_get("id").map_err(db_err)?),
                     app_id,
                     merchant_id: AccountId(row.try_get("merchant_id").map_err(db_err)?),
                     lot: lot.0,
                     capture_mode,
                     idempotency_key: row.try_get("idempotency_key").map_err(db_err)?,
                     description: row.try_get("description").map_err(db_err)?,
                     status: status.0,
                     created_at: row.try_get("created_at").map_err(db_err)?,
                     expires_at: row.try_get("expires_at").map_err(db_err)? })
}
