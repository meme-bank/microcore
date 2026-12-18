use chrono::{
  DateTime,
  Utc,
};
use membank_application::{
  error::AppError,
  events::{
    OutboxEventId,
    OutboxEventKind,
  },
};
use membank_domain::value::account_id::AppClientId;
use sqlx::{
  PgPool,
  Row,
  types::Json,
};
use uuid::Uuid;

fn db_err(e: sqlx::Error) -> AppError { AppError::Repository(e.to_string()) }

/// Событие Outbox, атомарно захваченное воркером `membank-worker` с lease-блокировкой.
#[derive(Debug, Clone)]
pub struct ClaimedOutboxEvent
{
  pub id: OutboxEventId,
  pub kind: OutboxEventKind,
  pub target_app_id: Option<AppClientId>,
  pub attempts: i32,
  pub created_at: DateTime<Utc>,
}

/// Очередь `Transactional Outbox` на PostgreSQL (`FOR UPDATE SKIP LOCKED` + lease recovery + DLQ)
/// для асинхронной доставки HMAC-вебхуков и live-событий из контейнера `membank-worker`.
#[derive(Clone)]
pub struct PgOutboxQueue
{
  pool: PgPool,
}

impl PgOutboxQueue
{
  pub fn new(pool: PgPool) -> Self { Self { pool } }

  /// Захватить пачку готовых событий без гонок между несколькими воркерами (`FOR UPDATE SKIP LOCKED`).
  pub async fn claim_pending_batch(&self,
                                   worker_id: &str,
                                   batch_size: i64,
                                   lease_seconds: i64)
                                   -> Result<Vec<ClaimedOutboxEvent>, AppError>
  {
    let rows = sqlx::query(
                           "UPDATE outbox_events \
       SET status = 'processing', \
           locked_by = $1, \
           lease_expires_at = now() + ($2 || ' seconds')::interval, \
           attempts = attempts + 1 \
       WHERE id IN ( \
         SELECT id FROM outbox_events \
         WHERE status = 'pending' AND next_retry_at <= now() \
         ORDER BY next_retry_at ASC \
         LIMIT $3 \
         FOR UPDATE SKIP LOCKED \
       ) \
       RETURNING id, kind_json, target_app_id, attempts, created_at",
    ).bind(worker_id)
               .bind(lease_seconds)
               .bind(batch_size.clamp(1, 200))
               .fetch_all(&self.pool)
               .await
               .map_err(db_err)?;

    let mut claimed = Vec::with_capacity(rows.len());
    for row in rows
    {
      let kind: Json<OutboxEventKind> = row.try_get("kind_json").map_err(db_err)?;
      let app_raw: Option<String> = row.try_get("target_app_id").map_err(db_err)?;
      let target_app_id = app_raw.map(AppClientId::try_from)
                                 .transpose()
                                 .map_err(|e| AppError::Repository(e.to_string()))?;

      claimed.push(ClaimedOutboxEvent { id: OutboxEventId(row.try_get("id").map_err(db_err)?),
                                        kind: kind.0,
                                        target_app_id,
                                        attempts: row.try_get("attempts").map_err(db_err)?,
                                        created_at: row.try_get("created_at")
                                                       .map_err(db_err)? });
    }
    Ok(claimed)
  }

  /// Пометить событие успешно доставленным.
  pub async fn mark_delivered(&self, event_id: OutboxEventId) -> Result<(), AppError>
  {
    sqlx::query(
                "UPDATE outbox_events \
       SET status = 'delivered', locked_by = NULL, lease_expires_at = NULL \
       WHERE id = $1",
    ).bind(event_id.0)
     .execute(&self.pool)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  /// Запланировать повторную попытку доставки или перевести событие в `dead_letter` (DLQ).
  pub async fn schedule_retry_or_dlq(&self,
                                     event_id: OutboxEventId,
                                     next_retry_at: DateTime<Utc>,
                                     error_message: &str,
                                     max_attempts: i32)
                                     -> Result<(), AppError>
  {
    sqlx::query(
                "UPDATE outbox_events \
       SET status = CASE WHEN attempts >= $2 THEN 'dead_letter' ELSE 'pending' END, \
           next_retry_at = $3, \
           last_error = $4, \
           locked_by = NULL, \
           lease_expires_at = NULL \
       WHERE id = $1",
    ).bind(event_id.0)
     .bind(max_attempts)
     .bind(next_retry_at)
     .bind(error_message)
     .execute(&self.pool)
     .await
     .map_err(db_err)?;
    Ok(())
  }

  /// Вернуть в `pending` зависшие задачи, у которых истёк `lease_expires_at` (после аварийного падения воркера).
  pub async fn reclaim_stale_leases(&self, max_attempts: i32) -> Result<u64, AppError>
  {
    let res = sqlx::query(
                          "UPDATE outbox_events \
       SET status = CASE WHEN attempts >= $1 THEN 'dead_letter' ELSE 'pending' END, \
           locked_by = NULL, \
           lease_expires_at = NULL \
       WHERE status = 'processing' AND lease_expires_at < now()",
    ).bind(max_attempts)
              .execute(&self.pool)
              .await
              .map_err(db_err)?;
    Ok(res.rows_affected())
  }

  /// Ручной перезапуск события из DLQ (для админки / CLI `membank-worker dlq retry <id>`).
  pub async fn retry_dead_letter(&self, event_id: Uuid) -> Result<bool, AppError>
  {
    let res = sqlx::query(
                          "UPDATE outbox_events \
       SET status = 'pending', attempts = 0, next_retry_at = now(), last_error = NULL \
       WHERE id = $1 AND status = 'dead_letter'",
    ).bind(event_id)
              .execute(&self.pool)
              .await
              .map_err(db_err)?;
    Ok(res.rows_affected() > 0)
  }
}
