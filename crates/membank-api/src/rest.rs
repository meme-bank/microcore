use axum::{
  Json,
  Router,
  extract::{
    Path,
    Query,
    State,
  },
  http::HeaderMap,
  routing::{
    get,
    post,
  },
};
use chrono::{
  Duration,
  Utc,
};
use membank_application::{
  ports::SystemClock,
  service::payment_service::{
    CreatePaymentIntentCommand,
    DelegatedDebitCommand,
    PaymentService,
  },
};
use membank_datatransferobjects::{
  AuthorizeIntentHoldRequest,
  CreatePaymentIntentRequest,
  DelegatedDebitRequest,
  DelegatedDebitResponse,
  HealthResponse,
  HoldAuthorizedResponse,
  PayIntentRequest,
  PaymentCompletedResponse,
  PaymentIntentResponse,
  SearchHitDto,
  SearchQuery,
};
use membank_domain::{
  entity::economic::{
    allowance::AllowanceId,
    payment_intent::PaymentIntentId,
    wallet::WalletId,
  },
  value::{
    account_id::AccountId,
    asset::AssetLot,
    currency_code::CurrencyCode,
    money::Money,
  },
};
use uuid::Uuid;

use crate::{
  AppState,
  auth::{
    extract_app_context,
    extract_user,
  },
  error::ApiError,
};

pub fn rest_router() -> Router<AppState>
{
  Router::new()
    .route("/healthz", get(healthz))
    .route("/api/v1/search", get(search))
    .route("/api/v1/payments/allowance-debit", post(allowance_debit))
    .route("/api/v1/payments/intents", post(create_payment_intent))
    .route("/api/v1/payments/intents/{id}/pay", post(pay_intent_immediate))
    .route("/api/v1/payments/intents/{id}/authorize-hold",
           post(authorize_intent_hold))
    .route("/api/v1/payments/intents/{id}/capture", post(capture_intent_hold))
}

async fn healthz(State(state): State<AppState>) -> Json<HealthResponse>
{
  let db_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
    .fetch_one(state.uow.pool())
    .await
    .is_ok();

  Json(HealthResponse { status: if db_ok { "ok" } else { "degraded" },
                        service: "membank-api",
                        database_ok: db_ok })
}

async fn search(State(state): State<AppState>,
                Query(params): Query<SearchQuery>)
                -> Result<Json<Vec<SearchHitDto>>, ApiError>
{
  let filter = params.entity_type.map(|t| vec![t]);
  let hits = state.search
                  .search(&params.q, filter.as_deref(), params.limit.unwrap_or(15))
                  .await?;
  Ok(Json(hits.into_iter()
              .map(|h| SearchHitDto { entity_type: h.entity_type,
                                      entity_id: h.entity_id,
                                      title: h.title,
                                      subtitle: h.subtitle,
                                      icon_id: h.icon_id,
                                      score: h.score })
              .collect()))
}

async fn allowance_debit(State(state): State<AppState>,
                         headers: HeaderMap,
                         Json(req): Json<DelegatedDebitRequest>)
                         -> Result<Json<DelegatedDebitResponse>, ApiError>
{
  let app_ctx = extract_app_context(&headers, state.allow_dev_auth)?;
  let code = CurrencyCode::try_from(req.currency_code)
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
  let money = Money::new_positive(req.amount, code)
    .map_err(|e| ApiError::bad_request(e.to_string()))?;

  let svc = PaymentService::new(state.uow.clone(), SystemClock);
  let receipt = svc.debit_via_allowance(DelegatedDebitCommand { app_id: app_ctx.app_id,
                                                                allowance_id:
                                                                  AllowanceId(req.allowance_id),
                                                                recipient_wallet_id:
                                                                  WalletId(req.recipient_wallet_id),
                                                                amount: money,
                                                                idempotency_key:
                                                                  app_ctx.idempotency_key,
                                                                description: req.description })
                   .await?;

  Ok(Json(DelegatedDebitResponse { ledger_tx_id: receipt.ledger_tx_id.0,
                                   allowance_id: receipt.allowance_id.0,
                                   amount: receipt.charged.amount,
                                   currency_code: receipt.charged
                                                         .currency_code
                                                         .as_str()
                                                         .to_string(),
                                   remaining_period_limit: receipt.remaining_period_limit,
                                   replayed: receipt.replayed }))
}

async fn create_payment_intent(State(state): State<AppState>,
                               headers: HeaderMap,
                               Json(req): Json<CreatePaymentIntentRequest>)
                               -> Result<Json<PaymentIntentResponse>, ApiError>
{
  let app_ctx = extract_app_context(&headers, state.allow_dev_auth)?;
  let code = CurrencyCode::try_from(req.currency_code)
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
  let money = Money::new_positive(req.amount, code)
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
  let lot = AssetLot::money(money).map_err(|e| ApiError::bad_request(e.to_string()))?;
  let ttl_minutes = req.expires_in_minutes.unwrap_or(30).clamp(1, 1440);

  let svc = PaymentService::new(state.uow.clone(), SystemClock);
  let intent = svc.create_payment_intent(CreatePaymentIntentCommand { app_id: app_ctx.app_id,
                                                                      merchant_id:
                                                                        AccountId(req.merchant_id),
                                                                      lot,
                                                                      capture_mode:
                                                                        req.capture_mode,
                                                                      idempotency_key:
                                                                        app_ctx.idempotency_key,
                                                                      description: req.description,
                                                                      expires_at:
                                                                        Utc::now()
                                                                        + Duration::minutes(ttl_minutes) })
                  .await?;

  Ok(Json(PaymentIntentResponse { id: intent.id.0,
                                  app_id: intent.app_id.as_str().to_string(),
                                  merchant_id: intent.merchant_id.0,
                                  capture_mode: intent.capture_mode,
                                  idempotency_key: intent.idempotency_key,
                                  description: intent.description,
                                  created_at: intent.created_at,
                                  expires_at: intent.expires_at }))
}

async fn pay_intent_immediate(State(state): State<AppState>,
                              Path(id): Path<Uuid>,
                              headers: HeaderMap,
                              Json(req): Json<PayIntentRequest>)
                              -> Result<Json<PaymentCompletedResponse>, ApiError>
{
  let user = extract_user(&headers, state.allow_dev_auth)?;
  let svc = PaymentService::new(state.uow.clone(), SystemClock);
  let tx_id = svc.pay_intent_immediate(PaymentIntentId(id),
                                       user.account_id,
                                       WalletId(req.payer_wallet_id),
                                       WalletId(req.merchant_wallet_id))
                 .await?;

  Ok(Json(PaymentCompletedResponse { ledger_tx_id: tx_id.0 }))
}

async fn authorize_intent_hold(State(state): State<AppState>,
                               Path(id): Path<Uuid>,
                               headers: HeaderMap,
                               Json(req): Json<AuthorizeIntentHoldRequest>)
                               -> Result<Json<HoldAuthorizedResponse>, ApiError>
{
  let user = extract_user(&headers, state.allow_dev_auth)?;
  let svc = PaymentService::new(state.uow.clone(), SystemClock);
  let hold = svc.authorize_intent_hold(PaymentIntentId(id),
                                       user.account_id,
                                       WalletId(req.payer_wallet_id))
                .await?;

  Ok(Json(HoldAuthorizedResponse { hold_id: hold.id.0 }))
}

async fn capture_intent_hold(State(state): State<AppState>,
                             Path(id): Path<Uuid>,
                             headers: HeaderMap,
                             Json(req): Json<PayIntentRequest>)
                             -> Result<Json<PaymentCompletedResponse>, ApiError>
{
  let app_ctx = extract_app_context(&headers, state.allow_dev_auth)?;
  let svc = PaymentService::new(state.uow.clone(), SystemClock);
  let tx_id = svc.capture_intent_hold(PaymentIntentId(id),
                                      &app_ctx.app_id,
                                      WalletId(req.payer_wallet_id),
                                      WalletId(req.merchant_wallet_id))
                 .await?;

  Ok(Json(PaymentCompletedResponse { ledger_tx_id: tx_id.0 }))
}
