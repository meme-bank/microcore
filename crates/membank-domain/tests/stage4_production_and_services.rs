use std::str::FromStr;

use chrono::{
  Duration,
  Utc,
};
use membank_domain::{
  entity::{
    core::photo::PhotoId,
    economic::hold::HoldId,
    trading::{
      blueprint_item::{
        BlueprintItem,
        BlueprintRegulation,
        Copyright,
        CraftInfo,
        CraftStation,
        RoyaltyTerms,
      },
      craft_job::{
        CraftJob,
        CraftJobError,
        CraftJobStatus,
      },
      item_instance::{
        ItemCondition,
        ItemInstance,
        ItemInstanceError,
      },
      resource_node::{
        ResourceNode,
        ResourceNodeError,
      },
      service_contract::{
        ServiceContract,
        ServiceContractError,
        ServiceContractStatus,
      },
      subscription::{
        Subscription,
        SubscriptionStatus,
      },
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetLot,
      BlueprintId,
    },
    currency_code::CurrencyCode,
    money::Money,
    quantity::QuantityType,
    rate::BasisPoints,
  },
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn dec(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

#[test]
fn craft_job_locks_station_charges_royalty_applies_wear_and_repairs_with_decay()
{
  let patent_owner = AccountId::new(1);
  let producer = AccountId::new(2);
  let mlc = CurrencyCode::leuro();
  let now = Utc::now();

  let mut lathe_bp = BlueprintItem::new("Токарный станок".into(),
                                        "Станок".into(),
                                        PhotoId(Uuid::now_v7()),
                                        QuantityType::Pieces(1));
  lathe_bp.station_properties = Some(CraftStation { max_health: 100,
                                                    repair_recipe: vec![],
                                                    max_health_decay_on_repair: 5 });

  let mut gear_bp = BlueprintItem::new("Шестерня".into(),
                                       "Деталь".into(),
                                       PhotoId(Uuid::now_v7()),
                                       QuantityType::Pieces(1));
  gear_bp.regulation =
    BlueprintRegulation::Copyrighted(Copyright { owner_id: patent_owner,
                                                 authorized_accounts: vec![],
                                                 royalty:
                                                   RoyaltyTerms { per_craft_fee:
                                                                    Some(Money::new(dec("2.5"),
                                                                                    mlc.clone())),
                                                                  sale_royalty_bps:
                                                                    BasisPoints::new(500).unwrap(),
                                                                  open_for_royalty_licensing:
                                                                    true },
                                                 registered_at: now - Duration::days(1),
                                                 expires_at: Some(now + Duration::days(36)) });
  gear_bp.craft_info = Some(CraftInfo { crafting_station_id: Some(lathe_bp.id),
                                        station_wear: 10,
                                        crafting_time: 60,
                                        recipe: vec![] });

  let mut lathe =
    ItemInstance::new(lathe_bp.id, producer, producer, 50, Some("SN-01".into())).unwrap();
  let hold1 = HoldId(Uuid::now_v7());

  // Партия из 6 штук требует 60 износа, а у станка только 50 прочности -> отклоняется до старта!
  assert_eq!(CraftJob::start(producer,
                             &gear_bp,
                             6,
                             Some(&mut lathe),
                             Some(hold1),
                             now),
             Err(CraftJobError::Station(ItemInstanceError::InsufficientDurability { current: 50,
                                                                                    required: 60 })));

  // Запускаем партию из 5 штук (износ = 50, время = 300с, роялти = 5 * 2.5 = 12.5 MLC)
  let mut job = CraftJob::start(producer, &gear_bp, 5, Some(&mut lathe), Some(hold1), now).unwrap();
  assert!(lathe.is_locked());
  assert_eq!(job.royalty_due,
             Some((patent_owner, Money::new(dec("12.5"), mlc))));

  // Заблокированный станок нельзя передать другому владельцу
  assert_eq!(lathe.transfer_ownership(patent_owner),
             Err(ItemInstanceError::Locked(lathe.id, hold1)));

  // Нельзя завершить раньше completes_at
  assert!(matches!(job.complete(Some(&mut lathe), now + Duration::seconds(100)),
                   Err(CraftJobError::NotReadyYet { .. })));

  // Lazy Claim ровно в completes_at -> станок разблокируется и ломается (50 - 50 = 0)
  let cond = job.complete(Some(&mut lathe), now + Duration::seconds(300))
                .unwrap();
  assert_eq!(cond, Some(ItemCondition::Broken));
  assert!(!lathe.is_locked());
  assert!(lathe.is_broken());
  assert!(matches!(job.status, CraftJobStatus::Completed { .. }));

  // Ремонт с усталостью металла (-5 max_health): max 50 -> 45, current 0 -> 45
  lathe.repair(100, 5).unwrap();
  assert_eq!(lathe.max_health, 45);
  assert_eq!(lathe.current_health, 45);
  assert!(!lathe.is_broken());
}

#[test]
fn resource_node_enforces_quotas_licenses_state_royalties_and_monthly_reset()
{
  let state = AccountId::new(100);
  let mining_corp = AccountId::new(200);
  let poacher = AccountId::new(999);
  let ore_bp = BlueprintId(Uuid::now_v7());
  let now = Utc::now();

  let mut node = ResourceNode::new(state,
                                   ore_bp,
                                   "Железный рудник".into(),
                                   dec("1000"),
                                   None,
                                   0).unwrap();

  // Без лицензии добывать нельзя
  assert_eq!(node.extract(poacher, dec("10"), now),
             Err(ResourceNodeError::NoActiveLicense(poacher)));

  // Выдаём лицензию на 400 кг/месяц с рентой государству 15% (1500 bps)
  node.grant_license(mining_corp,
                     dec("400"),
                     BasisPoints::new(1500).unwrap(),
                     Some(now + Duration::days(12)))
      .unwrap();

  let outcome = node.extract(mining_corp, dec("200"), now).unwrap();
  assert_eq!(outcome.producer_share, dec("170"));
  assert_eq!(outcome.state_royalty_share, dec("30"));
  assert_eq!(node.remaining_monthly_capacity, dec("800"));

  // Превышение лимита лицензии отклоняется
  assert_eq!(node.extract(mining_corp, dec("250"), now),
             Err(ResourceNodeError::ExceedsLicenseQuota { requested: dec("250"),
                                                          remaining: dec("200") }));

  // Тик 00:00 UTC с множителем демографии 1.25 -> квота растёт до 1250
  let new_cap = node.reset_monthly_quota(dec("1.25")).unwrap();
  assert_eq!(new_cap, dec("1250.00"));
  assert_eq!(node.remaining_monthly_capacity, dec("1250.00"));
}

#[test]
fn service_contract_handles_escrow_dispute_and_arbiter_split()
{
  let client = AccountId::new(1);
  let contractor = AccountId::new(2);
  let arbiter = AccountId::new(3);
  let now = Utc::now();

  let reward = AssetLot::money(Money::new(dec("500"), CurrencyCode::leuro())).unwrap();
  let mut contract = ServiceContract::new(client,
                                          contractor,
                                          Some(arbiter),
                                          "Дизайн герба".into(),
                                          "Нарисовать векторный герб".into(),
                                          reward,
                                          now + Duration::days(3)).unwrap();

  let escrow = HoldId(Uuid::now_v7());
  contract.activate(escrow, now).unwrap();
  contract.submit_work(contractor, now + Duration::days(1))
          .unwrap();

  // Заказчик открывает спор
  contract.open_dispute(client,
                        "Не соответствует ТЗ на 40%".into(),
                        now + Duration::days(1))
          .unwrap();

  // Только назначенный арбитр может вынести вердикт
  assert_eq!(contract.resolve_dispute(client,
                                      BasisPoints::new(5000).unwrap(),
                                      now + Duration::days(2)),
             Err(ServiceContractError::Unauthorized(client)));

  // Арбитр делит 60% исполнителю / 40% возврат заказчику
  let hold_id = contract.resolve_dispute(arbiter,
                                         BasisPoints::new(6000).unwrap(),
                                         now + Duration::days(2))
                        .unwrap();
  assert_eq!(hold_id, escrow);
  assert!(matches!(contract.status,
                   ServiceContractStatus::Completed { contractor_payout_bps, .. }
                   if contractor_payout_bps.value() == 6000));
}

#[test]
fn subscription_handles_grace_period_and_auto_pause_without_overdraft()
{
  let payer = AccountId::new(10);
  let payee = AccountId::new(20);
  let fee = Money::new(dec("15"), CurrencyCode::leuro());

  // Подписка на 1 игровой месяц (1 день), до 2 неудачных попыток списания
  let mut sub = Subscription::new(payer, payee, fee, 1, 2, Some("Аренда склада".into())).unwrap();

  let due1 = sub.next_charge_at;
  assert!(sub.is_due(due1));

  // Первая неудача -> PastDue (льготный период)
  sub.record_failed_charge(due1).unwrap();
  assert!(matches!(sub.status,
                   SubscriptionStatus::PastDue { failed_attempts: 1,
                                                 .. }));

  // Вторая неудача -> автоматическая пауза (кошелёк не уходит в минус)
  let due2 = sub.next_charge_at;
  sub.record_failed_charge(due2).unwrap();
  assert!(matches!(sub.status, SubscriptionStatus::Paused { .. }));
  assert!(!sub.is_due(due2 + Duration::days(1)));
}
