use membank_domain::{
  entity::{
    economic::{
      ledger::{
        LedgerTransaction,
        LedgerTransactionKind,
      },
      wallet::WalletId,
    },
    finance::{
      deposit::DepositId,
      loan::{
        CreditScore,
        LoanId,
        LoanSecurityKind,
      },
    },
    macro_econ::{
      analytics::AccountNetWorthSnapshot,
      snapshot::MacroSnapshot,
    },
    trading::{
      resource_node::ResourceNodeId,
      subscription::{
        SubscriptionId,
        SubscriptionStatus,
      },
    },
  },
  value::{
    asset::AssetLot,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepositTickOutcome
{
  InterestPaid(Money),
  /// У банка не хватило реальных средств на выплату процентов -> дефолт вклада и банкротство банка!
  BankInsolvent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionTickOutcome
{
  NotDueYet,
  Charged(Money),
  PastDue
  {
    failed_attempts: u32,
  },
  Paused,
}

/// Сервис суточных игровых тиков (`00:00 UTC` = `1 игровой месяц`), вызываемый из `membank-worker`.
/// Каждый обработчик выполняется в короткой идемпотентной транзакции (паттерн Fan-out).
pub struct TickService<U, C>
{
  uow: U,
  clock: C,
}

impl<U, C> TickService<U, C>
  where U: UnitOfWork,
        C: Clock
{
  pub fn new(uow: U, clock: C) -> Self { Self { uow, clock } }

  /// Идемпотентное начисление процентов по депозиту за `game_month_id`.
  /// Никакого «печатного станка»: банк платит со своего реального счёта, а при нехватке средств — банкротится.
  pub async fn process_deposit_monthly_tick(&self,
                                            deposit_id: DepositId,
                                            game_month_id: u64,
                                            bank_operational_wallet_id: WalletId,
                                            depositor_wallet_id: WalletId)
                                            -> Result<DepositTickOutcome, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut deposit = tx.get_deposit(deposit_id)
                        .await?
                        .ok_or(AppError::NotFound("deposit"))?;
    let mut bank = tx.get_bank_profile(deposit.bank_id)
                     .await?
                     .ok_or(AppError::NotFound("bank profile"))?;

    let interest = deposit.accrue_monthly_interest(game_month_id)?;

    let mut wallets =
      lock_wallets_sorted(&mut tx, &[bank_operational_wallet_id, depositor_wallet_id]).await?;
    let mut bank_w = wallets.remove(&bank_operational_wallet_id)
                            .ok_or(AppError::NotFound("bank operational wallet"))?;
    let mut depositor_w = wallets.remove(&depositor_wallet_id)
                                 .ok_or(AppError::NotFound("depositor wallet"))?;

    if interest.is_positive() && bank_w.available.amount < interest.amount
    {
      // Банк не способен обслуживать обязательства по вкладу -> дефолт + банкротство банка
      deposit.mark_defaulted(now)?;
      bank.declare_insolvency(now);
      tx.save_deposit(&deposit).await?;
      tx.save_bank_profile(&bank).await?;
      tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::BankInsolvencyDeclared { bank_id:
                                                                                           bank.organization_id,
                                                                                         triggering_deposit_id:
                                                                                           deposit.id },
                                               None))
        .await?;
      tx.commit().await?;
      return Ok(DepositTickOutcome::BankInsolvent);
    }

    if interest.is_positive() && !deposit.capitalize_interest
    {
      bank_w.withdraw(&interest)?;
      depositor_w.deposit(&interest)?;

      let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Interest,
                                                         deposit.bank_id,
                                                         deposit.depositor_id,
                                                         AssetLot::money(interest.clone())?,
                                                         None,
                                                         Some(deposit.id.0),
                                                         Some("Monthly deposit interest".into()))?;
      tx.append_ledger_tx(&ledger_tx).await?;
    }

    tx.save_deposit(&deposit).await?;
    tx.save_wallet(&bank_w).await?;
    tx.save_wallet(&depositor_w).await?;
    tx.commit().await?;

    Ok(DepositTickOutcome::InterestPaid(interest))
  }

  /// Идемпотентный тик по кредиту: начисляет проценты, обновляет просрочки,
  /// снижает `CreditScore` и объявляет дефолт по беззалоговому кредиту при достижении лимита просрочек.
  pub async fn process_loan_monthly_tick(&self,
                                         loan_id: LoanId,
                                         game_month_id: u64,
                                         payment_received: bool)
                                         -> Result<Money, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut loan = tx.get_loan(loan_id)
                     .await?
                     .ok_or(AppError::NotFound("loan"))?;
    let interest = loan.accrue_monthly_tick(game_month_id, payment_received)?;

    if !payment_received
    {
      let mut score = tx.get_credit_score(loan.borrower_id)
                        .await?
                        .unwrap_or_else(CreditScore::initial);
      score.record_missed_payment();

      if loan.missed_payments >= loan.max_missed_payments
         && matches!(loan.security, LoanSecurityKind::Unsecured { .. })
      {
        loan.declare_default(now)?;
        score.record_default();
        tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::LoanDefaulted { loan_id: loan.id,
                                                                                  borrower_id:
                                                                                    loan.borrower_id,
                                                                                  lender_id:
                                                                                    loan.lender_id },
                                                 None))
          .await?;
      }
      tx.save_credit_score(loan.borrower_id, score).await?;
    }

    tx.save_loan(&loan).await?;
    tx.commit().await?;
    Ok(interest)
  }

  /// Обработать регулярную подписку: списать средства или перевести в `PastDue`/`Paused` без овердрафта.
  pub async fn process_subscription_tick(&self,
                                         subscription_id: SubscriptionId,
                                         payer_wallet_id: WalletId,
                                         payee_wallet_id: WalletId)
                                         -> Result<SubscriptionTickOutcome, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut sub = tx.get_subscription(subscription_id)
                    .await?
                    .ok_or(AppError::NotFound("subscription"))?;

    if !sub.is_due(now)
    {
      return Ok(SubscriptionTickOutcome::NotDueYet);
    }

    let mut wallets = lock_wallets_sorted(&mut tx, &[payer_wallet_id, payee_wallet_id]).await?;
    let mut payer_w = wallets.remove(&payer_wallet_id)
                             .ok_or(AppError::NotFound("payer wallet"))?;
    let mut payee_w = wallets.remove(&payee_wallet_id)
                             .ok_or(AppError::NotFound("payee wallet"))?;

    if payer_w.available.amount < sub.amount.amount
    {
      let outcome = match sub.record_failed_charge(now)?
      {
        SubscriptionStatus::PastDue { failed_attempts, .. } =>
        {
          SubscriptionTickOutcome::PastDue { failed_attempts: *failed_attempts }
        }
        SubscriptionStatus::Paused { .. } =>
        {
          tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::SubscriptionPaused { subscription_id:
                                                                                           sub.id,
                                                                                         payer_id:
                                                                                           sub.payer_id,
                                                                                         payee_id:
                                                                                           sub.payee_id },
                                                   None))
            .await?;
          SubscriptionTickOutcome::Paused
        }
        _ => SubscriptionTickOutcome::Paused,
      };
      tx.save_subscription(&sub).await?;
      tx.commit().await?;
      return Ok(outcome);
    }

    payer_w.withdraw(&sub.amount)?;
    payee_w.deposit(&sub.amount)?;
    sub.record_successful_charge(now)?;

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Subscription,
                                                       sub.payer_id,
                                                       sub.payee_id,
                                                       AssetLot::money(sub.amount.clone())?,
                                                       None,
                                                       Some(sub.id.0),
                                                       sub.description.clone())?;

    tx.save_subscription(&sub).await?;
    tx.save_wallet(&payer_w).await?;
    tx.save_wallet(&payee_w).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.commit().await?;

    Ok(SubscriptionTickOutcome::Charged(sub.amount))
  }

  /// Сбросить месячную квоту добычи месторождения в тике `00:00 UTC`
  /// с учётом опциональной РП-демографии государства (или `1.0x`, если модуль выключен).
  pub async fn reset_resource_node_monthly(&self,
                                           node_id: ResourceNodeId,
                                           use_demographics: bool)
                                           -> Result<Decimal, AppError>
  {
    let mut tx = self.uow.begin().await?;

    let mut node = tx.get_resource_node(node_id)
                     .await?
                     .ok_or(AppError::NotFound("resource node"))?;

    let multiplier = if use_demographics
    {
      tx.get_state_demographics(node.jurisdiction_state_id)
        .await?
        .map_or(Decimal::ONE, |d| d.extraction_quota_multiplier())
    }
    else
    {
      Decimal::ONE
    };

    let new_capacity = node.reset_monthly_quota(multiplier)?;
    tx.save_resource_node(&node).await?;
    tx.commit().await?;
    Ok(new_capacity)
  }

  /// Сохранить суточный макроэкономический срез и снимок капитала (`00:00 UTC`).
  pub async fn record_snapshots(&self,
                                macro_snapshot: Option<&MacroSnapshot>,
                                net_worth_snapshots: &[AccountNetWorthSnapshot])
                                -> Result<(), AppError>
  {
    let mut tx = self.uow.begin().await?;
    if let Some(snap) = macro_snapshot
    {
      tx.save_macro_snapshot(snap).await?;
    }
    for nw in net_worth_snapshots
    {
      tx.save_net_worth_snapshot(nw).await?;
    }
    tx.commit().await?;
    Ok(())
  }
}
