use axum::http::HeaderMap;
use membank_application::entitlements::AccountEntitlements;
use membank_domain::value::account_id::{
  AccountId,
  AppClientId,
};

use crate::error::ApiError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminRole
{
  Moderator,
  Regulator,
  SuperAdmin,
}

/// Аутентифицированный субъект (извлекается из проверенного JWT Auth-сервера или dev-заголовка).
#[derive(Debug, Clone)]
pub struct AuthenticatedUser
{
  pub account_id: AccountId,
  pub entitlements: AccountEntitlements,
  pub admin_role: Option<AdminRole>,
}

/// Аутентификация стороннего приложения/бота (`client_id` + обязательный `Idempotency-Key`).
#[derive(Debug, Clone)]
pub struct AppRequestContext
{
  pub app_id: AppClientId,
  pub idempotency_key: String,
}

/// Извлечь контекст пользователя.
/// В production здесь подключается локальная проверка Ed25519/RS256 JWT по кэшированному JWKS Auth-сервера;
/// dev-заголовок `X-Dev-Account-Id` работает только при явном `ALLOW_DEV_AUTH=true`.
pub fn extract_user(headers: &HeaderMap,
                    allow_dev_auth: bool)
                    -> Result<AuthenticatedUser, ApiError>
{
  if allow_dev_auth
     && let Some(raw_id) = headers.get("x-dev-account-id")
                                  .and_then(|v| v.to_str().ok())
  {
    let id: i64 = raw_id.trim()
                        .parse()
                        .map_err(|_| ApiError::unauthorized("invalid X-Dev-Account-Id header"))?;
    let admin_role = headers.get("x-dev-admin-role")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|r| {
                              match r.trim().to_ascii_lowercase().as_str()
                              {
                                "moderator" => Some(AdminRole::Moderator),
                                "regulator" => Some(AdminRole::Regulator),
                                "superadmin" => Some(AdminRole::SuperAdmin),
                                _ => None,
                              }
                            });
    return Ok(AuthenticatedUser { account_id: AccountId(id),
                                  entitlements: AccountEntitlements::free(),
                                  admin_role });
  }

  Err(ApiError::unauthorized("missing or invalid Bearer JWT (configure JWKS verifier or enable ALLOW_DEV_AUTH for local dev)"))
}

/// Извлечь идентификатор стороннего приложения и обязательный `Idempotency-Key` для платёжного REST API.
pub fn extract_app_context(headers: &HeaderMap,
                           allow_dev_auth: bool)
                           -> Result<AppRequestContext, ApiError>
{
  let idempotency_key =
    headers.get("idempotency-key")
           .and_then(|v| v.to_str().ok())
           .map(str::trim)
           .filter(|s| !s.is_empty())
           .ok_or_else(|| ApiError::bad_request("Idempotency-Key header is required"))?
           .to_string();

  if allow_dev_auth && let Some(raw_app) = headers.get("x-dev-app-id").and_then(|v| v.to_str().ok())
  {
    let app_id = AppClientId::try_from(raw_app)
      .map_err(|e| ApiError::bad_request(format!("invalid app id: {e}")))?;
    return Ok(AppRequestContext { app_id,
                                  idempotency_key });
  }

  Err(ApiError::unauthorized("missing or invalid app Bearer token"))
}
