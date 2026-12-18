use chrono::{
  DateTime,
  Utc,
};
use membank_domain::entity::economic::payment_intent::CaptureMode;
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse
{
  pub status: &'static str,
  pub service: &'static str,
  pub database_ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse
{
  pub code: String,
  pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SearchQuery
{
  pub q: String,
  pub entity_type: Option<String>,
  pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHitDto
{
  pub entity_type: String,
  pub entity_id: String,
  pub title: String,
  pub subtitle: Option<String>,
  pub icon_id: Option<Uuid>,
  pub score: f64,
}

/// Запрос стороннего бота/сервиса на делегированное списание с автокошелька по `SpendingAllowance`.
#[derive(Debug, Clone, Deserialize)]
pub struct DelegatedDebitRequest
{
  pub allowance_id: Uuid,
  pub recipient_wallet_id: Uuid,
  pub amount: Decimal,
  pub currency_code: String,
  pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegatedDebitResponse
{
  pub ledger_tx_id: Uuid,
  pub allowance_id: Uuid,
  pub amount: Decimal,
  pub currency_code: String,
  pub remaining_period_limit: Decimal,
  pub replayed: bool,
}

/// Запрос интернет-магазина на создание инвойса `PaymentIntent` («Оплатить через НБМ»).
#[derive(Debug, Clone, Deserialize)]
pub struct CreatePaymentIntentRequest
{
  pub merchant_id: i64,
  pub amount: Decimal,
  pub currency_code: String,
  pub capture_mode: CaptureMode,
  pub description: Option<String>,
  pub expires_in_minutes: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentIntentResponse
{
  pub id: Uuid,
  pub app_id: String,
  pub merchant_id: i64,
  pub capture_mode: CaptureMode,
  pub idempotency_key: String,
  pub description: Option<String>,
  pub created_at: DateTime<Utc>,
  pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PayIntentRequest
{
  pub payer_wallet_id: Uuid,
  pub merchant_wallet_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthorizeIntentHoldRequest
{
  pub payer_wallet_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentCompletedResponse
{
  pub ledger_tx_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldAuthorizedResponse
{
  pub hold_id: Uuid,
}
