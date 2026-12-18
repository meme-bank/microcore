use async_graphql::{
  Context,
  EmptySubscription,
  Object,
  Result as GqlResult,
  Schema,
  SimpleObject,
};
use membank_application::{
  ports::{
    SystemClock,
    TransactionContext,
    UnitOfWork,
  },
  service::{
    crafting_service::{
      CompleteCraftCommand,
      CraftingService,
      StartCraftCommand,
    },
    exchange_service::{
      AmmCurrencySwapCommand,
      ExchangeService,
    },
    transfer_service::{
      TransferCommand,
      TransferService,
    },
  },
};
use membank_data::{
  PgSearchRepository,
  PgUnitOfWork,
};
use membank_domain::{
  entity::{
    economic::{
      transfer_note::TransferNoteType,
      wallet::WalletId,
    },
    exchange::liquidity_pool::PoolId,
    trading::craft_job::CraftJobId,
  },
  value::{
    account_id::AccountId,
    asset::{
      BlueprintId,
      ItemInstanceId,
    },
    currency_code::CurrencyCode,
    money::Money,
  },
};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::auth::AuthenticatedUser;

pub type AppSchema = Schema<QueryRoot, MutationRoot, EmptySubscription>;

#[derive(Clone)]
pub struct GraphqlDeps
{
  pub uow: PgUnitOfWork,
  pub search: PgSearchRepository,
}

#[derive(SimpleObject)]
pub struct GqlMe
{
  pub account_id: i64,
  pub tier: String,
  pub max_wallets: i32,
  pub admin_role: Option<String>,
}

#[derive(SimpleObject)]
pub struct GqlSearchHit
{
  pub entity_type: String,
  pub entity_id: String,
  pub title: String,
  pub subtitle: Option<String>,
  pub icon_id: Option<Uuid>,
  pub score: f64,
}

#[derive(SimpleObject)]
pub struct GqlCurrency
{
  pub code: String,
  pub name: String,
  pub issuer_id: i64,
  pub exchange_rate_to_leuro: Decimal,
  pub fundamental_rate_to_leuro: Option<Decimal>,
  pub total_supply: Decimal,
}

#[derive(SimpleObject)]
pub struct GqlTransferReceipt
{
  pub ledger_tx_id: Uuid,
  pub net_transferred: Decimal,
  pub tax_withheld: Decimal,
  pub currency_code: String,
}

#[derive(SimpleObject)]
pub struct GqlSwapQuote
{
  pub amount_in: Decimal,
  pub fee_amount: Decimal,
  pub amount_out: Decimal,
  pub effective_price: Decimal,
}

pub struct QueryRoot;

#[Object]
impl QueryRoot
{
  async fn api_version(&self) -> &'static str { "microcore-v0.1" }

  /// Текущий авторизованный пользователь, его `Entitlements` и административная роль (для `/admin`).
  async fn me(&self, ctx: &Context<'_>) -> Option<GqlMe>
  {
    ctx.data::<AuthenticatedUser>().ok().map(|u| {
                                          GqlMe { account_id: u.account_id.0,
                                                  tier: format!("{:?}", u.entitlements.tier),
                                                  max_wallets: u.entitlements.max_wallets()
                                                               as i32,
                                                  admin_role: u.admin_role
                                                               .map(|r| format!("{r:?}")) }
                                        })
  }

  /// Омни-поиск по публичным сущностям (валюты, аккаунты, товары, акции, посты).
  async fn search(&self,
                  ctx: &Context<'_>,
                  query: String,
                  entity_types: Option<Vec<String>>,
                  limit: Option<i64>)
                  -> GqlResult<Vec<GqlSearchHit>>
  {
    let deps = ctx.data::<GraphqlDeps>()?;
    let hits = deps.search
                   .search(&query, entity_types.as_deref(), limit.unwrap_or(15))
                   .await?;
    Ok(hits.into_iter()
           .map(|h| {
             GqlSearchHit { entity_type: h.entity_type,
                            entity_id: h.entity_id,
                            title: h.title,
                            subtitle: h.subtitle,
                            icon_id: h.icon_id,
                            score: h.score }
           })
           .collect())
  }

  /// Получить информацию о валюте, её официальном и фундаментальном курсе к Левро (`MLC`).
  async fn currency(&self, ctx: &Context<'_>, code: String) -> GqlResult<Option<GqlCurrency>>
  {
    let deps = ctx.data::<GraphqlDeps>()?;
    let parsed = CurrencyCode::try_from(code)?;
    let mut tx = deps.uow.begin().await?;
    let currency = tx.get_currency(&parsed).await?;
    Ok(currency.map(|c| {
                 GqlCurrency { code: c.code.as_str().to_string(),
                               name: c.name,
                               issuer_id: c.issuer_id.0,
                               exchange_rate_to_leuro: c.exchange_rate_to_leuro,
                               fundamental_rate_to_leuro: c.fundamental_rate_to_leuro,
                               total_supply: c.total_supply }
               }))
  }
}

pub struct MutationRoot;

#[Object]
impl MutationRoot
{
  /// Перевод между кошельками с опциональным автоматическим удержанием `SalesTax`.
  #[allow(clippy::too_many_arguments)]
  async fn transfer(&self,
                    ctx: &Context<'_>,
                    sender_wallet_id: Uuid,
                    receiver_wallet_id: Uuid,
                    amount: Decimal,
                    currency_code: String,
                    tax_jurisdiction_id: Option<i64>,
                    treasury_wallet_id: Option<Uuid>,
                    description: Option<String>)
                    -> GqlResult<GqlTransferReceipt>
  {
    let user = ctx.data::<AuthenticatedUser>()
                  .map_err(|_| "authentication required")?;
    let deps = ctx.data::<GraphqlDeps>()?;
    let code = CurrencyCode::try_from(currency_code)?;

    let svc = TransferService::new(deps.uow.clone(), SystemClock);
    let receipt =
      svc.transfer(TransferCommand { actor_id: user.account_id,
                                     sender_wallet_id: WalletId(sender_wallet_id),
                                     receiver_wallet_id: WalletId(receiver_wallet_id),
                                     amount: Money::new_positive(amount, code)?,
                                     note_type: TransferNoteType::Personal,
                                     tax_jurisdiction_id: tax_jurisdiction_id.map(AccountId),
                                     treasury_wallet_id: treasury_wallet_id.map(WalletId),
                                     description })
         .await?;

    Ok(GqlTransferReceipt { ledger_tx_id: receipt.ledger_tx_id.0,
                            net_transferred: receipt.net_transferred.amount,
                            tax_withheld: receipt.tax_withheld.amount,
                            currency_code: receipt.net_transferred
                                                  .currency_code
                                                  .as_str()
                                                  .to_string() })
  }

  /// Мгновенный обмен валюты через AMM-пул ликвидности (`x * y = k`).
  async fn swap_in_pool(&self,
                        ctx: &Context<'_>,
                        pool_id: Uuid,
                        input_wallet_id: Uuid,
                        output_wallet_id: Uuid,
                        amount_in: Decimal,
                        min_amount_out: Decimal)
                        -> GqlResult<GqlSwapQuote>
  {
    let user = ctx.data::<AuthenticatedUser>()
                  .map_err(|_| "authentication required")?;
    let deps = ctx.data::<GraphqlDeps>()?;

    let svc = ExchangeService::new(deps.uow.clone(), SystemClock);
    let quote = svc.swap_currency_in_pool(AmmCurrencySwapCommand { trader_id: user.account_id,
                                                                   pool_id: PoolId(pool_id),
                                                                   input_wallet_id:
                                                                     WalletId(input_wallet_id),
                                                                   output_wallet_id:
                                                                     WalletId(output_wallet_id),
                                                                   amount_in,
                                                                   min_amount_out })
                   .await?;

    Ok(GqlSwapQuote { amount_in: quote.amount_in,
                      fee_amount: quote.fee_amount,
                      amount_out: quote.amount_out,
                      effective_price: quote.effective_price })
  }

  /// Запустить пакетный крафт (`CraftJob`).
  async fn start_craft(&self,
                       ctx: &Context<'_>,
                       blueprint_id: Uuid,
                       batch_count: u32,
                       station_instance_id: Option<Uuid>,
                       producer_royalty_wallet_id: Option<Uuid>)
                       -> GqlResult<Uuid>
  {
    let user = ctx.data::<AuthenticatedUser>()
                  .map_err(|_| "authentication required")?;
    let deps = ctx.data::<GraphqlDeps>()?;

    let svc = CraftingService::new(deps.uow.clone(), SystemClock);
    let job = svc.start_craft(StartCraftCommand { producer_id: user.account_id,
                                                  blueprint_id: BlueprintId(blueprint_id),
                                                  batch_count,
                                                  station_instance_id:
                                                    station_instance_id.map(ItemInstanceId),
                                                  producer_royalty_wallet_id:
                                                    producer_royalty_wallet_id.map(WalletId) })
                 .await?;

    Ok(job.id.0)
  }

  /// Забрать результат готового крафта (`Lazy Claim`).
  async fn complete_craft(&self,
                          ctx: &Context<'_>,
                          job_id: Uuid,
                          producer_royalty_wallet_id: Option<Uuid>,
                          patent_owner_wallet_id: Option<Uuid>)
                          -> GqlResult<Uuid>
  {
    let _user = ctx.data::<AuthenticatedUser>()
                   .map_err(|_| "authentication required")?;
    let deps = ctx.data::<GraphqlDeps>()?;

    let svc = CraftingService::new(deps.uow.clone(), SystemClock);
    let res = svc.complete_craft(CompleteCraftCommand { job_id: CraftJobId(job_id),
                                                        producer_royalty_wallet_id:
                                                          producer_royalty_wallet_id.map(WalletId),
                                                        patent_owner_wallet_id:
                                                          patent_owner_wallet_id.map(WalletId) })
                 .await?;

    Ok(res.job_id.0)
  }
}

/// Построить GraphQL-схему с обязательными лимитами глубины (`8`) и сложности (`150`) против DoS.
pub fn build_schema(deps: GraphqlDeps) -> AppSchema
{
  Schema::build(QueryRoot, MutationRoot, EmptySubscription).data(deps)
                                                           .limit_depth(8)
                                                           .limit_complexity(150)
                                                           .finish()
}
