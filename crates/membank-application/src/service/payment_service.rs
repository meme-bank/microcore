use chrono::{
  DateTime,
  Utc,
};
use membank_domain::{
  entity::economic::{
    allowance::AllowanceId,
    hold::{
      Hold,
      HoldReason,
    },
    ledger::{
      LedgerTransaction,
      LedgerTransactionId,
      LedgerTransactionKind,
    },
    payment_intent::{
      CaptureMode,
      PaymentIntent,
      PaymentIntentId,
    },
    transfer_note::{
      TransferNote,
      TransferNoteType,
    },
    wallet::WalletId,
  },
  value::{
    account_id::{
      AccountId,
      AppClientId,
    },
    asset::AssetLot,
    money::Money,
  },
};
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};

use crate::{
  error::AppError,
  events::{
    OutboxEvent,
    OutboxEventKind,
  },
  ports::{
    Clock,
    IdempotencyRecord,
    TransactionContext,
    UnitOfWork,
  },
  service::{
    lock_wallets_sorted,
    transfer_service::extract_currency_money,
  },
};

#[derive(Debug, Clone)]
pub struct DelegatedDebitCommand
{
  pub app_id: AppClientId,
  pub allowance_id: AllowanceId,
  pub recipient_wallet_id: WalletId,
  pub amount: Money,
  pub idempotency_key: String,
  pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegatedDebitReceipt
{
  pub ledger_tx_id: LedgerTransactionId,
  pub allowance_id: AllowanceId,
  pub charged: Money,
  pub remaining_period_limit: Decimal,
  /// `true`, если операция была переиграна по ранее обработанному `Idempotency-Key` (без повторного списания).
  pub replayed: bool,
}

#[derive(Debug, Clone)]
pub struct CreatePaymentIntentCommand
{
  pub app_id: AppClientId,
  pub merchant_id: AccountId,
  pub lot: AssetLot,
  pub capture_mode: CaptureMode,
  pub idempotency_key: String,
  pub description: Option<String>,
  pub expires_at: DateTime<Utc>,
}

/// Платёжный шлюз для сторонних ботов и интернет-магазинов:
/// автокошельки (`SpendingAllowance` + `Idempotency-Key`) и инвойсы `PaymentIntent` («Оплатить через НБМ»).
pub struct PaymentService<U, C>
{
  uow: U,
  clock: C,
}

impl<U, C> PaymentService<U, C>
  where U: UnitOfWork,
        C: Clock
{
  pub fn new(uow: U, clock: C) -> Self { Self { uow, clock } }

  /// Делегированное списание с автокошелька по мандату `SpendingAllowance`.
  /// Защищено `Idempotency-Key`, проверкой принадлежности `app_id`, лимитами мандата и аудитом в `Outbox`.
  pub async fn debit_via_allowance(&self,
                                   cmd: DelegatedDebitCommand)
                                   -> Result<DelegatedDebitReceipt, AppError>
  {
    if cmd.idempotency_key.trim().is_empty()
    {
      return Err(AppError::Validation("Idempotency-Key is required for delegated debits"));
    }

    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    // Идемпотентность: при повторе запроса с тем же ключом возвращаем сохранённый чек без повторного списания.
    if let Some(existing) = tx.get_idempotency_record(&cmd.app_id, &cmd.idempotency_key)
                              .await?
    {
      let mut cached: DelegatedDebitReceipt =
        serde_json::from_str(&existing.response_json).map_err(|e| {
                                                       AppError::Repository(e.to_string())
                                                     })?;
      cached.replayed = true;
      return Ok(cached);
    }

    let mut allowance = tx.get_allowance(cmd.allowance_id)
                          .await?
                          .ok_or(AppError::NotFound("spending allowance"))?;
    if allowance.app_id != cmd.app_id
    {
      return Err(AppError::Unauthorized("app_id does not match spending allowance"));
    }

    let mut wallets =
      lock_wallets_sorted(&mut tx, &[allowance.wallet_id, cmd.recipient_wallet_id]).await?;
    let mut source = wallets.remove(&allowance.wallet_id)
                            .ok_or(AppError::NotFound("auto wallet"))?;
    let mut recipient = wallets.remove(&cmd.recipient_wallet_id)
                               .ok_or(AppError::NotFound("recipient wallet"))?;

    source.ensure_delegated_debit_allowed()?;
    allowance.authorize_debit(&cmd.amount, recipient.owner_id, now)?;

    source.withdraw(&cmd.amount)?;
    recipient.deposit(&cmd.amount)?;

    let rate_to_leuro = match tx.get_currency(&cmd.amount.currency_code).await?
    {
      Some(c) => c.exchange_rate_to_leuro,
      None if cmd.amount.currency_code.is_leuro() => Decimal::ONE,
      None => return Err(AppError::NotFound("currency")),
    };

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::DelegatedDebit,
                                                       source.owner_id,
                                                       recipient.owner_id,
                                                       AssetLot::money(cmd.amount.clone())?,
                                                       Some(cmd.app_id.clone()),
                                                       Some(allowance.id.0),
                                                       cmd.description.clone())?;

    let note = TransferNote::new(source.id,
                                 recipient.id,
                                 cmd.amount.clone(),
                                 rate_to_leuro,
                                 TransferNoteType::DelegatedDebit,
                                 Some(cmd.app_id.clone()),
                                 Some(allowance.id.0),
                                 cmd.description);

    let receipt = DelegatedDebitReceipt { ledger_tx_id: ledger_tx.id,
                                          allowance_id: allowance.id,
                                          charged: cmd.amount.clone(),
                                          remaining_period_limit:
                                            allowance.remaining_in_period(now),
                                          replayed: false };

    let record =
      IdempotencyRecord { app_id: cmd.app_id.clone(),
                          key: cmd.idempotency_key,
                          response_json:
                            serde_json::to_string(&receipt).map_err(|e| {
                                                             AppError::Repository(e.to_string())
                                                           })?,
                          created_at: now };

    tx.save_allowance(&allowance).await?;
    tx.save_wallet(&source).await?;
    tx.save_wallet(&recipient).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.append_transfer_note(&note).await?;
    tx.save_idempotency_record(&record).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::AllowanceDebited { allowance_id:
                                                                                   allowance.id,
                                                                                 app_id:
                                                                                   cmd.app_id.clone(),
                                                                                 wallet_id:
                                                                                   source.id,
                                                                                 recipient_id:
                                                                                   recipient.owner_id,
                                                                                 amount: cmd.amount },
                                             Some(cmd.app_id)))
      .await?;

    tx.commit().await?;
    Ok(receipt)
  }

  /// Идемпотентно создать платёжный инвойс `PaymentIntent` для интернет-магазина.
  pub async fn create_payment_intent(&self,
                                     cmd: CreatePaymentIntentCommand)
                                     -> Result<PaymentIntent, AppError>
  {
    let mut tx = self.uow.begin().await?;

    if let Some(existing) = tx.find_payment_intent_by_idempotency(&cmd.app_id, &cmd.idempotency_key)
                              .await?
    {
      return Ok(existing);
    }

    let intent = PaymentIntent::new(cmd.app_id,
                                    cmd.merchant_id,
                                    cmd.lot,
                                    cmd.capture_mode,
                                    cmd.idempotency_key,
                                    cmd.description,
                                    cmd.expires_at)?;

    tx.save_payment_intent(&intent).await?;
    tx.commit().await?;
    Ok(intent)
  }

  /// Подтверждение покупателем мгновенного инвойса (`CaptureMode::Immediate`).
  /// В той же транзакции кладёт `PaymentIntentSucceeded` в `Outbox` для HMAC-вебхука магазину.
  pub async fn pay_intent_immediate(&self,
                                    intent_id: PaymentIntentId,
                                    payer_id: AccountId,
                                    payer_wallet_id: WalletId,
                                    merchant_wallet_id: WalletId)
                                    -> Result<LedgerTransactionId, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut intent = tx.get_payment_intent(intent_id)
                       .await?
                       .ok_or(AppError::NotFound("payment intent"))?;
    let amount = extract_currency_money(&intent.lot)?;

    let mut wallets = lock_wallets_sorted(&mut tx, &[payer_wallet_id, merchant_wallet_id]).await?;
    let mut payer_wallet = wallets.remove(&payer_wallet_id)
                                  .ok_or(AppError::NotFound("payer wallet"))?;
    let mut merchant_wallet = wallets.remove(&merchant_wallet_id)
                                     .ok_or(AppError::NotFound("merchant wallet"))?;

    if payer_wallet.owner_id != payer_id
    {
      return Err(AppError::Unauthorized("payer does not own payer wallet"));
    }
    if merchant_wallet.owner_id != intent.merchant_id
    {
      return Err(AppError::Validation("merchant wallet does not belong to intent merchant"));
    }

    intent.complete_immediate(payer_id, now)?;
    payer_wallet.withdraw(&amount)?;
    merchant_wallet.deposit(&amount)?;

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::PaymentIntent,
                                                       payer_id,
                                                       intent.merchant_id,
                                                       intent.lot.clone(),
                                                       Some(intent.app_id.clone()),
                                                       Some(intent.id.0),
                                                       intent.description.clone())?;

    tx.save_payment_intent(&intent).await?;
    tx.save_wallet(&payer_wallet).await?;
    tx.save_wallet(&merchant_wallet).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::PaymentIntentSucceeded { intent_id:
                                                                                         intent.id,
                                                                                       app_id:
                                                                                         intent.app_id
                                                                                               .clone(),
                                                                                       merchant_id:
                                                                                         intent.merchant_id,
                                                                                       payer_id,
                                                                                       lot: intent.lot },
                                             Some(intent.app_id)))
      .await?;

    tx.commit().await?;
    Ok(ledger_tx.id)
  }

  /// Фаза 1 двухфазного чекаута (`CaptureMode::Hold`): заморозка средств покупателя в эскроу.
  pub async fn authorize_intent_hold(&self,
                                     intent_id: PaymentIntentId,
                                     payer_id: AccountId,
                                     payer_wallet_id: WalletId)
                                     -> Result<Hold, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut intent = tx.get_payment_intent(intent_id)
                       .await?
                       .ok_or(AppError::NotFound("payment intent"))?;
    let amount = extract_currency_money(&intent.lot)?;

    let mut payer_wallet = tx.get_wallet_for_update(payer_wallet_id)
                             .await?
                             .ok_or(AppError::NotFound("payer wallet"))?;
    if payer_wallet.owner_id != payer_id
    {
      return Err(AppError::Unauthorized("payer does not own payer wallet"));
    }

    let hold = Hold::new(payer_id,
                         intent.lot.clone(),
                         HoldReason::PaymentIntent { intent_id: intent.id.0 },
                         Some(intent.expires_at))?;

    intent.authorize_hold(payer_id, hold.id, now)?;
    payer_wallet.hold(&amount)?;

    tx.save_hold(&hold).await?;
    tx.save_payment_intent(&intent).await?;
    tx.save_wallet(&payer_wallet).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::PaymentIntentHoldAuthorized { intent_id:
                                                                                              intent.id,
                                                                                            app_id:
                                                                                              intent.app_id
                                                                                                    .clone(),
                                                                                            hold_id:
                                                                                              hold.id,
                                                                                            payer_id,
                                                                                            lot:
                                                                                              intent.lot },
                                             Some(intent.app_id)))
      .await?;

    tx.commit().await?;
    Ok(hold)
  }

  /// Фаза 2 двухфазного чекаута: списание замороженных средств на счёт магазина после отгрузки товара.
  pub async fn capture_intent_hold(&self,
                                   intent_id: PaymentIntentId,
                                   app_id: &AppClientId,
                                   payer_wallet_id: WalletId,
                                   merchant_wallet_id: WalletId)
                                   -> Result<LedgerTransactionId, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut intent = tx.get_payment_intent(intent_id)
                       .await?
                       .ok_or(AppError::NotFound("payment intent"))?;
    if &intent.app_id != app_id
    {
      return Err(AppError::Unauthorized("app_id does not own payment intent"));
    }

    let amount = extract_currency_money(&intent.lot)?;
    let (payer_id, hold_id) = intent.capture_hold(now)?;

    let mut hold = tx.get_hold(hold_id)
                     .await?
                     .ok_or(AppError::NotFound("hold"))?;
    let mut wallets = lock_wallets_sorted(&mut tx, &[payer_wallet_id, merchant_wallet_id]).await?;
    let mut payer_wallet = wallets.remove(&payer_wallet_id)
                                  .ok_or(AppError::NotFound("payer wallet"))?;
    let mut merchant_wallet = wallets.remove(&merchant_wallet_id)
                                     .ok_or(AppError::NotFound("merchant wallet"))?;

    if merchant_wallet.owner_id != intent.merchant_id
    {
      return Err(AppError::Validation("merchant wallet does not belong to intent merchant"));
    }

    hold.capture(intent.merchant_id, now)?;
    payer_wallet.capture_hold(&amount)?;
    merchant_wallet.deposit(&amount)?;

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::PaymentIntent,
                                                       payer_id,
                                                       intent.merchant_id,
                                                       intent.lot.clone(),
                                                       Some(intent.app_id.clone()),
                                                       Some(intent.id.0),
                                                       intent.description.clone())?;

    tx.save_hold(&hold).await?;
    tx.save_payment_intent(&intent).await?;
    tx.save_wallet(&payer_wallet).await?;
    tx.save_wallet(&merchant_wallet).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::PaymentIntentSucceeded { intent_id:
                                                                                         intent.id,
                                                                                       app_id:
                                                                                         intent.app_id
                                                                                               .clone(),
                                                                                       merchant_id:
                                                                                         intent.merchant_id,
                                                                                       payer_id,
                                                                                       lot: intent.lot },
                                             Some(intent.app_id)))
      .await?;

    tx.commit().await?;
    Ok(ledger_tx.id)
  }
}
