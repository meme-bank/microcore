use std::{
  collections::BTreeMap,
  str::FromStr,
};

use chrono::{
  Duration,
  Utc,
};
use membank_domain::{
  entity::{
    economic::hold::HoldId,
    exchange::order_book::MarketPair,
    finance::{
      bank::{
        BankError,
        BankProfile,
      },
      deposit::{
        Deposit,
        DepositError,
        DepositKind,
      },
      loan::{
        CollateralInfo,
        CreditScore,
        Loan,
        LoanSecurityKind,
        LoanStatus,
      },
      security::{
        Bond,
        EquityShare,
      },
    },
    macro_econ::{
      analytics::{
        AccountNetWorthSnapshot,
        CandleInterval,
        MarketCandle,
      },
      demographics::{
        StateDemographics,
        UpkeepRequirement,
      },
      snapshot::{
        MacroScope,
        MacroSnapshot,
      },
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      AssetLot,
      BlueprintId,
      Exchangeable,
    },
    currency_code::CurrencyCode,
    money::Money,
    rate::{
      AnnualPercentageRate,
      BasisPoints,
    },
  },
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn dec(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

#[test]
fn bank_mandatory_reserves_and_deposit_interest_ticks_work_accurately()
{
  let bank_org = AccountId::new(100);
  let regulator = AccountId::new(1);
  let depositor = AccountId::new(200);
  let mlc = CurrencyCode::leuro();
  let now = Utc::now();

  let mut bank = BankProfile::new(bank_org,
                                  regulator,
                                  dec("5000"),
                                  BasisPoints::new(2000).unwrap(), // 20% reserve ratio
                                  Some(dec("1000"))).unwrap();

  let frozen_reserve = bank.register_deposit(dec("1000")).unwrap();
  assert_eq!(frozen_reserve, dec("200"));
  assert_eq!(bank.max_lendable_from_deposits(), dec("800"));
  assert_eq!(bank.capital_adequacy_ratio(), Some(dec("5")));

  // Term deposit: 1000 MLC at 12% APR (= 1% per game month), 6 months, 50% early penalty on interest
  let mut deposit = Deposit::new(bank_org,
                                 depositor,
                                 Money::new(dec("1000"), mlc),
                                 AnnualPercentageRate::from_percent(dec("12")).unwrap(),
                                 DepositKind::Term { term_game_months: 6,
                                                     early_withdrawal_penalty_bps:
                                                       BasisPoints::new(5000).unwrap() },
                                 false).unwrap();

  let month1 = deposit.accrue_monthly_interest(1).unwrap();
  assert_eq!(month1.amount, dec("10"));

  // Idempotency guard blocks double accrual for the same game month
  assert_eq!(deposit.accrue_monthly_interest(1),
             Err(DepositError::DuplicateMonthlyTick(1)));

  let month2 = deposit.accrue_monthly_interest(2).unwrap();
  assert_eq!(month2.amount, dec("10"));

  // Early withdrawal after 2 days (before 6-day maturity): 50% penalty on 20 MLC interest -> 10 MLC
  let payout = deposit.close(now + Duration::days(2)).unwrap();
  assert_eq!(payout.principal.amount, dec("1000"));
  assert_eq!(payout.early_penalty.amount, dec("10"));
  assert_eq!(payout.interest.amount, dec("10"));
  assert_eq!(payout.total.amount, dec("1010"));

  // Insolvent bank cannot accept new deposits
  bank.declare_insolvency(now);
  assert_eq!(bank.register_deposit(dec("100")),
             Err(BankError::NotActive(bank_org)));
}

#[test]
fn secured_loan_ltv_liquidation_and_unsecured_garnishment_and_credit_score()
{
  let lender = AccountId::new(100);
  let borrower = AccountId::new(200);
  let mlc = CurrencyCode::leuro();
  let now = Utc::now();

  // Secured loan: 1000 MLC principal at 12% APR, collateral hold with 85% liquidation LTV
  let collateral_hold = HoldId(Uuid::now_v7());
  let collateral_lot = AssetLot::money(Money::new(dec("1500"), mlc.clone())).unwrap();
  let mut secured = Loan::new(lender,
                              borrower,
                              Money::new(dec("1000"), mlc.clone()),
                              AnnualPercentageRate::from_percent(dec("12")).unwrap(),
                              12,
                              3,
                              LoanSecurityKind::Secured(CollateralInfo { hold_id: collateral_hold,
                                                                         lot: collateral_lot,
                                                                         liquidation_ltv_bps:
                                                                           BasisPoints::new(8500)
                                                                             .unwrap(),
                                                                         margin_call_issued_at:
                                                                           None })).unwrap();

  // Month 1 accrual: +10 MLC interest -> debt = 1010 MLC
  secured.accrue_monthly_tick(1, false).unwrap();
  assert_eq!(secured.total_debt().unwrap().amount, dec("1010"));

  // Collateral worth 1400 -> LTV = 1010/1400 = 72.14% < 85% -> safe
  assert!(!secured.should_liquidate(dec("1010"), dec("1400")).unwrap());

  // Collateral drops to 1150 -> LTV = 1010/1150 = 87.82% >= 85% -> liquidate!
  assert!(secured.should_liquidate(dec("1010"), dec("1150")).unwrap());
  let seized_hold = secured.liquidate(now).unwrap();
  assert_eq!(seized_hold, collateral_hold);
  assert!(matches!(secured.status, LoanStatus::Liquidated { .. }));

  // Unsecured loan with 50% garnishment on default
  let mut unsecured = Loan::new(lender,
                                borrower,
                                Money::new(dec("200"), mlc.clone()),
                                AnnualPercentageRate::from_percent(dec("24")).unwrap(),
                                6,
                                2,
                                LoanSecurityKind::Unsecured { guarantor_id: None,
                                                              garnishment_bps:
                                                                BasisPoints::new(5000).unwrap() })
    .unwrap();

  unsecured.accrue_monthly_tick(1, false).unwrap(); // +4 MLC -> debt = 204
  unsecured.declare_default(now).unwrap();

  // Incoming transfer 100 MLC -> 50% garnished = 50 MLC
  let garnish1 = unsecured.calculate_garnishment(&Money::new(dec("100"), mlc.clone()))
                          .unwrap();
  assert_eq!(garnish1.amount, dec("50"));

  // Apply full repayment with overpayment returns exact change
  let change = unsecured.apply_repayment(&Money::new(dec("250"), mlc), now)
                        .unwrap();
  assert_eq!(change.amount, dec("46"));
  assert!(matches!(unsecured.status, LoanStatus::Repaid { .. }));

  // CreditScore transitions
  let mut score = CreditScore::initial();
  assert_eq!(score.value(), 600);
  score.record_on_time_repayment();
  assert_eq!(score.value(), 615);
  score.record_default();
  assert_eq!(score.value(), 465);
}

#[test]
fn equity_shares_dividends_buyback_and_bonds_coupons()
{
  let org = AccountId::new(300);
  let founder = AccountId::new(1);
  let investor = AccountId::new(2);
  let mlc = CurrencyCode::leuro();

  let mut initial = BTreeMap::new();
  initial.insert(founder, 800);
  initial.insert(investor, 200);

  let mut stock = EquityShare::new_ipo(org, "gazmem".into(), "ГазМем АО".into(), true, initial).unwrap();
  assert_eq!(stock.ticker, "GAZMEM");
  assert!(stock.is_fungible());
  assert!(!stock.is_divisible());
  assert_eq!(stock.ownership_bps(founder), 8000);
  assert_eq!(stock.ownership_bps(investor), 2000);

  // Dividends: 1.5 MLC per share -> founder 1200, investor 300, total 1500
  let (total_div, payouts) = stock.calculate_dividend_payouts(&Money::new(dec("1.5"), mlc.clone()))
                                  .unwrap();
  assert_eq!(total_div.amount, dec("1500.0"));
  assert_eq!(payouts.len(), 2);

  // Buyback & burn 200 shares from founder -> total_shares 1000 -> 800, investor stake rises to 25%
  stock.buyback_and_burn(founder, 200).unwrap();
  assert_eq!(stock.total_shares, 800);
  assert_eq!(stock.ownership_bps(investor), 2500);

  // Government bond: face value 100 MLC, 12% APR, quarterly coupon (every 3 game months) = 3 MLC/bond
  let bond = Bond::new(AccountId::new(10),
                       "OFZ01".into(),
                       "Гособлигация 2027".into(),
                       Money::new(dec("100"), mlc),
                       AnnualPercentageRate::from_percent(dec("12")).unwrap(),
                       3,
                       12,
                       500).unwrap();
  assert_eq!(bond.coupon_per_bond().unwrap().amount, dec("3"));
  assert_eq!(bond.total_redemption_value().unwrap().amount, dec("50000"));
}

#[test]
fn macro_snapshot_gini_candles_net_worth_and_demographics()
{
  let now = Utc::now();

  // Gini: equal wealth -> 0.0; concentrated wealth -> high
  assert_eq!(MacroSnapshot::calculate_gini(&[dec("100"), dec("100"), dec("100")]),
             dec("0"));
  let unequal = MacroSnapshot::calculate_gini(&[dec("0"), dec("0"), dec("0"), dec("1000")]);
  assert_eq!(unequal, dec("0.75"));

  assert_eq!(MacroSnapshot::calculate_money_velocity(dec("5000"), dec("2500")),
             dec("2"));

  let snap = MacroSnapshot { game_month_id: 12,
                             scope: MacroScope::World,
                             gdp_mlc: dec("5000"),
                             cpi_index: dec("104.5"),
                             inflation_yoy_ratio: dec("0.045"),
                             m0_mlc: dec("1500"),
                             m1_mlc: dec("2500"),
                             m2_mlc: dec("4000"),
                             money_velocity: dec("2"),
                             exports_mlc: dec("800"),
                             imports_mlc: dec("650"),
                             gini_coefficient: unequal,
                             recorded_at: now };
  assert_eq!(snap.trade_balance_mlc(), dec("150"));

  // MarketCandle updates OHLCV + fundamental_rate
  let pair = MarketPair::new(AssetId::Currency(CurrencyCode::try_from("KEK").unwrap()),
                             AssetId::Currency(CurrencyCode::leuro())).unwrap();
  let mut candle = MarketCandle::new(pair,
                                     CandleInterval::Day1,
                                     now,
                                     dec("1.20"),
                                     dec("100"),
                                     dec("120"),
                                     Some(dec("1.00")));
  candle.apply_tick(dec("1.50"), dec("50"), dec("75"), Some(dec("1.05")));
  candle.apply_tick(dec("1.10"), dec("20"), dec("22"), None);
  assert_eq!(candle.open, dec("1.20"));
  assert_eq!(candle.high, dec("1.50"));
  assert_eq!(candle.low, dec("1.10"));
  assert_eq!(candle.close, dec("1.10"));
  assert_eq!(candle.volume_base, dec("170"));
  assert_eq!(candle.fundamental_rate, Some(dec("1.05")));

  // Net worth = assets - debts
  let nw = AccountNetWorthSnapshot { account_id: AccountId::new(1),
                                     game_month_id: 12,
                                     wallets_mlc: dec("500"),
                                     deposits_mlc: dec("1000"),
                                     securities_mlc: dec("750"),
                                     inventory_mlc: dec("250"),
                                     debts_mlc: dec("400"),
                                     recorded_at: now };
  assert_eq!(nw.net_worth_mlc(), dec("2100"));

  // Demographics upkeep & quota scaling (without NPC money printing)
  let food_bp = BlueprintId(Uuid::now_v7());
  let mut demo = StateDemographics::new(AccountId::new(10),
                                        10_000,
                                        dec("50"),
                                        vec![UpkeepRequirement { blueprint_id: food_bp,
                                                                 units_per_thousand_pop: dec("12") }])
    .unwrap();
  assert_eq!(demo.required_yearly_upkeep(), vec![(food_bp, dec("120"))]);
  assert_eq!(demo.extraction_quota_multiplier(), dec("1"));

  demo.apply_yearly_upkeep_result(dec("0.95")).unwrap();
  assert_eq!(demo.wellbeing, dec("55"));
  assert_eq!(demo.population, 10_200);
  assert!(demo.extraction_quota_multiplier() > dec("1"));
}
