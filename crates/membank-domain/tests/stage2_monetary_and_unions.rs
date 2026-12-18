use std::{
  collections::BTreeMap,
  str::FromStr,
};

use chrono::{
  Duration,
  Utc,
};
use membank_domain::{
  entity::economic::{
    currency::{
      Currency,
      CurrencyError,
      HybridRateParams,
      MonetaryRegime,
    },
    tax::{
      TaxError,
      TaxPolicy,
      TaxRates,
    },
    union::{
      UnionEconomicProfile,
      UnionError,
      UnionTreaties,
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetId,
      BlueprintId,
      ItemInstanceId,
    },
    currency_code::CurrencyCode,
    money::Money,
    rate::BasisPoints,
  },
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn dec(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

#[test]
fn hybrid_floating_mint_dilutes_rate_and_blends_market_with_reserves()
{
  let kek = CurrencyCode::try_from("KEK").unwrap();
  let mlc_asset = AssetId::Currency(CurrencyCode::leuro());
  let state = AccountId::new(10);

  let mut curr = Currency::new(kek, "Кек-доллар".into(), dec("1.0"), state, None).unwrap();

  // Вносим 1000 MLC в резерв и выпускаем первые 1000 KEK -> R_fund = 1.0
  curr.deposit_reserve(mlc_asset.clone(), dec("1000"))
      .unwrap();
  let prices = BTreeMap::new();
  let h1 = curr.mint_with_dilution(dec("1000"), &prices, Decimal::ZERO, dec("0.1"))
               .unwrap();
  assert_eq!(h1.exchange_rate_to_leuro, dec("1.0"));
  assert_eq!(h1.fundamental_rate_to_leuro, Some(dec("1.0")));

  // Необеспеченная допэмиссия +1000 KEK (итого 2000 KEK при резерве 1000 MLC)
  // Курс и обеспечение мгновенно размываются вдвое -> 0.5 MLC
  let h2 = curr.mint_with_dilution(dec("1000"), &prices, Decimal::ZERO, dec("0.1"))
               .unwrap();
  assert_eq!(h2.exchange_rate_to_leuro, dec("0.5"));
  assert_eq!(h2.fundamental_rate_to_leuro, Some(dec("0.5")));

  // При нулевой ликвидности рынка курс равен R_fund (с учётом экономического якоря turnover)
  // reserve = 1000, turnover = 2000, alpha = 0.1 -> numerator = 1200 / 2000 = 0.6
  let params_no_market = HybridRateParams { turnover_mlc_12d: dec("2000"),
                                            trust_alpha: dec("0.1"),
                                            market_rate: None,
                                            market_liquidity_mlc: Decimal::ZERO,
                                            liquidity_anchor_l0: dec("1000"),
                                            max_market_weight: dec("0.8") };
  let h3 = curr.recalculate_exchange_rate(&prices, &params_no_market)
               .unwrap();
  assert_eq!(h3.fundamental_rate_to_leuro, Some(dec("0.6")));
  assert_eq!(h3.exchange_rate_to_leuro, dec("0.6"));

  // При L = L_0 = 1000 и w_max = 0.8 вес рынка w = 0.4
  // R_official = 0.4 * 0.85 + 0.6 * 0.60 = 0.34 + 0.36 = 0.70
  let params_with_market = HybridRateParams { market_rate: Some(dec("0.85")),
                                              market_liquidity_mlc: dec("1000"),
                                              ..params_no_market };
  let h4 = curr.recalculate_exchange_rate(&prices, &params_with_market)
               .unwrap();
  assert_eq!(h4.exchange_rate_to_leuro, dec("0.70"));

  // Нельзя положить NonFungible экземпляр в ReserveVault
  let station = AssetId::ItemInstance(ItemInstanceId(Uuid::now_v7()));
  assert_eq!(curr.deposit_reserve(station.clone(), dec("1")),
             Err(CurrencyError::NonFungibleReserveAsset(station)));
}

#[test]
fn commodity_backed_gold_standard_enforces_full_reserves_and_redemption()
{
  let gld = CurrencyCode::try_from("GLD").unwrap();
  let gold_blueprint = AssetId::Blueprint(BlueprintId(Uuid::now_v7()));
  let state = AccountId::new(20);

  // 1 GLD обеспечен 0.5 единицы золота
  let mut curr = Currency::new_with_regime(gld,
                                           "Золотой мем".into(),
                                           dec("5"),
                                           state,
                                           MonetaryRegime::CommodityBacked { backing_asset:
                                                                               gold_blueprint.clone(),
                                                                             units_per_currency:
                                                                               dec("0.5") },
                                           None).unwrap();

  // Эмиссия без золота заблокирована
  assert_eq!(curr.mint(dec("100")),
             Err(CurrencyError::InsufficientBackingReserve { asset: gold_blueprint.clone(),
                                                             required: dec("50.0"),
                                                             available: Decimal::ZERO }));

  // Кладём 50 ед. золота в ReserveVault -> можно выпустить до 100 GLD
  curr.deposit_reserve(gold_blueprint.clone(), dec("50"))
      .unwrap();
  curr.mint(dec("100")).unwrap();

  // Вывод золота ниже 100% обеспечения заблокирован
  assert!(matches!(curr.withdraw_reserve(&gold_blueprint, dec("1")),
                   Err(CurrencyError::InsufficientBackingReserve { .. })));

  // Если золото стоит 20 MLC, то 1 GLD (= 0.5 золота) стоит 10 MLC
  let mut prices = BTreeMap::new();
  prices.insert(gold_blueprint.clone(), dec("20"));
  let params = HybridRateParams { turnover_mlc_12d: Decimal::ZERO,
                                  trust_alpha: Decimal::ZERO,
                                  market_rate: None,
                                  market_liquidity_mlc: Decimal::ZERO,
                                  liquidity_anchor_l0: dec("1000"),
                                  max_market_weight: dec("0.85") };
  let hist = curr.recalculate_exchange_rate(&prices, &params).unwrap();
  assert_eq!(hist.exchange_rate_to_leuro, dec("10.0"));

  // Погашение 10 GLD выдаёт 5 ед. золота
  let (asset, out) = curr.redemption_amount(dec("10")).unwrap();
  assert_eq!(asset, gold_blueprint);
  assert_eq!(out, dec("5.0"));
}

#[test]
fn managed_peg_clamps_within_band_and_breaks_into_floating()
{
  let peg = CurrencyCode::try_from("PEG").unwrap();
  let mlc_asset = AssetId::Currency(CurrencyCode::leuro());
  let mut curr = Currency::new_with_regime(peg,
                                           "Привязанный".into(),
                                           dec("1.0"),
                                           AccountId::new(30),
                                           MonetaryRegime::ManagedPeg { target_rate_to_leuro:
                                                                          dec("1.0"),
                                                                        band_bps:
                                                                          BasisPoints::new(200)
                                                                            .unwrap() },
                                           None).unwrap();

  curr.deposit_reserve(mlc_asset, dec("500")).unwrap();
  curr.mint(dec("1000")).unwrap();

  let prices = BTreeMap::new();
  let params = HybridRateParams { turnover_mlc_12d: Decimal::ZERO,
                                  trust_alpha: Decimal::ZERO,
                                  market_rate: Some(dec("0.60")),
                                  market_liquidity_mlc: dec("1000"),
                                  liquidity_anchor_l0: dec("1000"),
                                  max_market_weight: dec("0.8") };

  // Пока привязка держится, курс зажат нижней границей коридора: 1.0 * (1 - 0.02) = 0.98
  let h_pegged = curr.recalculate_exchange_rate(&prices, &params).unwrap();
  assert_eq!(h_pegged.exchange_rate_to_leuro, dec("0.98"));

  // Валютный кризис: срыв привязки -> курс падает к рынку/резерву
  curr.break_peg().unwrap();
  let h_broken = curr.recalculate_exchange_rate(&prices, &params).unwrap();
  assert_eq!(h_broken.fundamental_rate_to_leuro, Some(dec("0.5")));
  // w = 0.4 -> 0.4 * 0.60 + 0.6 * 0.50 = 0.54
  assert_eq!(h_broken.exchange_rate_to_leuro, dec("0.54"));

  // Курс Левро к самому себе нельзя изменить вручную
  let mut leuro = Currency::new(CurrencyCode::leuro(),
                                "Левро".into(),
                                dec("1"),
                                AccountId::SYSTEM,
                                None).unwrap();
  assert_eq!(leuro.update_exchange_rate(dec("2")),
             Err(CurrencyError::CannotChangeLeuroRate));
}

#[test]
fn tax_policy_enforces_ceiling_delayed_activation_and_union_overrides()
{
  let state = AccountId::new(100);
  let treasury = AccountId::new(101);
  let ceiling = BasisPoints::new(5000).unwrap(); // 50%

  let initial = TaxRates { sales_tax: BasisPoints::new(500).unwrap(), // 5%
                           dividend_tax: BasisPoints::new(1000).unwrap(), // 10%
                           customs_tariff: BasisPoints::new(1500).unwrap(), // 15%
                           license_fee_mlc: dec("25") };

  let mut policy = TaxPolicy::new(state, treasury, initial, ceiling).unwrap();
  let now = Utc::now();

  // Ставка выше потолка 50% отклоняется
  let excessive = TaxRates { sales_tax: BasisPoints::new(6000).unwrap(),
                             ..Default::default() };
  assert_eq!(policy.schedule_rate_change(excessive, now),
             Err(TaxError::RateExceedsCeiling { requested_bps: 6000,
                                                max_bps: 5000 }));

  // Планируем повышение НДС до 12% — вступает через 24 часа (1 игровой месяц)
  let updated = TaxRates { sales_tax: BasisPoints::new(1200).unwrap(),
                           dividend_tax: BasisPoints::new(1000).unwrap(),
                           customs_tariff: BasisPoints::new(1500).unwrap(),
                           license_fee_mlc: dec("25") };
  policy.schedule_rate_change(updated, now).unwrap();

  // Через 12 часов всё ещё действует старая ставка 5%
  assert!(!policy.apply_pending_if_due(now + Duration::hours(12)));
  let gross = Money::new(dec("1000"), CurrencyCode::leuro());
  let b1 = policy.calculate_sales_tax(&gross).unwrap();
  assert_eq!(b1.tax.amount, dec("50"));
  assert_eq!(b1.net.amount, dec("950"));

  // Через 24 часа новая ставка 12% активируется
  assert!(policy.apply_pending_if_due(now + Duration::hours(24)));
  let b2 = policy.calculate_sales_tax(&gross).unwrap();
  assert_eq!(b2.tax.amount, dec("120"));
  assert_eq!(b2.net.amount, dec("880"));

  // Таможенная пошлина с переопределением от ЗСТ союза (0%)
  let fta = policy.calculate_customs_tariff(&gross, Some(BasisPoints::ZERO))
                  .unwrap();
  assert_eq!(fta.tax.amount, dec("0"));
  assert_eq!(fta.net.amount, dec("1000"));
}

#[test]
fn union_economic_profile_handles_tariffs_sanctions_contributions_and_exit_clearing()
{
  let union_acc = AccountId::new(500);
  let state_a = AccountId::new(1);
  let state_b = AccountId::new(2);
  let state_c = AccountId::new(3);
  let outsider = AccountId::new(99);
  let sanctioned = AccountId::new(666);
  let now = Utc::now();

  let mut sanctioned_accounts = std::collections::BTreeSet::new();
  sanctioned_accounts.insert(sanctioned);

  let treaties = UnionTreaties { free_trade_area: true,
                                 internal_tariff_bps: BasisPoints::ZERO,
                                 common_external_tariff_bps: Some(BasisPoints::new(1200).unwrap()),
                                 shared_currency_code: Some(CurrencyCode::try_from("MEM").unwrap()),
                                 shared_jurisdiction: true,
                                 sanctioned_accounts };

  let mut profile = UnionEconomicProfile::new(union_acc, [state_a, state_b], treaties);
  profile.sync_members([state_a, state_b, state_c], now);

  // Учёт вкладов в общий резерв
  profile.record_reserve_contribution(state_a, dec("600"), now)
         .unwrap();
  profile.record_reserve_contribution(state_c, dec("150"), now)
         .unwrap();
  assert_eq!(profile.record_reserve_contribution(outsider, dec("10"), now),
             Err(UnionError::NotMember(outsider)));

  // Таможенные режимы и санкции
  assert_eq!(profile.effective_tariff_override(state_a, state_b).unwrap(),
             Some(BasisPoints::ZERO));
  assert_eq!(profile.effective_tariff_override(state_a, outsider).unwrap(),
             Some(BasisPoints::new(1200).unwrap()));
  assert_eq!(profile.effective_tariff_override(state_a, sanctioned),
             Err(UnionError::SanctionedAccount(sanctioned)));

  // Финансовый клиринг выхода: при наличии долга блокируется, без долга возвращает вклад
  assert_eq!(profile.settle_member_exit(state_c, dec("50"), now),
             Err(UnionError::OutstandingDebtBlocksExit { state_id: state_c,
                                                         outstanding_debt_mlc: dec("50") }));

  let returned = profile.settle_member_exit(state_c, Decimal::ZERO, now)
                        .unwrap();
  assert_eq!(returned, dec("150"));
  assert!(!profile.is_member(state_c));
  assert_eq!(profile.contribution_of(state_c), Decimal::ZERO);
}
