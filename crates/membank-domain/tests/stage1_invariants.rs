use std::str::FromStr;

use chrono::{
  Duration,
  Utc,
};
use membank_domain::{
  entity::{
    core::photo::PhotoId,
    economic::{
      allowance::{
        AllowanceError,
        SpendingAllowance,
      },
      currency::{
        Currency,
        CurrencyError,
      },
      hold::{
        Hold,
        HoldError,
        HoldReason,
      },
      ledger::{
        LedgerEntry,
        LedgerError,
        LedgerTransaction,
        LedgerTransactionKind,
      },
      payment_intent::{
        CaptureMode,
        PaymentIntent,
        PaymentIntentError,
        PaymentIntentStatus,
      },
      wallet::{
        Wallet,
        WalletError,
        WalletKind,
      },
    },
    trading::{
      blueprint_item::{
        BlueprintItem,
        BlueprintRegulation,
        Copyright,
        CraftStation,
        RoyaltyTerms,
      },
      inventory_item::InventoryItem,
    },
  },
  value::{
    account_id::{
      AccountId,
      AppClientId,
    },
    asset::{
      AssetAmount,
      AssetError,
      AssetId,
      AssetLot,
      BlueprintId,
      Exchangeable,
      ItemInstanceId,
      SecurityId,
    },
    currency_code::{
      CurrencyCode,
      CurrencyCodeError,
    },
    money::{
      Money,
      MoneyError,
    },
    quantity::{
      QuantityType,
      QuantityTypeError,
    },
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
fn currency_code_normalizes_and_validates()
{
  let kek = CurrencyCode::try_from("kek").unwrap();
  assert_eq!(kek.as_str(), "KEK");
  assert!(CurrencyCode::leuro().is_leuro());

  assert_eq!(CurrencyCode::try_from("AB"),
             Err(CurrencyCodeError::Length { current_len: 2 }));
  assert_eq!(CurrencyCode::try_from("12A"),
             Err(CurrencyCodeError::NotAsciiAlphabetic));
  assert_eq!(CurrencyCode::try_from("КЕК"),
             Err(CurrencyCodeError::Length { current_len: 6 }));
}

#[test]
fn money_and_quantity_avoid_panics_and_float_drift()
{
  let mlc = CurrencyCode::leuro();
  let kek = CurrencyCode::try_from("KEK").unwrap();

  let a = Money::new(dec("10.50"), mlc.clone());
  let b = Money::new(dec("5.00"), kek.clone());
  assert_eq!(a.try_add(&b),
             Err(MoneyError::CurrencyMismatch { expected: mlc,
                                                actual: kek }));
  assert_eq!(a.try_div(Decimal::ZERO), Err(MoneyError::DivisionByZero));

  // Exact decimal math: 0.1 + 0.2 == 0.3
  let q1 = QuantityType::Weight(dec("0.1"));
  let q2 = QuantityType::Weight(dec("0.2"));
  assert_eq!(q1.try_add(q2).unwrap(), QuantityType::Weight(dec("0.3")));

  // Mismatched quantity units
  assert_eq!(q1.try_add(QuantityType::Pieces(1)),
             Err(QuantityTypeError::MismatchedQuantityTypes));
}

#[test]
fn rates_and_basis_points_calculate_monthly_ticks()
{
  let apr = AnnualPercentageRate::from_percent(dec("12")).unwrap();
  assert_eq!(apr.monthly_rate(), dec("0.01"));

  let fee = BasisPoints::new(30).unwrap(); // 0.3% AMM fee
  assert_eq!(fee.apply_to(dec("1000")).unwrap(), dec("3"));
}

#[test]
fn exchangeable_assets_validate_lots_and_fungibility()
{
  let mlc = CurrencyCode::leuro();
  let lot = AssetLot::money(Money::new(dec("100"), mlc.clone())).unwrap();
  assert!(lot.is_fungible());

  // Incompatible amount kind
  assert!(matches!(AssetLot::new(AssetId::Currency(mlc.clone()), AssetAmount::Unique),
                   Err(AssetError::IncompatibleAmount { .. })));

  // Non-positive amount
  assert_eq!(AssetLot::new(AssetId::Currency(mlc.clone()),
                           AssetAmount::Currency(Decimal::ZERO)),
             Err(AssetError::NonPositiveAmount));

  // ItemInstance is non-fungible
  let instance_lot = AssetLot::item_instance(ItemInstanceId(Uuid::now_v7()));
  assert!(!instance_lot.is_fungible());
  assert!(matches!(instance_lot.ensure_fungible(),
                   Err(AssetError::NotFungible(_))));

  // BlueprintItem with CraftStation is non-fungible; raw resource is fungible
  let mut lathe = BlueprintItem::new("Токарный станок".into(),
                                     "Станок".into(),
                                     PhotoId(Uuid::now_v7()),
                                     QuantityType::Pieces(1));
  assert!(lathe.is_fungible());
  lathe.station_properties = Some(CraftStation { max_health: 100,
                                                 repair_recipe: vec![],
                                                 max_health_decay_on_repair: 0 });
  assert!(!lathe.is_fungible());

  let security_lot = AssetLot::security(SecurityId(Uuid::now_v7()), 50).unwrap();
  assert!(security_lot.is_fungible());
}

#[test]
fn wallet_handles_currency_checks_utf8_names_holds_and_reserve_protection()
{
  let mlc = CurrencyCode::leuro();
  let kek = CurrencyCode::try_from("KEK").unwrap();
  let owner = AccountId::new(10);

  // 2 Cyrillic letters must fail even though byte length is 4
  assert_eq!(Wallet::new(owner, Money::zero(mlc.clone()), "АБ".into(), None),
             Err(WalletError::InvalidName));

  let mut wallet = Wallet::new(owner,
                               Money::new(dec("100"), mlc.clone()),
                               "Основной".into(),
                               None).unwrap();

  // Currency mismatch returns Err instead of panicking
  let wrong_currency = Money::new(dec("10"), kek.clone());
  assert_eq!(wallet.deposit(&wrong_currency),
             Err(WalletError::CurrencyMismatch { expected: mlc.clone(),
                                                 actual: kek.clone() }));
  assert_eq!(wallet.withdraw(&wrong_currency),
             Err(WalletError::CurrencyMismatch { expected: mlc.clone(),
                                                 actual: kek }));

  // Hold -> Release -> Hold -> Capture
  let thirty = Money::new(dec("30"), mlc.clone());
  wallet.hold(&thirty).unwrap();
  assert_eq!(wallet.available.amount, dec("70"));
  assert_eq!(wallet.held.amount, dec("30"));
  assert_eq!(wallet.total_balance().unwrap().amount, dec("100"));

  wallet.release_hold(&Money::new(dec("10"), mlc.clone()))
        .unwrap();
  assert_eq!(wallet.available.amount, dec("80"));
  assert_eq!(wallet.held.amount, dec("20"));

  wallet.capture_hold(&Money::new(dec("20"), mlc.clone()))
        .unwrap();
  assert_eq!(wallet.available.amount, dec("80"));
  assert_eq!(wallet.held.amount, dec("0"));

  // ReserveVault cannot enable delegated API debits
  assert_eq!(Wallet::new_with_kind(owner,
                                   Money::zero(mlc.clone()),
                                   WalletKind::ReserveVault,
                                   true,
                                   "Резерв".into(),
                                   None),
             Err(WalletError::DelegatedDebitForbiddenForKind(WalletKind::ReserveVault)));

  let mut reserve = Wallet::new_with_kind(owner,
                                          Money::zero(mlc),
                                          WalletKind::ReserveVault,
                                          false,
                                          "Резерв ЦБ".into(),
                                          None).unwrap();
  assert_eq!(reserve.set_delegated_debit(true),
             Err(WalletError::DelegatedDebitForbiddenForKind(WalletKind::ReserveVault)));
}

#[test]
fn spending_allowance_enforces_limits_recipient_period_rollover_and_revoke()
{
  let mlc = CurrencyCode::leuro();
  let owner = AccountId::new(1);
  let shop_account = AccountId::new(200);
  let attacker_account = AccountId::new(999);
  let app = AppClientId::try_from("lovuschkinsk-bot").unwrap();

  // Standard wallet with delegated debit disabled is rejected
  let std_wallet = Wallet::new(owner,
                               Money::new(dec("500"), mlc.clone()),
                               "Копилка".into(),
                               None).unwrap();
  assert!(matches!(SpendingAllowance::new(&std_wallet,
                                          app.clone(),
                                          Some(shop_account),
                                          dec("25"),
                                          dec("50"),
                                          1,
                                          Some(dec("100")),
                                          true,
                                          None),
                   Err(AllowanceError::Wallet(WalletError::DelegatedDebitDisabled))));

  let auto_wallet = Wallet::new_auto_wallet(owner,
                                            Money::new(dec("500"), mlc.clone()),
                                            "Автокошелёк".into(),
                                            None).unwrap();

  let mut allowance = SpendingAllowance::new(&auto_wallet,
                                             app,
                                             Some(shop_account),
                                             dec("25"),
                                             dec("40"),
                                             1,
                                             Some(dec("60")),
                                             false,
                                             None).unwrap();

  let t0 = allowance.created_at + Duration::seconds(5);

  // Wrong recipient blocked
  assert_eq!(allowance.authorize_debit(&Money::new(dec("10"), mlc.clone()),
                                       attacker_account,
                                       t0),
             Err(AllowanceError::RecipientNotAllowed { expected: shop_account,
                                                       actual: attacker_account }));

  // Exceeds per-tx limit
  assert_eq!(allowance.authorize_debit(&Money::new(dec("30"), mlc.clone()), shop_account, t0),
             Err(AllowanceError::ExceedsPerTxLimit { requested: dec("30"),
                                                     limit: dec("25") }));

  // Hold forbidden when can_hold == false
  assert_eq!(allowance.authorize_hold(&Money::new(dec("10"), mlc.clone()), t0),
             Err(AllowanceError::HoldNotPermitted));

  // Valid debits within period limit (25 + 15 = 40)
  allowance.authorize_debit(&Money::new(dec("25"), mlc.clone()), shop_account, t0)
           .unwrap();
  allowance.authorize_debit(&Money::new(dec("15"), mlc.clone()), shop_account, t0)
           .unwrap();

  // Period limit reached
  assert_eq!(allowance.authorize_debit(&Money::new(dec("1"), mlc.clone()), shop_account, t0),
             Err(AllowanceError::ExceedsPeriodLimit { requested: dec("1"),
                                                      remaining: dec("0") }));

  // Next game month (1 real day later) resets period limit, but total_cap = 60 still applies
  let t_next_day = allowance.created_at + Duration::days(1) + Duration::seconds(1);
  assert_eq!(allowance.remaining_in_period(t_next_day), dec("40"));

  assert_eq!(allowance.authorize_debit(&Money::new(dec("25"), mlc.clone()),
                                       shop_account,
                                       t_next_day),
             Err(AllowanceError::ExceedsTotalCap { requested: dec("25"),
                                                   remaining: dec("20") }));

  allowance.authorize_debit(&Money::new(dec("20"), mlc.clone()),
                            shop_account,
                            t_next_day)
           .unwrap();

  // Non-owner cannot revoke; owner revokes immediately
  assert_eq!(allowance.revoke(attacker_account, t_next_day),
             Err(AllowanceError::NotOwner { owner }));
  allowance.revoke(owner, t_next_day).unwrap();
  assert!(!allowance.is_active(t_next_day));
}

#[test]
fn payment_intent_and_hold_lifecycles_work_correctly()
{
  let mlc = CurrencyCode::leuro();
  let merchant = AccountId::new(50);
  let buyer = AccountId::new(51);
  let app = AppClientId::try_from("meme-shop-web").unwrap();
  let lot = AssetLot::money(Money::new(dec("75"), mlc)).unwrap();
  let now = Utc::now();

  // Empty idempotency key rejected
  assert_eq!(PaymentIntent::new(app.clone(),
                                merchant,
                                lot.clone(),
                                CaptureMode::Immediate,
                                "   ".into(),
                                None,
                                now + Duration::minutes(15)),
             Err(PaymentIntentError::EmptyIdempotencyKey));

  // Hold capture mode flow
  let mut intent = PaymentIntent::new(app,
                                      merchant,
                                      lot.clone(),
                                      CaptureMode::Hold,
                                      "order-42".into(),
                                      Some("Покупка меча".into()),
                                      now + Duration::minutes(30)).unwrap();

  let mut hold = Hold::new(buyer,
                           lot,
                           HoldReason::PaymentIntent { intent_id: intent.id.0 },
                           Some(now + Duration::hours(1))).unwrap();

  // Self payment rejected
  assert_eq!(intent.authorize_hold(merchant, hold.id, now + Duration::seconds(1)),
             Err(PaymentIntentError::SelfPayment(merchant)));

  intent.authorize_hold(buyer, hold.id, now + Duration::seconds(1))
        .unwrap();
  let (captured_payer, captured_hold) = intent.capture_hold(now + Duration::seconds(10)).unwrap();
  assert_eq!(captured_payer, buyer);
  assert_eq!(captured_hold, hold.id);
  assert!(matches!(intent.status, PaymentIntentStatus::Succeeded { .. }));

  // Capture hold transitions to Captured and blocks second capture
  hold.capture(merchant, now + Duration::seconds(10)).unwrap();
  assert_eq!(hold.release(now + Duration::seconds(11)),
             Err(HoldError::NotActive(hold.id)));
}

#[test]
fn ledger_enforces_strict_double_entry_accounting()
{
  let mlc = CurrencyCode::leuro();
  let alice = AccountId::new(1);
  let bob = AccountId::new(2);
  let iron_id = BlueprintId(Uuid::now_v7());
  let station_id = ItemInstanceId(Uuid::now_v7());

  let money_lot = AssetLot::money(Money::new(dec("100"), mlc.clone())).unwrap();
  let iron_lot = AssetLot::blueprint(iron_id, QuantityType::Weight(dec("12.5"))).unwrap();
  let station_lot = AssetLot::item_instance(station_id);

  // Balanced multi-asset barter swap (Alice gives 100 MLC + 1 station, Bob gives 12.5kg iron)
  let swap_tx = LedgerTransaction::new(LedgerTransactionKind::Exchange,
                                       vec![LedgerEntry::debit(alice, money_lot.clone()),
                                            LedgerEntry::credit(bob, money_lot.clone()),
                                            LedgerEntry::debit(alice, station_lot.clone()),
                                            LedgerEntry::credit(bob, station_lot),
                                            LedgerEntry::debit(bob, iron_lot.clone()),
                                            LedgerEntry::credit(alice, iron_lot)],
                                       None,
                                       None,
                                       Some("Бартер".into())).unwrap();
  assert_eq!(swap_tx.entries.len(), 6);

  // Unbalanced transfer (by 0.01 MLC) must fail
  let short_lot = AssetLot::money(Money::new(dec("99.99"), mlc.clone())).unwrap();
  assert_eq!(LedgerTransaction::new(LedgerTransactionKind::Transfer,
                                    vec![LedgerEntry::debit(alice, money_lot.clone()),
                                         LedgerEntry::credit(bob, short_lot)],
                                    None,
                                    None,
                                    None),
             Err(LedgerError::UnbalancedAsset { asset: AssetId::Currency(mlc.clone()) }));

  // Mint must debit AccountId::SYSTEM
  assert_eq!(LedgerTransaction::new(LedgerTransactionKind::Mint,
                                    vec![LedgerEntry::debit(alice, money_lot.clone()),
                                         LedgerEntry::credit(bob, money_lot.clone())],
                                    None,
                                    None,
                                    None),
             Err(LedgerError::MissingSystemDebit));

  LedgerTransaction::simple_transfer(LedgerTransactionKind::Mint,
                                     AccountId::SYSTEM,
                                     alice,
                                     money_lot.clone(),
                                     None,
                                     None,
                                     Some("Эмиссия".into())).unwrap();

  // Burn must credit AccountId::SYSTEM
  LedgerTransaction::simple_transfer(LedgerTransactionKind::Burn,
                                     alice,
                                     AccountId::SYSTEM,
                                     money_lot,
                                     None,
                                     None,
                                     Some("Сжигание".into())).unwrap();
}

#[test]
fn currency_mint_validation_inventory_holds_and_copyright_expiry()
{
  let kek = CurrencyCode::try_from("KEK").unwrap();
  let mut curr = Currency::new(kek, "Кек-доллар".into(), dec("1.5"), AccountId::new(100), None).unwrap();

  assert_eq!(curr.mint(Decimal::ZERO), Err(CurrencyError::InvalidAmount));
  assert_eq!(curr.mint(dec("-10")), Err(CurrencyError::InvalidAmount));
  curr.mint(dec("1000")).unwrap();
  assert_eq!(curr.total_supply, dec("1000"));

  // Inventory holds
  let mut inv = InventoryItem::new(BlueprintId(Uuid::now_v7()),
                                   AccountId::new(1),
                                   QuantityType::Pieces(10)).unwrap();
  inv.hold(QuantityType::Pieces(4)).unwrap();
  assert_eq!(inv.available, QuantityType::Pieces(6));
  assert_eq!(inv.held, QuantityType::Pieces(4));
  inv.capture_hold(QuantityType::Pieces(4)).unwrap();
  assert_eq!(inv.held, QuantityType::Pieces(0));

  // Expired copyright becomes open recipe
  let now = Utc::now();
  let owner = AccountId::new(7);
  let other = AccountId::new(8);
  let mut bp = BlueprintItem::new("Супер-мем".into(),
                                  "Рецепт".into(),
                                  PhotoId(Uuid::now_v7()),
                                  QuantityType::Pieces(1));
  bp.regulation = BlueprintRegulation::Copyrighted(Copyright { owner_id: owner,
                                                               authorized_accounts: vec![],
                                                               royalty: RoyaltyTerms::default(),
                                                               registered_at: now - Duration::days(40),
                                                               expires_at: Some(now - Duration::days(1)) });
  assert!(bp.is_usable_by(other, now));
}
