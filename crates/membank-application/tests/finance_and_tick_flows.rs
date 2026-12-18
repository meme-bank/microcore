mod common;

use std::collections::BTreeMap;

use chrono::{
  Duration,
  Utc,
};
use common::{
  InMemoryUnitOfWork,
  ManualClock,
  block_on,
  dec,
};
use membank_application::{
  events::OutboxEventKind,
  service::{
    finance_service::{
      DistributeDividendsCommand,
      FinanceService,
      IssueSecuredLoanCommand,
      LiquidateLoanCommand,
      OpenDepositCommand,
    },
    tick_service::{
      DepositTickOutcome,
      SubscriptionTickOutcome,
      TickService,
    },
    trade_service::TradeService,
  },
};
use membank_domain::{
  entity::{
    core::photo::PhotoId,
    economic::{
      tax::{
        TaxPolicy,
        TaxRates,
      },
      wallet::{
        Wallet,
        WalletKind,
      },
    },
    finance::{
      bank::{
        BankProfile,
        BankStatus,
      },
      deposit::DepositKind,
      loan::LoanStatus,
      security::EquityShare,
    },
    macro_econ::demographics::StateDemographics,
    trading::{
      blueprint_item::BlueprintItem,
      resource_node::ResourceNode,
      service_contract::ServiceContract,
      subscription::Subscription,
    },
  },
  value::{
    account_id::AccountId,
    asset::AssetLot,
    currency_code::CurrencyCode,
    money::Money,
    quantity::QuantityType,
    rate::{
      AnnualPercentageRate,
      BasisPoints,
    },
  },
};
use uuid::Uuid;

#[test]
fn bank_deposit_reserves_monthly_interest_and_insolvency_without_printing_money()
{
  let uow = InMemoryUnitOfWork::default();
  let now = Utc::now();
  let clock = ManualClock::new(now);
  let mlc = CurrencyCode::leuro();

  let regulator = AccountId::new(1);
  let bank_id = AccountId::new(100);
  let depositor = AccountId::new(200);

  let bank_profile = BankProfile::new(bank_id,
                                      regulator,
                                      dec("5000"),
                                      BasisPoints::new(2000).unwrap(), // 20% mandatory reserve
                                      Some(dec("1000"))).unwrap();

  let depositor_w = Wallet::new(depositor,
                                Money::new(dec("1000"), mlc.clone()),
                                "Вкладчик".into(),
                                None).unwrap();
  let bank_op_w = Wallet::new(bank_id,
                              Money::new(dec("15"), mlc.clone()),
                              "Оперсчёт банка".into(),
                              None).unwrap();
  let bank_res_w = Wallet::new_with_kind(bank_id,
                                         Money::zero(mlc.clone()),
                                         WalletKind::BankMandatoryReserve,
                                         false,
                                         "Обяз. резерв".into(),
                                         None).unwrap();

  uow.with_store(|s| {
       s.banks.insert(bank_id, bank_profile);
       s.wallets.insert(depositor_w.id, depositor_w.clone());
       s.wallets.insert(bank_op_w.id, bank_op_w.clone());
       s.wallets.insert(bank_res_w.id, bank_res_w.clone());
     });

  let fin = FinanceService::new(uow.clone(), clock.clone());
  let tick = TickService::new(uow.clone(), clock);

  // Открытие вклада 1000 MLC под 12% годовых (= 10 MLC/игровой месяц):
  // 200 MLC идут в обязательный резерв, 800 MLC на операционный счёт банка
  let deposit = block_on(fin.open_deposit(OpenDepositCommand { bank_id,
                                                               depositor_id: depositor,
                                                               depositor_wallet_id: depositor_w.id,
                                                               bank_operational_wallet_id:
                                                                 bank_op_w.id,
                                                               bank_reserve_wallet_id: bank_res_w.id,
                                                               principal: Money::new(dec("1000"),
                                                                                     mlc),
                                                               principal_value_in_mlc: dec("1000"),
                                                               apr: AnnualPercentageRate::from_percent(dec("12"))
                                                                 .unwrap(),
                                                               kind: DepositKind::Demand,
                                                               capitalize_interest: false }))
    .unwrap();

  uow.with_store(|s| {
       assert_eq!(s.wallets[&bank_res_w.id].available.amount, dec("200"));
       assert_eq!(s.wallets[&bank_op_w.id].available.amount, dec("815"));
     });

  // Месяц 1: банк платит 10 MLC со своего реального счёта
  let out1 = block_on(tick.process_deposit_monthly_tick(deposit.id,
                                                        1,
                                                        bank_op_w.id,
                                                        depositor_w.id)).unwrap();
  assert_eq!(out1,
             DepositTickOutcome::InterestPaid(Money::new(dec("10"), CurrencyCode::leuro())));

  // Допустим, банк раздал/потерял всю операционную ликвидность (осталось 5 MLC < 10 MLC процентов)
  uow.with_store(|s| {
       s.wallets.get_mut(&bank_op_w.id).unwrap().available.amount = dec("5");
     });

  // Месяц 2: денег не хватает -> НЕ печатает из воздуха, объявляет банкротство банка!
  let out2 = block_on(tick.process_deposit_monthly_tick(deposit.id,
                                                        2,
                                                        bank_op_w.id,
                                                        depositor_w.id)).unwrap();
  assert_eq!(out2, DepositTickOutcome::BankInsolvent);

  uow.with_store(|s| {
       assert!(matches!(s.banks[&bank_id].status, BankStatus::Insolvent { .. }));
       assert!(matches!(s.outbox.last().unwrap().kind,
                        OutboxEventKind::BankInsolvencyDeclared { .. }));
     });
}

#[test]
fn secured_loan_liquidation_and_dividends_with_tax_work_atomically()
{
  let uow = InMemoryUnitOfWork::default();
  let clock = ManualClock::new(Utc::now());
  let mlc = CurrencyCode::leuro();

  let lender = AccountId::new(10);
  let borrower = AccountId::new(20);
  let state = AccountId::new(100);
  let corp = AccountId::new(300);

  let lender_w = Wallet::new(lender,
                             Money::new(dec("2000"), mlc.clone()),
                             "Банк".into(),
                             None).unwrap();
  let borrower_w = Wallet::new(borrower,
                               Money::new(dec("1500"), mlc.clone()),
                               "Заёмщик".into(),
                               None).unwrap();
  let corp_w = Wallet::new(corp,
                           Money::new(dec("2000"), mlc.clone()),
                           "Корпорация".into(),
                           None).unwrap();
  let treasury_w = Wallet::new(state, Money::zero(mlc.clone()), "Казна".into(), None).unwrap();

  let policy = TaxPolicy::new(state,
                              state,
                              TaxRates { dividend_tax: BasisPoints::new(1000).unwrap(), // 10%
                                         ..Default::default() },
                              BasisPoints::new(5000).unwrap()).unwrap();

  let mut holders = BTreeMap::new();
  holders.insert(lender, 800);
  holders.insert(borrower, 200);
  let share = EquityShare::new_ipo(corp, "GAZMEM".into(), "ГазМем".into(), true, holders).unwrap();

  uow.with_store(|s| {
       s.wallets.insert(lender_w.id, lender_w.clone());
       s.wallets.insert(borrower_w.id, borrower_w.clone());
       s.wallets.insert(corp_w.id, corp_w.clone());
       s.wallets.insert(treasury_w.id, treasury_w.clone());
       s.tax_policies.insert(state, policy);
       s.equity_shares.insert(share.id, share.clone());
     });

  let fin = FinanceService::new(uow.clone(), clock);

  // 1. Выдача залогового кредита (залог 1500 MLC, кредит 1000 MLC, порог LTV 85%)
  let loan = block_on(fin.issue_secured_loan(IssueSecuredLoanCommand {
                           lender_id: lender,
                           borrower_id: borrower,
                           lender_wallet_id: lender_w.id,
                           borrower_wallet_id: borrower_w.id,
                           collateral_wallet_id: borrower_w.id,
                           principal: Money::new(dec("1000"), mlc.clone()),
                           collateral_amount: Money::new(dec("1500"), mlc.clone()),
                           apr: AnnualPercentageRate::from_percent(dec("12")).unwrap(),
                           term_game_months: 12,
                           max_missed_payments: 3,
                           liquidation_ltv_bps: BasisPoints::new(8500).unwrap(),
                         })).unwrap();

  // Падение оценки залога до 1100 MLC -> LTV = 90.9% >= 85% -> автоликвидация
  block_on(fin.liquidate_secured_loan(LiquidateLoanCommand { loan_id: loan.id,
                                                             debt_in_mlc: dec("1000"),
                                                             collateral_value_in_mlc: dec("1100"),
                                                             borrower_collateral_wallet_id:
                                                               borrower_w.id,
                                                             lender_receive_wallet_id:
                                                               lender_w.id })).unwrap();

  uow.with_store(|s| {
       assert!(matches!(s.loans[&loan.id].status, LoanStatus::Liquidated { .. }));
       assert_eq!(s.wallets[&borrower_w.id].held.amount, dec("0"));
       assert_eq!(s.wallets[&lender_w.id].available.amount, dec("2500")); // 2000 - 1000 + 1500
       assert_eq!(s.credit_scores[&borrower].value(), 450); // 600 - 150
     });

  // 2. Выплата дивидендов 1.5 MLC на акцию (1500 MLC gross -> 150 MLC налог + 1350 MLC акционерам)
  let mut sh_wallets = BTreeMap::new();
  sh_wallets.insert(lender, lender_w.id);
  sh_wallets.insert(borrower, borrower_w.id);

  let div = block_on(fin.distribute_dividends(DistributeDividendsCommand {
                          security_id: share.id,
                          actor_id: corp,
                          company_wallet_id: corp_w.id,
                          dividend_per_share: Money::new(dec("1.5"), mlc),
                          shareholder_wallets: sh_wallets,
                          tax_jurisdiction_id: Some(state),
                          treasury_wallet_id: Some(treasury_w.id),
                        })).unwrap();

  assert_eq!(div.total_gross.amount, dec("1500.0"));
  assert_eq!(div.total_tax.amount, dec("150.0"));
  assert_eq!(div.total_net.amount, dec("1350.0"));

  uow.with_store(|s| {
       assert_eq!(s.wallets[&treasury_w.id].available.amount, dec("150.0"));
       assert_eq!(s.wallets[&corp_w.id].available.amount, dec("500.0"));
       assert!(matches!(s.outbox.last().unwrap().kind,
                        OutboxEventKind::DividendsDistributed { shareholders_count: 2,
                                                                .. }));
     });
}

#[test]
fn resource_extraction_demographics_reset_service_dispute_and_subscription_ticks()
{
  let uow = InMemoryUnitOfWork::default();
  let now = Utc::now();
  let clock = ManualClock::new(now);
  let mlc = CurrencyCode::leuro();

  let state = AccountId::new(1);
  let miner = AccountId::new(2);
  let contractor = AccountId::new(3);
  let arbiter = AccountId::new(4);

  let ore_bp = BlueprintItem::new("Руда".into(),
                                  "Сырьё".into(),
                                  PhotoId(Uuid::now_v7()),
                                  QuantityType::Weight(dec("1")));
  let mut node = ResourceNode::new(state, ore_bp.id, "Шахта".into(), dec("1000"), None, 0).unwrap();
  node.grant_license(miner, dec("500"), BasisPoints::new(1500).unwrap(), None)
      .unwrap();

  let demo = StateDemographics::new(state, 15_000, dec("70"), vec![]).unwrap(); // 1.5 * 1.2 = 1.8x

  let miner_w = Wallet::new(miner,
                            Money::new(dec("520"), mlc.clone()),
                            "Шахтёр".into(),
                            None).unwrap();
  let contractor_w = Wallet::new(contractor,
                                 Money::zero(mlc.clone()),
                                 "Подрядчик".into(),
                                 None).unwrap();

  let contract =
    ServiceContract::new(miner,
                         contractor,
                         Some(arbiter),
                         "Аудит".into(),
                         "Проверка шахты".into(),
                         AssetLot::money(Money::new(dec("500"), mlc.clone())).unwrap(),
                         now + Duration::days(3)).unwrap();

  let sub = Subscription::new(miner,
                              contractor,
                              Money::new(dec("30"), mlc),
                              1,
                              2,
                              Some("Подписка".into())).unwrap();

  uow.with_store(|s| {
       s.blueprints.insert(ore_bp.id, ore_bp.clone());
       s.resource_nodes.insert(node.id, node.clone());
       s.demographics.insert(state, demo);
       s.wallets.insert(miner_w.id, miner_w.clone());
       s.wallets.insert(contractor_w.id, contractor_w.clone());
       s.service_contracts.insert(contract.id, contract.clone());
       s.subscriptions.insert(sub.id, sub.clone());
     });

  let trade = TradeService::new(uow.clone(), clock.clone());
  let tick = TickService::new(uow.clone(), clock.clone());

  // 1. Добыча 200 кг руды -> 170 кг шахтёру, 30 кг рента государству
  let ext = block_on(trade.extract_resource(node.id, miner, dec("200"))).unwrap();
  assert_eq!(ext.producer_share, dec("170"));
  assert_eq!(ext.state_royalty_share, dec("30"));

  // Сброс квоты в тике 00:00 UTC с включённой демографией -> 1000 * 1.8 = 1800
  let reset_cap = block_on(tick.reset_resource_node_monthly(node.id, true)).unwrap();
  assert_eq!(reset_cap, dec("1800"));

  // 2. Контракт на услугу: эскроу 500 MLC -> спор -> арбитр делит 60% / 40%
  block_on(trade.activate_service_contract(contract.id, miner_w.id)).unwrap();
  uow.with_store(|s| {
       let c = s.service_contracts.get_mut(&contract.id).unwrap();
       c.submit_work(contractor, now + Duration::hours(1)).unwrap();
       c.open_dispute(miner, "Частично готово".into(), now + Duration::hours(2))
        .unwrap();
     });

  block_on(trade.resolve_service_dispute(contract.id,
                                         arbiter,
                                         BasisPoints::new(6000).unwrap(),
                                         miner_w.id,
                                         contractor_w.id)).unwrap();

  uow.with_store(|s| {
       // У шахтёра: 520 - 500 = 20 + возврат 200 = 220 MLC; у подрядчика: 300 MLC
       assert_eq!(s.wallets[&miner_w.id].available.amount, dec("220"));
       assert_eq!(s.wallets[&miner_w.id].held.amount, dec("0"));
       assert_eq!(s.wallets[&contractor_w.id].available.amount, dec("300"));
     });

  // 3. Подписка 30 MLC/день: списывается при наличии денег, при обнулении -> PastDue -> Paused
  clock.advance(Duration::days(1) + Duration::seconds(1));
  let s1 = block_on(tick.process_subscription_tick(sub.id, miner_w.id, contractor_w.id)).unwrap();
  assert_eq!(s1,
             SubscriptionTickOutcome::Charged(Money::new(dec("30"), CurrencyCode::leuro())));

  uow.with_store(|s| {
       s.wallets.get_mut(&miner_w.id).unwrap().available.amount = dec("0");
     });

  clock.advance(Duration::days(1));
  let s2 = block_on(tick.process_subscription_tick(sub.id, miner_w.id, contractor_w.id)).unwrap();
  assert_eq!(s2, SubscriptionTickOutcome::PastDue { failed_attempts: 1 });

  clock.advance(Duration::days(1));
  let s3 = block_on(tick.process_subscription_tick(sub.id, miner_w.id, contractor_w.id)).unwrap();
  assert_eq!(s3, SubscriptionTickOutcome::Paused);
}
