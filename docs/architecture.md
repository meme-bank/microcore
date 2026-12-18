# Системная архитектура `microcore` (Ядро НБМ)

Документ описывает техническую архитектуру ядра Народного Банка Мемов на Rust + PostgreSQL: структуру Cargo workspace, гибридный API (GraphQL + REST), взаимодействие с внешним Auth-сервером (SSO), хранение статистики, поиск и безопасную доставку вебхуков.

Экономическая модель и правила домена описаны в [`docs/economy/`](./economy/README.md).

---

## 1. Структура Cargo Workspace (Модульный монолит / Hexagonal)

Проект строится по принципу **Ports & Adapters**: бизнес-правила и экономические инварианты изолированы от PostgreSQL, HTTP и GraphQL.

```mermaid
flowchart TD
    Utils["membank-utils<br/>(UUIDv7, время, хелперы)"]
    Domain["membank-domain<br/>(Сущности, Value Objects, Exchangeable, ошибки, трейты-порты)"]
    App["membank-application<br/>(Use-cases, сервисы, Unit of Work, кэш, события)"]
    Data["membank-data<br/>(PostgreSQL / sqlx, миграции, репозитории, search_index, свечи)"]
    DTO["membank-datatransferobjects<br/>(REST/OpenAPI DTO, utoipa, валидация)"]
    Api["membank-api<br/>(axum: GraphQL + REST, JWKS auth, SSE, middleware)"]
    Worker["membank-worker<br/>(Тики 00:00 UTC, крафт, ликвидации, Outbox / Webhooks)"]

    Domain --> Utils
    App --> Domain
    App --> Utils
    Data --> Domain
    Data --> App
    DTO --> Domain
    Api --> App
    Api --> Data
    Api --> DTO
    Worker --> App
    Worker --> Data
```

### Ответственность крейтов
- **`membank-utils`** — генерация `UUIDv7` с UTC-меткой и мелкие утилиты без доменной логики.
- **`membank-domain`** — чистая экономическая логика (`Currency`, `Wallet`, `Hold`, `LedgerTransaction`, `Exchangeable`, `DirectSwap`, `OrderBook`, `LiquidityPool`, `BlueprintItem`, `ItemInstance`, `Loan`, `Deposit`, `Security`, `Union`), типизированные ошибки (`thiserror`, без `anyhow`) и трейты-порты.
- **`membank-application`** — сценарии (use-cases), оркестрация транзакций (`UnitOfWork`), доменные события и кэширование (`moka`). Не зависит от SQL и HTTP — легко тестируется in-memory.
- **`membank-data`** — реализации репозиториев поверх PostgreSQL (`sqlx`), SQL-миграции, полнотекстовый `search_index` и таблицы временных рядов.
- **`membank-datatransferobjects`** — контракты внешнего REST API и схемы OpenAPI (`utoipa`).
- **`membank-api`** — stateless HTTP/WS сервер на `axum`: единый вход для GraphQL и REST поверх сервисов `membank-application` (отдельный контейнер `membank-api`).
- **`membank-worker`** — отдельный фоновый контейнер (Podman Quadlets / Docker) с единым бинарником на `tokio` + `sqlx`: `Outbox`/HMAC-вебхуки (мгновенное пробуждение по Postgres `LISTEN/NOTIFY`), завершение `CraftJob`, ликвидации залогов, обработка `Photo` и суточные тики `00:00 UTC` (с защитой advisory lock).

> Общие версии зависимостей (`serde`, `uuid`, `chrono`, `rust_decimal`, `thiserror`, `tokio`, `sqlx`) выносятся в `[workspace.dependencies]` корневого `Cargo.toml`.

---

## 2. Гибридный API: GraphQL + REST

Оба интерфейса являются тонкими адаптерами (10–15 строк на резолвер/хендлер), вызывающими одни и те же сервисы `membank-application`.

| Интерфейс | Стек | Назначение |
| :--- | :--- | :--- |
| **`/graphql`** | `async-graphql` + `axum` | Основной клиентский API для фронтенда НБМ: главная страница, портфель, графы сущностей (страны/союзы/рецепты/компании), поиск, графики и WebSocket-подписки (`Subscriptions`) |
| **`/api/v1/...`** | `axum` + `utoipa` (OpenAPI) | Внешний платёжный шлюз для магазинов и ботов (`PaymentIntent`, списания по `SpendingAllowance` с `Idempotency-Key`), загрузка/отдача файлов (`Photo`), healthcheck и служебные эндпоинты |

### Обязательные защиты GraphQL
- **`DataLoader`** (встроен в `async-graphql`) — батчинг `SELECT ... WHERE id = ANY($1)` против проблемы N+1.
- **Ограничение глубины и сложности**: `.limit_depth(8)` и `.limit_complexity(150)` для защиты от DoS вложенными запросами.

---

## 3. Авторизация, SSO и регистрация сторонних сервисов (Вариант 2)

С прицелом на будущую общую экосистему (банк + бюрократическая платформа / госуслуги / суды / сторонние сервисы) ответственность чётко разделена между **Auth-сервером** и **`microcore`**:

```mermaid
flowchart LR
    User["Игрок / Фронтенд"]
    Shop["Сторонний магазин / Бот"]
    Auth["Auth-сервер (SSO / OAuth2)"]
    Core["microcore (Ядро НБМ)"]

    User -- "1. Логин / OAuth2 Consent" --> Auth
    Auth -- "2. JWT (Ed25519 / RS256)" --> User
    User -- "3. Запрос с JWT" --> Core
    Core -. "Кэшированный JWKS" .-> Auth

    Shop -- "Регистрация OAuthClient (client_id)" --> Auth
    Shop -- "Настройка MerchantConfig + Webhook" --> Core
    Shop -- "POST /api/v1/payments/* (App Token + Idempotency-Key)" --> Core
    Core -- "HMAC-SHA256 Webhook (через Outbox)" --> Shop
```

### Разделение ответственности
1. **На стороне Auth-сервера (SSO / OAuth2 Provider и бюрократическая платформа)**:
   - Хранение учётных записей (`AccountId`: граждане, организации, государства, межгосударственные объединения `Union`), членство в союзах, роли, устав и политические голосования.
   - Аутентификация, 2FA, выдача короткоживущих JWT (`Ed25519`/`RS256`) и публикация `JWKS`.
   - Регистрация сторонних приложений как **OAuth2-клиентов (`client_id`, `client_secret`, `redirect_uris`, название, логотип)** — единая для банка, будущей бюрократической платформы и других проектов мира.
   - Экран согласия OAuth2 («Приложение X запрашивает доступ к профилю / списанию до 100 KEK/день»).
2. **На стороне `microcore`**:
   - Локальная проверка JWT по кэшированному `JWKS` (без сетевого запроса в Auth-сервер на каждый HTTP/GraphQL-вызов).
   - Хранение **банковского профиля интеграции (`MerchantConfig`)**, привязанного к `client_id` приложения, и **экономического профиля союза (`UnionEconomicProfile`)**, привязанного к `union_account_id` (таможенные договоры, общая валюта, санкции, учёт вкладов в резервы и финансовый клиринг при выходе):
     - `settlement_account_id` — на какой счёт зачислять платежи;
     - `webhook_url`, `webhook_secret` (с поддержкой ротации секрета), `subscribed_events`;
     - разрешённые платёжные режимы (`PaymentIntent`, `SpendingAllowance`, `Hold`), лимиты и статус верификации.
   - Ведение таблицы `idempotency_keys` (TTL `24–72 ч`) для всех платёжных операций.

### 3.1. Подписка поддержки хостинга (`Entitlements`, без Pay-to-Win)
Поскольку проект распространяется под GNU AGPLv3, а инфраструктура требует оплаты хостинга, реальная подписка поддержки (Boosty / Tribute / ЮKassa / Stripe) **строго отделена** от внутриигровой `trading::Subscription`:
- Биллинг и приём реальных платежей живут на **Auth-сервере** (или в отдельном billing-сервисе рядом с ним), чтобы `microcore` не зависел от платёжного провайдера.
- В `microcore` приходят только флаги прав **`Entitlements`** внутри JWT (единые для банка и будущей бюрократической платформы): `BetaAccess`, `CustomWalletThemes`, `AnalyticsExport`, `PriceAndRiskAlerts`, `ExtendedWalletSlots`, `HighApiRateLimit`, `ExtendedWebhookLogs`.
- **Запрет Pay-to-Win:** `Entitlements` никогда не влияют на налоги государств (`TaxPolicy`), комиссии AMM-пулов (`LiquidityPool`), роялти (`Copyright`), ренту (`ResourceNode`) или эмиссию валют.
- Для self-hosted форков проверка лимитов (`max_wallets`, rate limits) может быть глобально отключена настройкой окружения.

---

## 4. База данных: транзакции, статистика и поиск (PostgreSQL)

Единая БД — **PostgreSQL** (рекомендуется с расширениями **`pg_trgm`** и **`TimescaleDB`**).

### 4.1. Финансовая целостность и защита от гонок
- **Пессимистические блокировки**: любые изменения `Wallet` / `InventoryStack` выполняются в SQL-транзакции с `SELECT ... FOR UPDATE`.
- **Защита от Deadlock**: при блокировке нескольких кошельков/складов строки всегда сортируются в строго детерминированном порядке по `id ASC`.
- **Защита на уровне схемы**: `CHECK (available >= 0 AND held >= 0)` на всех балансах и остатках.
- **Двойная запись**: каждая операция фиксируется в неизменяемой `ledger_transactions` + `ledger_entries`.

### 4.2. Статистика и графики (Time-Series / Rollups)
Вместо тяжёлых `GROUP BY` на каждый заход на главную используются 4 предагрегированные таблицы (поддерживаются воркером / `UPSERT` либо автоматически через `TimescaleDB` Continuous Aggregates):
- **`market_candles`** — свечи `OHLCV` + `fundamental_rate` (`1h`, `1d`) для `lightweight-charts`.
- **`macro_snapshots`** — суточные (`1 игровой месяц`) снимки `GDP`, `CPI`, `M0/M1/M2`, `Velocity`, `Gini`, `Demographics` по миру, странам и союзам (`Union`).
- **`account_net_worth_snapshots`** — суточная история капитала (`Net Worth` в `MLC`) по аккаунтам.
- **`asset_daily_stats`** — суточный оборот, `change_24h` и массивы спарклайнов.

Публичная сводка главной страницы кэшируется в памяти Rust (`moka`) на `30–60 сек`.

### 4.3. Центральный омни-поиск (`search_index`)
- Единая денормализованная таблица **`search_index`** только для **публичных** сущностей (`currency`, `account`, `blueprint`, `listing`, `security`, `union`, `post`).
- Два индекса GIN:
  - `tsvector('russian', ...)` с весами `A/B/C` — русская морфология для описаний и постов блогов;
  - `pg_trgm` (`gin_trgm_ops`) по `title` — поиск с опечатками, по подстроке и по тикерам (`KEK`, `MLC`).
- Обновляется в той же SQL-транзакции, что и основная сущность. Приватные данные (личные кошельки, переводы) ищутся отдельным запросом с фильтром `owner_id = $me`.

---

## 5. Фоновый воркер, Outbox и Webhooks

### 5.1. Идемпотентные игровые тики (`00:00 UTC` = `1 игровой месяц`)
- Таблица `game_calendar_ticks(game_month_id PRIMARY KEY, status, started_at, completed_at)` + PostgreSQL advisory lock гарантируют, что даже при рестарте или двух инстансах тик выполнится ровно один раз.
- Каждое начисление процентов, купона, списание подписки и начисление квот защищено уникальным ключом `(entity_id, game_month_id)`.

### 5.2. `Transactional Outbox` и безопасные Webhooks
Ни один внешний HTTP-вызов не выполняется внутри SQL-транзакции:
1. Внутри финансовой транзакции записывается событие в `outbox_events` (`payment.succeeded`, `payment.expired`, `allowance.revoked`, `swap.completed`, `rate.updated`).
2. **`membank-worker`** асинхронно вычитывает события и:
   - пушит рыночные обновления в GraphQL Subscriptions / SSE;
   - ставит задачи доставки вебхуков в `webhook_deliveries` с экспоненциальными ретраями (`10s → 1m → 5m → 30m → 2h`) и таймаутом `5 сек`.
3. **Подпись каждого webhook-запроса**:
   - `X-MemBank-Timestamp: <unix_ts>`
   - `X-MemBank-Signature: v1=<HMAC_SHA256(webhook_secret, "{ts}.{raw_body}")>`
   - В payload передаётся уникальный `event_id` (`UUIDv7`) для идемпотентности на стороне магазина.
4. **Защита от SSRF**:
   - Перед подключением резолвится IP-адрес `webhook_url` и жёстко блокируются все loopback, private и link-local диапазоны (`127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `::1`, `fc00::/7`); в production разрешён только `https://`.
5. **Инструменты разработчика**: хранение истории последних доставок, кнопка «Тестовый webhook» и ручной повтор (Retry).

---

## 6. Администрирование, RBAC и аудит

Главный принцип администрирования финансового ядра — **отсутствие ручных правок балансов в обход двойной бухгалтерии** и полная прозрачность системных решений.

### 6.1. Роли в JWT (RBAC)
Административные роли приходят в JWT с Auth-сервера (рядом с `Entitlements`) и проверяются guard-слоем в `async-graphql` / REST:
- **`Moderator`** — модерация `Photo`/блогов, арбитраж `ServiceContract`, блокировка недобросовестных `MerchantConfig` (ботов/магазинов), временная заморозка подозрительных кошельков.
- **`Regulator` (ЦБ / ГМ)** — управление `Setting`, каталогом (`Category`, `BlueprintItem`), месторождениями (`ResourceNode`), `StateDemographics`, лицензиями банков (`BankProfile`) и `circuit breaker` при ЧП на рынке.
- **`SuperAdmin` (Ops)** — операционные команды `membank-worker` (перепрогон тика, разбор DLQ вебхуков, переиндексация `search_index`, аудит бухгалтерии).

### 6.2. Неизменяемый аудит (`admin_audit_log`) и публичная прозрачность
- Каждое административное действие фиксируется в таблице `admin_audit_log` (`actor_id`, `role`, `action`, `target_id`, `diff_json`, `reason`, `created_at`) в **той же** SQL-транзакции.
- Любые компенсации/коррекции средств проводятся только через сбалансированную `LedgerTransaction` с контрагентом `AccountId::SYSTEM`.
- Экономически значимые системные действия (эмиссия/сжигание `MLC`, изменение `Setting`, создание месторождений, санкции ЦБ) публикуются в открытой ленте прозрачности НБМ.

### 6.3. Инструменты управления и наблюдаемость (Podman Quadlets)
- **Веб-админка (`/admin`)** — встроенный раздел основного фронтенда поверх того же `/graphql` API (дашборд здоровья экономики, `Setting`, каталог мира, надзор за банками/резервами, модерация и `admin_audit_log`).
- **Операционный CLI (`podman exec membank-worker ...`)**:
  - `audit-ledger` — проверка инварианта `SUM(debit) == SUM(credit)` и сверка балансов;
  - `tick-monthly --month <id>` — аварийный догон тика;
  - `dlq list` / `dlq retry <id>` — работа с упавшими вебхуками;
  - `reindex-search` — пересборка `search_index`.
- **Наблюдаемость и бэкапы**: JSON-логи (`tracing`) в `journald` через Quadlets, алерты в Telegram на сбой тика `00:00 UTC` / расхождение аудита / `BankInsolvencyDeclared` и ежедневный `pg_dump` по `systemd-timer` перед `00:00 UTC`.
