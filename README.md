<p align="center">
  <img src="docs/images/icon.svg" alt="Octopus Project Logo" width="250" style="padding: 20px">
</p>

<div align="center">

[![License](https://img.shields.io/badge/license-AGPL--3.0-orange?style=for-the-badge)](LICENSE)
![Last Commit](https://img.shields.io/github/last-commit/meme-bank/microcore?style=for-the-badge)
![Repo Size](https://img.shields.io/github/repo-size/meme-bank/microcore?style=for-the-badge)
![Build Status](https://img.shields.io/github/check-runs/meme-bank/microcore/main?style=for-the-badge)

[![Мы ВКонтукле](https://img.shields.io/badge/Мы_ВКонтукле-4680C2?style=for-the-badge&logo=vk&logoColor=white)](https://vk.com/membank_mm)
[![Website](https://img.shields.io/badge/Сайтик-333333?style=for-the-badge&logo=link&logoColor=white)](https://membank.ru)

</div>

# <p align="center">Ядро НБМ (API, Rust — проект octopus-rs)</p>

<div align="center">

Исходный код ядра, то бишь API, Народного Банка Мемов, сердца экономики Мемного мира.

Кодовое название: `microcore`

</div>

## Технологический стек
| Место в проекте           | Технология                                                                                          |
| :------------------------ | :-------------------------------------------------------------------------------------------------- |
| **Язык программирования** | Rust (Edition 2024)                                                                                 |
| **Runtime**               | Теперь его нет                                                                                      |
| **API**                   | Гибрид: GraphQL (`async-graphql`) для фронтенда + REST/OpenAPI (`axum` + `utoipa`) для интеграций   |
| **База данных**           | PostgreSQL (`sqlx`, `pg_trgm` для омни-поиска, опционально `TimescaleDB` для графиков и свечей)     |
| **Авторизация**           | Отдельный SSO / OAuth2-сервер (проверка JWT через JWKS, единые `client_id` для экосистемы)          |
| **Архитектура**           | Модульный монолит (Hexagonal / Ports & Adapters) + контейнер `membank-worker` (Podman Quadlets)     |
| **Лицензия**              | GNU AGPLv3                                                                                          |

## Структура проекта (Workspace)

| Крейт | Назначение | Статус |
| :--- | :--- | :--- |
| [`membank-domain`](crates/membank-domain) | Чистая доменная модель экономики, бухгалтерии, обмена, производства, финансов и макростатистики | Готов (26 тестов) |
| [`membank-utils`](crates/membank-utils) | Общие утилиты (`UUIDv7` с UTC-меткой) | Готов |
| [`membank-application`](crates/membank-application) | Слой use-cases, `UnitOfWork`, трейты-порты, `Outbox`, `Entitlements` и все 7 сервисов | Готов (8 тестов) |
| [`membank-data`](crates/membank-data) | Репозитории PostgreSQL (`sqlx`), 4 SQL-миграции, `PgUnitOfWork`, `search_index` и `PgOutboxQueue` | Готов |
| [`membank-datatransferobjects`](crates/membank-datatransferobjects) | Контракты REST платёжного шлюза (`PaymentIntent`, `SpendingAllowance`, поиск) | Готов |
| [`membank-api`](crates/membank-api) | Stateless HTTP/WS-сервер (`axum`), `/graphql` (`async-graphql` с лимитами глубины/сложности) + `/api/v1/*` | Готов (MVP) |
| [`membank-worker`](crates/membank-worker) | Контейнер воркера: `LISTEN/NOTIFY` Outbox, HMAC-вебхуки + SSRF-защита, CLI (`migrate`, `audit-ledger`, `tick-monthly`, `dlq-retry`) | Готов (3 теста) |

## Чем RS версия отличается от обычной (на .NET)

RS версия отличается тем, что это ядро банка, переписанное на Rust. Главными преимуществами являются:

1. **Меньшее потребление ресурсов**. Проекты на Rust не требуют отдельного рантайма, как того требуют проекты, базирующиеся на платформе .NET. К тому же сам Rust пропагандирует zero-cost abstractions, то есть мы не должны платить своими ресурсами за абстракции, они трансформируются самим компилятором в такой же быстрый код, который мы бы написали сами вручную.
2. Кстати, **о скорости**. Сам Rust известен тем, что он мегабыстрый — точнее, проекты на нём более быстрые и оптимизированные как раз из-за этих zero-cost abstractions.
3. Большая лаконичность Rust'а и его **надёжность**. В таком языке, как Rust, который очень сильно завязан на типах (особенно если вспомнить об алгебраических типах `enum`), намного сложнее ошибиться. Также стоит вспомнить об отсутствии такой штуки, как `null` — его в Rust просто не существует, — а также о том, что нет конструкции `try/catch`. Вместо них есть алгебраические типы `Option` и `Result`. Благодаря этому намного легче писать надёжный код, так как сам язык к этому располагает.
4. Мне хочется просто научиться ему. Это тоже может сойти как причина.

Именно по этим причинам (их, на самом деле, больше) мне хочется и кажется релевантным переписать сей проект, который традиционно был на JS/TS или .NET, на Rust. Особенно учитывая, что это банк, хоть и игровой, а не реальный (мы же, всё-таки, реализма также хотим).

## !!! Предупреждение !!!

При публикациях форков не оставляйте, пожалуйста, секретных ключей и прочих штук, которые должны оставаться конфиденциальными. Используйте для этого переменные окружения, они же Environment Variables.

## Экономическая модель

- **Чистая песочница без NPC-инфляции:** все сделки, ордера, кредиты, вклады и инвестиции совершаются только реальными субъектами (гражданами, организациями, государствами и межгосударственными союзами). Все операции фиксируются двойной бухгалтерией (`LedgerTransaction`) и эскроу (`available` / `held`).
- **Базовая валюта и календарь:** расчётной базой выступает **Левро (`MLC`)**; `1 реальный день = 1 игровой месяц`, `12 реальных дней = 1 игровой год`.
- **Гибридное курсообразование:** 3 монетарных режима (`HybridFloating` с резервным якорем `ReserveVault` и мгновенным размытием при необеспеченной эмиссии `mint`, `CommodityBacked` / товарный стандарт и `ManagedPeg` с коридором и возможностью срыва привязки).
- **Универсальный обмен (`Exchangeable`):** валюты, сырьё, уникальные изнашиваемые станки, акции и облигации обмениваются через единое ядро — P2P-бартер (`DirectSwap`), витрины (`Listing`), аукционы (`Auction`), биржевой стакан (`OrderBook` с защитой от `wash trading`) и AMM-пулы ликвидности ($x \cdot y = k$).
- **Производство и услуги:** месторождения базового сырья с квотами и рентой, пакетный крафт (`CraftJob`) с износом и ремонтом станций (`ItemInstance`), авторские права (`Copyright`) с автоматическими роялти, контракты на услуги с эскроу и арбитражем (`ServiceContract`), регулярные подписки (`Subscription`).
- **Финансовый сектор и макроэкономика:** коммерческие банки с нормативом обязательного резервирования, депозиты, залоговые (с LTV-ликвидацией) и беззалоговые (со скорингом и автоарестом `Garnishment`) кредиты, акции с дивидендами/байбэком, облигации, налоги с отложенным вступлением, экономические профили межгосударственных союзов, макроиндикаторы (`GDP`, `CPI`, `M0/M1/M2`, `Gini`) и опциональная РП-демография.
- **Блоги и дайджесты:** макростатистика и события рынка напрямую питают новости и экономические сводки.

### Интеграция для сторонних разработчиков (боты и интернет-магазины)
- **`PaymentIntent` («Оплатить через НБМ»):** разовые платежи и эскроу-удержания с асинхронными **HMAC-SHA256 Webhooks** (через `Transactional Outbox` с ретраями и защитой от SSRF).
- **Автокошельки и `SpendingAllowance`:** выделенные операционные кошельки с лимитированными мандатами для ботов и игровых серверов (лимит на операцию/период, фиксированный получатель, обязательный `Idempotency-Key`, мгновенный отзыв в один клик).

### Документация проекта
- [Системная архитектура `microcore`](docs/architecture.md) — workspace, GraphQL + REST, SSO/OAuth2, PostgreSQL/TimescaleDB, `search_index`, Outbox и Webhooks.
- [Обзор экономической модели](docs/economy/README.md) — циклы денег и ресурсов (`Faucets & Sinks`), матрица защиты от эксплойтов.
- [Активы (`Exchangeable`), бухгалтерия, обмен и платёжный API](docs/economy/assets-and-exchange.md).
- [Монетарная система, налоги, союзы и макроэкономика](docs/economy/monetary-system.md).
- [Производство, крафт, авторское право и услуги](docs/economy/production-and-trade.md).
- [Финансовый сектор (банки, депозиты, кредиты, акции, облигации)](docs/economy/financial-sector.md).
- [План развития `membank-domain`](docs/economy/domain-roadmap.md).

## Разработка и тесты

```bash
# Опционально: войти в Nix dev-окружение (из flake.nix)
nix develop

# Прогнать все unit и application тесты workspace
cargo test --workspace

# Прогнать live-интеграционные тесты против PostgreSQL (требуется DATABASE_URL)
DATABASE_URL=postgres://membank:pass@127.0.0.1:5432/membank \
  cargo test --package membank-data --test pg_integration -- --ignored --test-threads=1
DATABASE_URL=postgres://membank:pass@127.0.0.1:5432/membank \
  cargo test --package membank-api --test api_pg_integration -- --ignored --test-threads=1

# Проверить код линтером Clippy
cargo clippy --workspace --all-targets -- -D warnings
```

## Переменные окружения

Шаблон с комментариями лежит в [`.env.example`](.env.example).

### Обязательные

| Переменная | Сервисы | Описание |
| :--- | :--- | :--- |
| `DATABASE_URL` | `membank-api`, `membank-worker`, PG-тесты | Строка подключения к PostgreSQL (`postgres://user:pass@host:5432/membank`). |

### Необязательные

| Переменная | Сервисы | По умолчанию | Описание |
| :--- | :--- | :--- | :--- |
| `RUST_LOG` | `membank-api`, `membank-worker` | `membank_api=info,tower_http=info` / `membank_worker=info` | Фильтр уровней логирования `tracing`. |
| `BIND_ADDR` | `membank-api` | `0.0.0.0:8080` | Адрес и порт HTTP/GraphQL-сервера. |
| `RUN_MIGRATIONS` | `membank-api` | `false` | Применять ли SQL-миграции при старте API (в проде предпочтительнее отдельный `membank-worker migrate`). |
| `ENABLE_GRAPHIQL` | `membank-api` | `true` | Включает GraphiQL на `GET /graphql` (в проде лучше `false`). |
| `ALLOW_DEV_AUTH` | `membank-api` | `false` | **Только dev:** разрешает заголовки `X-Dev-Account-Id`, `X-Dev-Admin-Role`, `X-Dev-App-Id` вместо JWT. В проде строго `false`. |
| `ALLOW_HTTP_WEBHOOKS_DEV` | `membank-worker` | `false` | **Только dev:** разрешает отправку вебхуков на `http://` (по умолчанию только `https://` + защита от SSRF). |

## Спасибы:

- Прошлые проекты-реализации Народного Банка Мемов (ранее Банка Мемного Социалистического Интернационала):

  - [Urtyom-Alyanov/bank_msi](https://github.com/Urtyom-Alyanov/bank_msi)

  - [Urtyom-Alyanov/pbm-project](https://github.com/Urtyom-Alyanov/pbm-project)

  - [Urtyom-Alyanov/nbm-1.1s](https://github.com/Urtyom-Alyanov/nbm-1.1s)

  - [Urtyom-Alyanov/octopus-bank](https://github.com/Urtyom-Alyanov/octopus-bank)

  - И потерянные навсегда версии...

- Системы Автоматизированной Бюрократии (они же бот-банки, боты-паспортисты):

  - [Urtyom-Alyanov/lovuschkinsk-bot](https://github.com/Urtyom-Alyanov/lovuschkinsk-bot)

  - [Urtyom-Alyanov/umsr-bot](https://github.com/Urtyom-Alyanov/umsr-bot)

- А также боты, созданные на всяких проприетарных платформах (Бот-банк 
  Гардернии, ранние версии бота Ловушкинского)

- И, конечно же, Торговой Мемной Лиге (ранее Банк Кекляндии)

  - [rival-politics/tml-classic](https://github.com/rival-politics/tml-classic)

  - Ну и, конечно же, новым банкам от этого же разработчика, которые тоже 
  утеряны и заброшены...

## AI политика

Использовать ИИ не запрещается и не порицается, сам проект написан наполовину с 
его использованием, но при этом и не одобряется, вся ответственность за код, 
что написан ИИ, за человеком, что закомитил или сделал pull request, в случае, 
если в авторстве коммита стоит ИИ. Отмечать код, написанный ИИ желательно, но
необязательно.

Если и пишите с помощью ИИ - пишите хотя бы в pull request, а не в issues.

## Лицензия

Этот проект распространяется под лицензией [GNU Affero General Public License 
v3.0 (GNU AGPLv3)](LICENSE). Согласно условиям, если вы используете это ПО для 
предоставления сетевых услуг (SaaS), вы обязаны предоставить исходный код своей 
версии пользователям.

Проще говоря: Пиздить разрешается, закрывать нельзя