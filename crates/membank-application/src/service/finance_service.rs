use std::collections::BTreeMap;

use membank_domain::{
  entity::{
    economic::{
      hold::{
        Hold,
        HoldReason,
      },
      ledger::{
        LedgerEntry,
        LedgerTransaction,
        LedgerTransactionId,
        LedgerTransactionKind,
      },
      wallet::WalletId,
    },
    finance::{
      deposit::{
        Deposit,
        DepositId,
        DepositKind,
        DepositPayout,
      },
      loan::{
        CollateralInfo,
        CreditScore,
        Loan,
        LoanId,
        LoanSecurityKind,
      },
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetLot,
      SecurityId,
    },
    money::Money,
    rate::{
      AnnualPercentageRate,
      BasisPoints,
    },
  },
};
use rust_decimal::Decimal;
use uuid::Uuid;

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
  service::{
    lock_wallets_sorted,
    transfer_service::extract_currency_money,
  },
};

#[derive(Debug, Clone)]
pub struct OpenDepositCommand
{
  pub bank_id: AccountId,
  pub depositor_id: AccountId,
  pub depositor_wallet_id: WalletId,
  pub bank_operational_wallet_id: WalletId,
  pub bank_reserve_wallet_id: WalletId,
  pub principal: Money,
  pub principal_value_in_mlc: Decimal,
  pub apr: AnnualPercentageRate,
  pub kind: DepositKind,
  pub capitalize_interest: bool,
}

#[derive(Debug, Clone)]
pub struct IssueSecuredLoanCommand
{
  pub lender_id: AccountId,
  pub borrower_id: AccountId,
  pub lender_wallet_id: WalletId,
  pub borrower_wallet_id: WalletId,
  pub collateral_wallet_id: WalletId,
  pub principal: Money,
  pub collateral_amount: Money,
  pub apr: AnnualPercentageRate,
  pub term_game_months: u32,
  pub max_missed_payments: u32,
  pub liquidation_ltv_bps: BasisPoints,
}

#[derive(Debug, Clone)]
pub struct LiquidateLoanCommand
{
  pub loan_id: LoanId,
  pub debt_in_mlc: Decimal,
  pub collateral_value_in_mlc: Decimal,
  pub borrower_collateral_wallet_id: WalletId,
  pub lender_receive_wallet_id: WalletId,
}

#[derive(Debug, Clone)]
pub struct DistributeDividendsCommand
{
  pub security_id: SecurityId,
  pub actor_id: AccountId,
  pub company_wallet_id: WalletId,
  pub dividend_per_share: Money,
  /// Карта `shareholder_account_id -> wallet_id` для зачисления дивидендов.
  pub shareholder_wallets: BTreeMap<AccountId, WalletId>,
  /// Опциональная юрисдикция и кошелёк казны для автоматического удержания `DividendTax`.
  pub tax_jurisdiction_id: Option<AccountId>,
  pub treasury_wallet_id: Option<WalletId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DividendDistributionReceipt
{
  pub ledger_tx_id: LedgerTransactionId,
  pub total_gross: Money,
  pub total_tax: Money,
  pub total_net: Money,
  pub shareholders_paid: usize,
}

/// Сервис финансового сектора: депозиты с обязательным резервированием, залоговые/беззалоговые
/// кредиты, LTV-ликвидация и распределение дивидендов акционерам.
pub struct FinanceService<U, C>
{
  uow: U,
  clock: C,
}

impl<U, C> FinanceService<U, C>
  where U: UnitOfWork,
        C: Clock
{
  pub fn new(uow: U, clock: C) -> Self { Self { uow, clock } }

  /// Открыть банковский депозит: переводит средства вкладчика в банк и автоматически
  /// направляет нормативную долю (`reserve_ratio_bps`) на обязательный резервный счёт банка.
  pub async fn open_deposit(&self, cmd: OpenDepositCommand) -> Result<Deposit, AppError>
  {
    let mut tx = self.uow.begin().await?;

    let mut bank = tx.get_bank_profile(cmd.bank_id)
                     .await?
                     .ok_or(AppError::NotFound("bank profile"))?;

    let mut wallets = lock_wallets_sorted(&mut tx,
                                          &[cmd.depositor_wallet_id,
                                            cmd.bank_operational_wallet_id,
                                            cmd.bank_reserve_wallet_id]).await?;
    let mut depositor_w = wallets.remove(&cmd.depositor_wallet_id)
                                 .ok_or(AppError::NotFound("depositor wallet"))?;
    let mut bank_op_w = wallets.remove(&cmd.bank_operational_wallet_id)
                               .ok_or(AppError::NotFound("bank operational wallet"))?;
    let mut bank_res_w = wallets.remove(&cmd.bank_reserve_wallet_id)
                                .ok_or(AppError::NotFound("bank reserve wallet"))?;

    if depositor_w.owner_id != cmd.depositor_id
    {
      return Err(AppError::Unauthorized("depositor does not own wallet"));
    }
    if bank_op_w.owner_id != cmd.bank_id || bank_res_w.owner_id != cmd.bank_id
    {
      return Err(AppError::Validation("bank wallets must belong to bank_id"));
    }

    let _reserve_mlc = bank.register_deposit(cmd.principal_value_in_mlc)?;
    let reserve_in_currency = bank.reserve_ratio_bps.apply_to(cmd.principal.amount)?;
    let reserve_money = Money::new(reserve_in_currency, cmd.principal.currency_code.clone());
    let operational_money = cmd.principal.try_sub(&reserve_money)?;

    let deposit = Deposit::new(cmd.bank_id,
                               cmd.depositor_id,
                               cmd.principal.clone(),
                               cmd.apr,
                               cmd.kind,
                               cmd.capitalize_interest)?;

    depositor_w.withdraw(&cmd.principal)?;
    if operational_money.is_positive()
    {
      bank_op_w.deposit(&operational_money)?;
    }
    if reserve_money.is_positive()
    {
      bank_res_w.deposit(&reserve_money)?;
    }

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Transfer,
                                                       cmd.depositor_id,
                                                       cmd.bank_id,
                                                       AssetLot::money(cmd.principal)?,
                                                       None,
                                                       Some(deposit.id.0),
                                                       Some("Deposit opened".into()))?;

    tx.save_bank_profile(&bank).await?;
    tx.save_deposit(&deposit).await?;
    tx.save_wallet(&depositor_w).await?;
    tx.save_wallet(&bank_op_w).await?;
    tx.save_wallet(&bank_res_w).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.commit().await?;

    Ok(deposit)
  }

  /// Закрыть депозит и вернуть тело + накопленные проценты (за вычетом возможного штрафа за досрочность).
  pub async fn close_deposit(&self,
                             deposit_id: DepositId,
                             actor_id: AccountId,
                             depositor_wallet_id: WalletId,
                             bank_operational_wallet_id: WalletId,
                             bank_reserve_wallet_id: WalletId,
                             principal_value_in_mlc: Decimal)
                             -> Result<DepositPayout, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut deposit = tx.get_deposit(deposit_id)
                        .await?
                        .ok_or(AppError::NotFound("deposit"))?;
    if deposit.depositor_id != actor_id
    {
      return Err(AppError::Unauthorized("only depositor can close deposit"));
    }

    let mut bank = tx.get_bank_profile(deposit.bank_id)
                     .await?
                     .ok_or(AppError::NotFound("bank profile"))?;

    let mut wallets = lock_wallets_sorted(&mut tx,
                                          &[depositor_wallet_id,
                                            bank_operational_wallet_id,
                                            bank_reserve_wallet_id]).await?;
    let mut depositor_w = wallets.remove(&depositor_wallet_id)
                                 .ok_or(AppError::NotFound("depositor wallet"))?;
    let mut bank_op_w = wallets.remove(&bank_operational_wallet_id)
                               .ok_or(AppError::NotFound("bank operational wallet"))?;
    let mut bank_res_w = wallets.remove(&bank_reserve_wallet_id)
                                .ok_or(AppError::NotFound("bank reserve wallet"))?;

    let payout = deposit.close(now)?;
    let _released_mlc = bank.release_deposit(principal_value_in_mlc)?;

    // Банк сначала использует освобождённую часть резерва, остаток добирает с операционного счёта
    let from_reserve_amt = bank_res_w.available.amount.min(payout.total.amount);
    let from_reserve = Money::new(from_reserve_amt, payout.total.currency_code.clone());
    let from_op = payout.total.try_sub(&from_reserve)?;

    if from_reserve.is_positive()
    {
      bank_res_w.withdraw(&from_reserve)?;
    }
    if from_op.is_positive()
    {
      bank_op_w.withdraw(&from_op)?;
    }
    depositor_w.deposit(&payout.total)?;

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Transfer,
                                                       deposit.bank_id,
                                                       deposit.depositor_id,
                                                       AssetLot::money(payout.total.clone())?,
                                                       None,
                                                       Some(deposit.id.0),
                                                       Some("Deposit closed".into()))?;

    tx.save_bank_profile(&bank).await?;
    tx.save_deposit(&deposit).await?;
    tx.save_wallet(&depositor_w).await?;
    tx.save_wallet(&bank_op_w).await?;
    tx.save_wallet(&bank_res_w).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.commit().await?;

    Ok(payout)
  }

  /// Выдать залоговый кредит: замораживает залог в `Hold` и переводит тело кредита заёмщику.
  pub async fn issue_secured_loan(&self, cmd: IssueSecuredLoanCommand) -> Result<Loan, AppError>
  {
    let mut tx = self.uow.begin().await?;

    let mut wallets = lock_wallets_sorted(&mut tx,
                                          &[cmd.lender_wallet_id,
                                            cmd.borrower_wallet_id,
                                            cmd.collateral_wallet_id]).await?;
    let mut lender_w = wallets.remove(&cmd.lender_wallet_id)
                              .ok_or(AppError::NotFound("lender wallet"))?;
    let mut borrower_w = wallets.remove(&cmd.borrower_wallet_id)
                                .ok_or(AppError::NotFound("borrower wallet"))?;
    let mut collateral_w_separate = wallets.remove(&cmd.collateral_wallet_id);

    if lender_w.owner_id != cmd.lender_id || borrower_w.owner_id != cmd.borrower_id
    {
      return Err(AppError::Unauthorized("wallet owner mismatch"));
    }

    let collateral_lot = AssetLot::money(cmd.collateral_amount.clone())?;
    let provisional_loan_ref = Uuid::now_v7();
    let hold = Hold::new(cmd.borrower_id,
                         collateral_lot.clone(),
                         HoldReason::LoanCollateral { loan_id: provisional_loan_ref },
                         None)?;

    let loan = Loan::new(cmd.lender_id,
                         cmd.borrower_id,
                         cmd.principal.clone(),
                         cmd.apr,
                         cmd.term_game_months,
                         cmd.max_missed_payments,
                         LoanSecurityKind::Secured(CollateralInfo { hold_id: hold.id,
                                                                    lot: collateral_lot,
                                                                    liquidation_ltv_bps:
                                                                      cmd.liquidation_ltv_bps,
                                                                    margin_call_issued_at:
                                                                      None }))?;

    // Замораживаем залог (может лежать на том же или на отдельном кошельке заёмщика)
    if let Some(ref mut col_w) = collateral_w_separate
    {
      if col_w.owner_id != cmd.borrower_id
      {
        return Err(AppError::Unauthorized("collateral wallet does not belong to borrower"));
      }
      col_w.hold(&cmd.collateral_amount)?;
    }
    else
    {
      borrower_w.hold(&cmd.collateral_amount)?;
    }

    lender_w.withdraw(&cmd.principal)?;
    borrower_w.deposit(&cmd.principal)?;

    let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::LoanDisbursement,
                                                       cmd.lender_id,
                                                       cmd.borrower_id,
                                                       AssetLot::money(cmd.principal)?,
                                                       None,
                                                       Some(loan.id.0),
                                                       Some("Secured loan disbursement".into()))?;

    tx.save_hold(&hold).await?;
    tx.save_loan(&loan).await?;
    tx.save_wallet(&lender_w).await?;
    tx.save_wallet(&borrower_w).await?;
    if let Some(col_w) = collateral_w_separate
    {
      tx.save_wallet(&col_w).await?;
    }
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.commit().await?;

    Ok(loan)
  }

  /// Погасить часть или весь кредит; при полном погашении освобождает залог и повышает `CreditScore`.
  pub async fn repay_loan(&self,
                          loan_id: LoanId,
                          payer_id: AccountId,
                          payer_wallet_id: WalletId,
                          lender_wallet_id: WalletId,
                          collateral_wallet_id: Option<WalletId>,
                          payment: Money)
                          -> Result<Money, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut loan = tx.get_loan(loan_id)
                     .await?
                     .ok_or(AppError::NotFound("loan"))?;

    // Строгая глобальная иерархия блокировок: loans -> holds -> wallets (id ASC)
    let mut collateral_hold = match &loan.security
    {
      LoanSecurityKind::Secured(collateral) => tx.get_hold(collateral.hold_id).await?,
      LoanSecurityKind::Unsecured { .. } => None,
    };

    let mut wallet_ids = vec![payer_wallet_id, lender_wallet_id];
    if let Some(col_wid) = collateral_wallet_id
    {
      wallet_ids.push(col_wid);
    }
    let mut wallets = lock_wallets_sorted(&mut tx, &wallet_ids).await?;
    let mut payer_w = wallets.remove(&payer_wallet_id)
                             .ok_or(AppError::NotFound("payer wallet"))?;
    let mut lender_w = wallets.remove(&lender_wallet_id)
                              .ok_or(AppError::NotFound("lender wallet"))?;
    let mut collateral_w_separate = collateral_wallet_id.and_then(|id| wallets.remove(&id));

    if payer_w.owner_id != payer_id
    {
      return Err(AppError::Unauthorized("payer does not own wallet"));
    }

    let change = loan.apply_repayment(&payment, now)?;
    let actual_paid = payment.try_sub(&change)?;

    if actual_paid.is_positive()
    {
      payer_w.withdraw(&actual_paid)?;
      lender_w.deposit(&actual_paid)?;

      let ledger_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::LoanRepayment,
                                                         payer_id,
                                                         loan.lender_id,
                                                         AssetLot::money(actual_paid)?,
                                                         None,
                                                         Some(loan.id.0),
                                                         Some("Loan repayment".into()))?;
      tx.append_ledger_tx(&ledger_tx).await?;
    }

    // Если кредит полностью погашен — освобождаем залог и поднимаем CreditScore
    if matches!(loan.status,
                membank_domain::entity::finance::loan::LoanStatus::Repaid { .. })
    {
      if let Some(ref mut hold) = collateral_hold
      {
        let col_money = extract_currency_money(&hold.lot)?;
        hold.release(now)?;
        if let Some(ref mut col_w) = collateral_w_separate
        {
          col_w.release_hold(&col_money)?;
        }
        else if collateral_wallet_id == Some(payer_w.id)
        {
          payer_w.release_hold(&col_money)?;
        }
        tx.save_hold(hold).await?;
      }

      let mut score = tx.get_credit_score(loan.borrower_id)
                        .await?
                        .unwrap_or_else(CreditScore::initial);
      score.record_on_time_repayment();
      tx.save_credit_score(loan.borrower_id, score).await?;
    }

    tx.save_loan(&loan).await?;
    tx.save_wallet(&payer_w).await?;
    tx.save_wallet(&lender_w).await?;
    if let Some(col_w) = collateral_w_separate
    {
      tx.save_wallet(&col_w).await?;
    }
    tx.commit().await?;

    Ok(change)
  }

  /// Автоматическая ликвидация залогового кредита при превышении LTV или просрочек (`membank-worker`).
  pub async fn liquidate_secured_loan(&self,
                                      cmd: LiquidateLoanCommand)
                                      -> Result<LedgerTransactionId, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut loan = tx.get_loan(cmd.loan_id)
                     .await?
                     .ok_or(AppError::NotFound("loan"))?;

    if !loan.should_liquidate(cmd.debt_in_mlc, cmd.collateral_value_in_mlc)?
    {
      return Err(AppError::Validation("loan does not meet liquidation threshold"));
    }

    let hold_id = loan.liquidate(now)?;
    let mut hold = tx.get_hold(hold_id)
                     .await?
                     .ok_or(AppError::NotFound("collateral hold"))?;
    let collateral_money = extract_currency_money(&hold.lot)?;

    let mut wallets = lock_wallets_sorted(&mut tx,
                                          &[cmd.borrower_collateral_wallet_id,
                                            cmd.lender_receive_wallet_id]).await?;
    let mut borrower_col_w = wallets.remove(&cmd.borrower_collateral_wallet_id)
                                    .ok_or(AppError::NotFound("borrower collateral wallet"))?;
    let mut lender_w = wallets.remove(&cmd.lender_receive_wallet_id)
                              .ok_or(AppError::NotFound("lender receive wallet"))?;

    hold.capture(loan.lender_id, now)?;
    borrower_col_w.capture_hold(&collateral_money)?;
    lender_w.deposit(&collateral_money)?;

    let mut score = tx.get_credit_score(loan.borrower_id)
                      .await?
                      .unwrap_or_else(CreditScore::initial);
    score.record_default();

    let ledger_tx =
      LedgerTransaction::simple_transfer(LedgerTransactionKind::Liquidation,
                                         loan.borrower_id,
                                         loan.lender_id,
                                         hold.lot.clone(),
                                         None,
                                         Some(loan.id.0),
                                         Some("Secured loan collateral liquidation".into()))?;

    tx.save_hold(&hold).await?;
    tx.save_loan(&loan).await?;
    tx.save_credit_score(loan.borrower_id, score).await?;
    tx.save_wallet(&borrower_col_w).await?;
    tx.save_wallet(&lender_w).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::LoanLiquidated { loan_id: loan.id,
                                                                               borrower_id:
                                                                                 loan.borrower_id,
                                                                               lender_id:
                                                                                 loan.lender_id,
                                                                               seized_hold_id:
                                                                                 hold_id },
                                             None))
      .await?;

    tx.commit().await?;
    Ok(ledger_tx.id)
  }

  /// Атомарно выплатить дивиденды всем держателям акций `EquityShare` из реального баланса компании
  /// (с опциональным удержанием `DividendTax` в казну государства регистрации).
  pub async fn distribute_dividends(&self,
                                    cmd: DistributeDividendsCommand)
                                    -> Result<DividendDistributionReceipt, AppError>
  {
    let mut tx = self.uow.begin().await?;

    let share = tx.get_equity_share(cmd.security_id)
                  .await?
                  .ok_or(AppError::NotFound("equity share"))?;
    if share.issuer_org_id != cmd.actor_id
    {
      return Err(AppError::Unauthorized("only issuer organization can distribute dividends"));
    }

    let (total_gross, payouts) = share.calculate_dividend_payouts(&cmd.dividend_per_share)?;

    let tax_policy = match cmd.tax_jurisdiction_id
    {
      Some(jid) => tx.get_tax_policy(jid).await?,
      None => None,
    };

    let mut wallet_ids = vec![cmd.company_wallet_id];
    for (holder, _) in &payouts
    {
      let wid = cmd.shareholder_wallets
                   .get(holder)
                   .copied()
                   .ok_or(AppError::NotFound("shareholder wallet mapping"))?;
      wallet_ids.push(wid);
    }
    if let Some(treasury_wid) = cmd.treasury_wallet_id
    {
      wallet_ids.push(treasury_wid);
    }

    let mut wallets = lock_wallets_sorted(&mut tx, &wallet_ids).await?;
    let mut company_w = wallets.remove(&cmd.company_wallet_id)
                               .ok_or(AppError::NotFound("company wallet"))?;
    if company_w.owner_id != share.issuer_org_id
    {
      return Err(AppError::Unauthorized("company wallet mismatch"));
    }

    company_w.withdraw(&total_gross)?;

    let mut entries =
      vec![LedgerEntry::debit(share.issuer_org_id, AssetLot::money(total_gross.clone())?)];
    let mut total_tax = Money::zero(total_gross.currency_code.clone());
    let mut total_net = Money::zero(total_gross.currency_code.clone());
    let mut treasury_w = cmd.treasury_wallet_id.and_then(|id| wallets.remove(&id));

    for (holder, gross_payout) in &payouts
    {
      let holder_wid = cmd.shareholder_wallets[holder];
      let holder_w = wallets.get_mut(&holder_wid)
                            .ok_or(AppError::NotFound("shareholder wallet"))?;

      let (net, tax) = match (&tax_policy, &mut treasury_w)
      {
        (Some(policy), Some(tw)) =>
        {
          let bd = policy.calculate_dividend_tax(gross_payout)?;
          if bd.tax.is_positive()
          {
            tw.deposit(&bd.tax)?;
            total_tax = total_tax.try_add(&bd.tax)?;
            entries.push(LedgerEntry::credit(tw.owner_id, AssetLot::money(bd.tax.clone())?));
          }
          (bd.net, bd.tax)
        }
        _ => (gross_payout.clone(), Money::zero(gross_payout.currency_code.clone())),
      };

      let _ = tax;
      holder_w.deposit(&net)?;
      total_net = total_net.try_add(&net)?;
      entries.push(LedgerEntry::credit(*holder, AssetLot::money(net)?));
    }

    let ledger_tx = LedgerTransaction::new(LedgerTransactionKind::Dividend,
                                           entries,
                                           None,
                                           Some(share.id.0),
                                           Some("Equity dividend distribution".into()))?;

    tx.save_wallet(&company_w).await?;
    if let Some(tw) = treasury_w
    {
      tx.save_wallet(&tw).await?;
    }
    for w in wallets.values()
    {
      tx.save_wallet(w).await?;
    }
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::DividendsDistributed { security_id:
                                                                                       share.id,
                                                                                     issuer_org_id:
                                                                                       share.issuer_org_id,
                                                                                     total_gross:
                                                                                       total_gross
                                                                                         .clone(),
                                                                                     shareholders_count:
                                                                                       payouts.len() },
                                             None))
      .await?;

    tx.commit().await?;

    Ok(DividendDistributionReceipt { ledger_tx_id: ledger_tx.id,
                                     total_gross,
                                     total_tax,
                                     total_net,
                                     shareholders_paid: payouts.len() })
  }
}
