use axum::{
  Json,
  http::StatusCode,
  response::{
    IntoResponse,
    Response,
  },
};
use membank_application::error::AppError;
use membank_datatransferobjects::ErrorResponse;
use membank_domain::entity::economic::{
  allowance::AllowanceError,
  wallet::WalletError,
};

#[derive(Debug)]
pub struct ApiError
{
  pub status: StatusCode,
  pub code: String,
  pub message: String,
}

impl ApiError
{
  pub fn bad_request(message: impl Into<String>) -> Self
  {
    Self { status: StatusCode::BAD_REQUEST,
           code: "bad_request".to_string(),
           message: message.into() }
  }

  pub fn unauthorized(message: impl Into<String>) -> Self
  {
    Self { status: StatusCode::UNAUTHORIZED,
           code: "unauthorized".to_string(),
           message: message.into() }
  }
}

impl From<AppError> for ApiError
{
  fn from(err: AppError) -> Self
  {
    let (status, code) = match &err
    {
      AppError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
      AppError::Unauthorized(_) => (StatusCode::FORBIDDEN, "forbidden"),
      AppError::Validation(_) => (StatusCode::BAD_REQUEST, "validation_error"),
      AppError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
      AppError::Wallet(WalletError::InsufficientFunds { .. })
      | AppError::Wallet(WalletError::InsufficientHeldFunds { .. }) =>
      {
        (StatusCode::PAYMENT_REQUIRED, "insufficient_funds")
      }
      AppError::Allowance(AllowanceError::ExceedsPerTxLimit { .. })
      | AppError::Allowance(AllowanceError::ExceedsPeriodLimit { .. })
      | AppError::Allowance(AllowanceError::ExceedsTotalCap { .. }) =>
      {
        (StatusCode::PAYMENT_REQUIRED, "allowance_limit_exceeded")
      }
      AppError::Repository(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
      _ => (StatusCode::UNPROCESSABLE_ENTITY, "domain_rule_violation"),
    };

    Self { status,
           code: code.to_string(),
           message: err.to_string() }
  }
}

impl IntoResponse for ApiError
{
  fn into_response(self) -> Response
  {
    let body = Json(ErrorResponse { code: self.code,
                                    message: self.message });
    (self.status, body).into_response()
  }
}
