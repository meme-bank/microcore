# План переноса экономической модели в `membank-domain`

Документ фиксирует найденные проблемы в текущей реализации `crates/membank-domain` и задаёт поэтапный план развития доменного слоя на Rust под новую экономическую модель.

---

## 1. Аудит текущего кода `crates/membank-domain`

Проблемы и несоответствия, которые стоит исправить на первом же этапе:

1. **Разнобой типов идентификаторов субъектов**:
   - В `currency.rs` используются `issuer_id: u32` и `legal_tender_ids: Vec<u32>`.
   - В `wallet.rs`, `blueprint_item.rs`, `inventory_item.rs`, `setting.rs` — `owner_id: i32` / `changed_by_id: Option<i32>`.
   - **Решение:** ввести единый newtype `AccountId(i64)` (или `Uuid`), применяемый во всех сущностях.
2. **Ошибки валидации и паники в `Wallet` и `Money`**:
   - В `Wallet::withdraw` нет проверки совпадения валют (`self.balance.currency_code != amount.currency_code`), хотя `WalletError::CurrencyMismatch` уже объявлена!
   - В `Wallet::deposit` используется `self.balance += amount`, который вызывает `assert_eq!` внутри `Money::add_assign` и **роняет процесс в `panic!`** вместо возврата `Err(WalletError::CurrencyMismatch)`.
   - `Wallet::new` и `Wallet::change_name` используют `name.len() < 3` (байты, а не символы UTF-8 — для кириллицы 2 буквы уже пройдут проверку; лучше `name.trim().chars().count() < 3`).
   - Опечатка в имени метода `change_descriprtion` и тексте ошибки `"incorrecnt"`.
   - **Решение:** убрать паникующие `AddAssign`/`SubAssign` (или использовать `try_add`/`try_sub`), везде возвращать `Result`.
3. **Незавершённая валидация в `Currency`**:
   - `Currency::mint` не проверяет `amount <= Decimal::ZERO` (можно передать отрицательное число и обойти `burn`).
   - Нет понятий `MonetaryRegime`, `ReserveVault` и расчёта фундаментального курса.
4. **Плавающая точка `f64` в количествах и настройках**:
   - В `value/quantity.rs` `Weight(f64)` и `Volume(f64)` подвержены ошибкам округления и `NaN`/`Infinity` (сломают бухгалтерию и стакан!).
   - **Решение:** перевести `Weight` и `Volume` на `rust_decimal::Decimal` (а `Pieces` — на `i64` или `u64`), добавить проверку `> 0`.
5. **Отсутствие состояния экземпляров и эскроу**:
   - `BlueprintItem` описывает `CraftStation { max_health }` и `station_wear`, но `InventoryItem` хранит только агрегированное `quantity` — прочность конкретной станции негде хранить.
   - `Wallet` и `InventoryItem` не разделяют `available` и `held` (невозможно безопасно реализовать биржу, бартер, залоги и эскроу).

---

## 2. Целевая структура модулей `crates/membank-domain/src/`

```text
crates/membank-domain/src/
├── value/
│   ├── account_id.rs         # Единый AccountId + AccountKind (Citizen/Organization/State/Union/System)
│   ├── asset.rs              # AssetId, AssetAmount, AssetLot, trait Exchangeable
│   ├── currency_code.rs      # CurrencyCode (исправленный TryFrom + валидация)
│   ├── money.rs              # Безопасные try_add / try_sub без паник
│   ├── quantity.rs           # QuantityType на Decimal / i64
│   └── rate.rs               # APR / InterestRate / BasisPoints
├── entity/
│   ├── core/
│   │   ├── photo.rs
│   │   └── setting.rs
│   ├── economic/
│   │   ├── currency.rs       # Currency + MonetaryRegime + ReserveVault + гибридный курс
│   │   ├── currency_rate_history_item.rs
│   │   ├── wallet.rs         # Wallet (available + held, allow_delegated_debit, hold/release/capture)
│   │   ├── hold.rs           # Hold / HoldReason (эскроу-блокировки для любых активов)
│   │   ├── allowance.rs      # SpendingAllowance (автокошельки и лимитированные мандаты ботам/API)
│   │   ├── payment_intent.rs # PaymentIntent (инвойсы «Оплатить через НБМ» для магазинов + idempotency)
│   │   ├── ledger.rs         # LedgerTransaction + LedgerEntry (двойная запись)
│   │   ├── transfer_note.rs  # Проекция денежных переводов / чеков
│   │   ├── tax.rs            # TaxPolicy, TaxRule, TaxJurisdiction
│   │   └── union.rs          # UnionEconomicProfile, UnionTreaties (членство/голосования на Auth-сервере)
│   ├── exchange/
│   │   ├── direct_swap.rs    # DirectSwap (P2P бартер корзин AssetLot)
│   │   ├── listing.rs        # Listing (витрины) и Auction (аукционы)
│   │   ├── order_book.rs     # Limit/Market Order, TradeExecution (для Fungible)
│   │   └── liquidity_pool.rs # AMM-пул x*y=k + LP-доли
│   ├── trading/
│   │   ├── blueprint_item.rs # BlueprintItem + Copyright (с RoyaltyTerms) + CraftInfo + RepairRecipe
│   │   ├── category.rs
│   │   ├── inventory_stack.rs# Fungible-склад (available + held)
│   │   ├── item_instance.rs  # NonFungible-экземпляр (current_health, max_health, hold_id)
│   │   ├── resource_node.rs  # Месторождения, квоты добычи и лицензии
│   │   ├── craft_job.rs      # Асинхронная задача крафта с износом станции
│   │   ├── service_contract.rs # Контракты на услуги с эскроу и арбитражем
│   │   └── subscription.rs   # Регулярные подписки
│   ├── finance/
│   │   ├── bank.rs           # BankLicense, CapitalBuffer, ReserveRatio
│   │   ├── deposit.rs        # Demand / Term депозиты
│   │   ├── loan.rs           # SecuredLoan (LTV + ликвидация), UnsecuredLoan (CreditScore + Garnishment)
│   │   └── security.rs       # EquityShare (акции, дивиденды, голосование) и Bond (облигации)
│   └── macro_econ/
│       ├── snapshot.rs       # Макро-снимок: GDP, CPI, M0/M1/M2, Velocity, Gini (мир/страна/союз)
│       ├── analytics.rs      # Read-модели графиков: MarketCandle, AccountNetWorthSnapshot, AssetDailyStat
│       └── demographics.rs   # Опциональный модуль РП-населения и благосостояния государства
```

---

## 3. Этапы внедрения в код

Чтобы не раздувать PR и покрыть каждый слой unit-тестами инвариантов (двойная запись, расчёт AMM, размытие курса, ликвидация залога):

- **Этап 1 — Фундамент и исправление текущего домена**
  - `AccountId`, `AssetId`/`AssetLot`/`Exchangeable`, фикс `Money`/`QuantityType`/`Wallet` (с `available` + `held` + `allow_delegated_debit`), `Hold`, `SpendingAllowance`, `PaymentIntent`, `LedgerTransaction`.
- **Этап 2 — Монетарный слой, налоги и экономический профиль объединений**
  - Обновление `Currency` (`MonetaryRegime`, `ReserveVault`, формула гибридного курса + защита `mint`/`burn`), `TaxPolicy`, `UnionEconomicProfile` (`UnionTreaties`, клиринг выхода).
- **Этап 3 — Ядро обмена (`entity/exchange`)**
  - `DirectSwap`, `Listing`/`Auction`, `OrderBook`, `LiquidityPool` (AMM) с тестами сохранения стоимости и округления `Decimal`.
- **Этап 4 — Реальный сектор (`entity/trading`)**
  - Разделение `InventoryStack` и `ItemInstance` (износ/ремонт), расширение `BlueprintItem` (роялти в `Copyright`), `ResourceNode`, `CraftJob`, `ServiceContract`, `Subscription`.
- **Этап 5 — Финансовый сектор, макроэкономика и статистика (`entity/finance`, `entity/macro_econ`)**
  - Банки/депозиты/кредиты (LTV-ликвидация, скоринг), акции/дивиденды/облигации, макро-снимки, read-модели графиков (`MarketCandle`, `AccountNetWorthSnapshot`, `AssetDailyStat` под PostgreSQL / TimescaleDB) и опциональная демография.
