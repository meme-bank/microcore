use chrono::{
  DateTime,
  Utc,
};
use membank_domain::{
  entity::economic::{
    hold::{
      Hold,
      HoldId,
      HoldReason,
    },
    ledger::{
      LedgerEntry,
      LedgerTransaction,
      LedgerTransactionId,
      LedgerTransactionKind,
    },
    transfer_note::{
      TransferNote,
      TransferNoteType,
    },
    wallet::WalletId,
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetAmount,
      AssetId,
      AssetLot,
    },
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
    TransactionContext,
    UnitOfWork,
  },
  service::lock_wallets_sorted,
};

#[derive(Debug, Clone)]
pub struct TransferCommand
{
  pub actor_id: AccountId,
  pub sender_wallet_id: WalletId,
  pub receiver_wallet_id: WalletId,
  pub amount: Money,
  pub note_type: TransferNoteType,
  /// Если задана юрисдикция и кошелёк казны, со сделки автоматически удерживается `SalesTax`.
  pub tax_jurisdiction_id: Option<AccountId>,
  pub treasury_wallet_id: Option<WalletId>,
  pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferReceipt
{
  pub ledger_tx_id: LedgerTransactionId,
  pub net_transferred: Money,
  pub tax_withheld: Money,
}

#[derive(Debug, Clone)]
pub struct CreateCurrencyHoldCommand
{
  pub actor_id: AccountId,
  pub wallet_id: WalletId,
  pub amount: Money,
  pub reason: HoldReason,
  pub expires_at: Option<DateTime<Utc>>,
}

/// Сервис денежных переводов и валютного эскроу (`Hold`).
pub struct TransferService<U, C>
{
  uow: U,
  clock: C,
}

impl<U, C> TransferService<U, C>
  where U: UnitOfWork,
        C: Clock
{
  pub fn new(uow: U, clock: C) -> Self { Self { uow, clock } }

  /// Атомарный перевод между кошельками с детерминированной блокировкой, опциональным НДС,
  /// двойной бухгалтерией (`LedgerTransaction`) и публикацией события в `Outbox`.
  pub async fn transfer(&self, cmd: TransferCommand) -> Result<TransferReceipt, AppError>
  {
    if cmd.sender_wallet_id == cmd.receiver_wallet_id
    {
      return Err(AppError::Validation("sender and receiver wallets must be distinct"));
    }

    let mut tx = self.uow.begin().await?;

    let mut wallet_ids = vec![cmd.sender_wallet_id, cmd.receiver_wallet_id];
    if let Some(treasury_wid) = cmd.treasury_wallet_id
    {
      wallet_ids.push(treasury_wid);
    }

    let mut wallets = lock_wallets_sorted(&mut tx, &wallet_ids).await?;
    let sender = wallets.remove(&cmd.sender_wallet_id)
                        .ok_or(AppError::NotFound("sender wallet"))?;
    let mut receiver = wallets.remove(&cmd.receiver_wallet_id)
                              .ok_or(AppError::NotFound("receiver wallet"))?;

    if sender.owner_id != cmd.actor_id
    {
      return Err(AppError::Unauthorized("actor does not own sender wallet"));
    }

    let rate_to_leuro = match tx.get_currency(&cmd.amount.currency_code).await?
    {
      Some(c) => c.exchange_rate_to_leuro,
      None if cmd.amount.currency_code.is_leuro() => Decimal::ONE,
      None => return Err(AppError::NotFound("currency")),
    };

    let mut sender = sender;
    sender.withdraw(&cmd.amount)?;

    let mut entries = vec![LedgerEntry::debit(sender.owner_id,
                                              AssetLot::money(cmd.amount.clone())?)];

    let (net_amount, tax_amount) =
      if let (Some(jurisdiction_id), Some(treasury_wid)) =
        (cmd.tax_jurisdiction_id, cmd.treasury_wallet_id)
      {
        if let Some(policy) = tx.get_tax_policy(jurisdiction_id).await?
        {
          let breakdown = policy.calculate_sales_tax(&cmd.amount)?;
          if breakdown.tax.is_positive()
          {
            let mut treasury = wallets.remove(&treasury_wid)
                                      .ok_or(AppError::NotFound("treasury wallet"))?;
            treasury.deposit(&breakdown.tax)?;
            entries.push(LedgerEntry::credit(treasury.owner_id,
                                             AssetLot::money(breakdown.tax.clone())?));
            tx.save_wallet(&treasury).await?;
            tx.append_transfer_note(&TransferNote::new(sender.id,
                                                       treasury.id,
                                                       breakdown.tax.clone(),
                                                       rate_to_leuro,
                                                       TransferNoteType::Tax,
                                                       None,
                                                       None,
                                                       Some("SalesTax".into())))
              .await?;
          }
          (breakdown.net, breakdown.tax)
        }
        else
        {
          (cmd.amount.clone(),
           Money::zero(cmd.amount.currency_code.clone()))
        }
      }
      else
      {
        (cmd.amount.clone(),
         Money::zero(cmd.amount.currency_code.clone()))
      };

    receiver.deposit(&net_amount)?;
    entries.push(LedgerEntry::credit(receiver.owner_id, AssetLot::money(net_amount.clone())?));

    let ledger_tx = LedgerTransaction::new(LedgerTransactionKind::Transfer,
                                           entries,
                                           None,
                                           None,
                                           cmd.description.clone())?;

    let note = TransferNote::new(sender.id,
                                 receiver.id,
                                 net_amount.clone(),
                                 rate_to_leuro,
                                 cmd.note_type,
                                 None,
                                 Some(ledger_tx.id.0),
                                 cmd.description);

    tx.save_wallet(&sender).await?;
    tx.save_wallet(&receiver).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.append_transfer_note(&note).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::TransferCompleted { tx_id: ledger_tx.id,
                                                                                  sender_wallet_id:
                                                                                    sender.id,
                                                                                  receiver_wallet_id:
                                                                                    receiver.id,
                                                                                  amount:
                                                                                    net_amount.clone() },
                                             None))
      .await?;

    tx.commit().await?;

    Ok(TransferReceipt { ledger_tx_id: ledger_tx.id,
                         net_transferred: net_amount,
                         tax_withheld: tax_amount })
  }

  /// Заморозить средства в кошельке (`available -> held`) и создать запись `Hold`.
  pub async fn create_currency_hold(&self,
                                    cmd: CreateCurrencyHoldCommand)
                                    -> Result<Hold, AppError>
  {
    let mut tx = self.uow.begin().await?;
    let mut wallet = tx.get_wallet_for_update(cmd.wallet_id)
                       .await?
                       .ok_or(AppError::NotFound("wallet"))?;

    if wallet.owner_id != cmd.actor_id
    {
      return Err(AppError::Unauthorized("actor does not own wallet"));
    }

    wallet.hold(&cmd.amount)?;
    let hold = Hold::new(wallet.owner_id,
                         AssetLot::money(cmd.amount)?,
                         cmd.reason,
                         cmd.expires_at)?;

    tx.save_wallet(&wallet).await?;
    tx.save_hold(&hold).await?;
    tx.commit().await?;

    Ok(hold)
  }

  /// Разморозить удержание обратно на доступный баланс кошелька (`held -> available`).
  pub async fn release_currency_hold(&self,
                                     hold_id: HoldId,
                                     wallet_id: WalletId)
                                     -> Result<Hold, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut hold = tx.get_hold(hold_id)
                     .await?
                     .ok_or(AppError::NotFound("hold"))?;
    let mut wallet = tx.get_wallet_for_update(wallet_id)
                       .await?
                       .ok_or(AppError::NotFound("wallet"))?;

    let amount = extract_currency_money(&hold.lot)?;
    hold.release(now)?;
    wallet.release_hold(&amount)?;

    tx.save_hold(&hold).await?;
    tx.save_wallet(&wallet).await?;
    tx.commit().await?;

    Ok(hold)
  }

  /// Завершить эскроу: списать `held` у владельца и зачислить получателю с записью в `LedgerTransaction`.
  pub async fn capture_currency_hold(&self,
                                     hold_id: HoldId,
                                     source_wallet_id: WalletId,
                                     recipient_wallet_id: WalletId)
                                     -> Result<LedgerTransactionId, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut hold = tx.get_hold(hold_id)
                     .await?
                     .ok_or(AppError::NotFound("hold"))?;
    let amount = extract_currency_money(&hold.lot)?;

    let mut wallets = lock_wallets_sorted(&mut tx, &[source_wallet_id, recipient_wallet_id]).await?;
    let mut source = wallets.remove(&source_wallet_id)
                            .ok_or(AppError::NotFound("source wallet"))?;
    let mut recipient = wallets.remove(&recipient_wallet_id)
                               .ok_or(AppError::NotFound("recipient wallet"))?;

    hold.capture(recipient.owner_id, now)?;
    source.capture_hold(&amount)?;
    recipient.deposit(&amount)?;

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Transfer,
                                                       source.owner_id,
                                                       recipient.owner_id,
                                                       hold.lot.clone(),
                                                       None,
                                                       Some(hold.id.0),
                                                       Some("Escrow capture".into()))?;

    tx.save_hold(&hold).await?;
    tx.save_wallet(&source).await?;
    tx.save_wallet(&recipient).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.commit().await?;

    Ok(ledger_tx.id)
  }
}

pub(crate) fn extract_currency_money(lot: &AssetLot) -> Result<Money, AppError>
{
  match (&lot.asset, lot.amount)
  {
    (AssetId::Currency(code), AssetAmount::Currency(amount)) => Ok(Money::new(amount, code.clone())),
    _ => Err(AppError::Validation("hold/intent lot is not a currency asset")),
  }
}
