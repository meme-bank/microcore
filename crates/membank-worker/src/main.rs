mod webhook;

use std::{
  env,
  time::Duration,
};

use chrono::{
  Duration as ChronoDuration,
  Utc,
};
use membank_data::{
  ClaimedOutboxEvent,
  PgOutboxQueue,
  run_migrations,
};
use reqwest::Client;
use sqlx::{
  PgPool,
  Row,
  postgres::{
    PgListener,
    PgPoolOptions,
  },
};
use tracing_subscriber::{
  EnvFilter,
  layer::SubscriberExt,
  util::SubscriberInitExt,
};
use uuid::Uuid;

use crate::webhook::{
  exponential_backoff_seconds,
  resolve_and_check_ssrf,
  sign_webhook_payload,
  validate_webhook_url,
};

const MONTHLY_TICK_ADVISORY_LOCK_KEY: i64 = 0x4D42_5449_434B_0001;
const MAX_OUTBOX_ATTEMPTS: i32 = 6;

async fn shutdown_signal()
{
  let ctrl_c = async {
    let _ = tokio::signal::ctrl_c().await;
  };

  #[cfg(unix)]
  let terminate = async {
    if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
      sig.recv().await;
    }
  };

  #[cfg(not(unix))]
  let terminate = std::future::pending::<()>();

  tokio::select! {
    () = ctrl_c => {},
    () = terminate => {},
  }
}

async fn deliver_event(pool: &PgPool,
                       http: &Client,
                       event: &ClaimedOutboxEvent,
                       allow_http_dev: bool)
                       -> Result<(), String>
{
  let Some(app_id) = &event.target_app_id
  else
  {
    // Внутреннее рыночное событие (не привязано к внешнему приложению) — считаем обработанным
    tracing::info!(event_id = %event.id.0, kind = ?event.kind, "processed internal outbox event");
    return Ok(());
  };

  let row = sqlx::query(
                        "SELECT webhook_url, webhook_secret_enc, is_active \
     FROM merchant_configs WHERE app_id = $1",
  ).bind(app_id.as_str())
            .fetch_optional(pool)
            .await
            .map_err(|e| format!("failed to load merchant_config: {e}"))?;

  let Some(row) = row
  else
  {
    tracing::debug!(app_id = %app_id, "no merchant_config found; skipping webhook");
    return Ok(());
  };

  let is_active: bool = row.try_get("is_active").unwrap_or(false);
  let webhook_url: Option<String> = row.try_get("webhook_url").unwrap_or(None);
  let webhook_secret: Option<String> = row.try_get("webhook_secret_enc").unwrap_or(None);

  if !is_active
  {
    return Ok(());
  }
  let (Some(raw_url), Some(secret)) = (webhook_url, webhook_secret)
  else
  {
    return Ok(());
  };

  let parsed = validate_webhook_url(&raw_url, allow_http_dev)?;
  resolve_and_check_ssrf(&parsed).await?;

  let payload = serde_json::json!({
    "event_id": event.id.0,
    "created_at": event.created_at,
    "data": event.kind,
  });
  let raw_body = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
  let ts = Utc::now().timestamp();
  let signature = sign_webhook_payload(&secret, ts, &raw_body);

  let started = std::time::Instant::now();
  let resp = http.post(parsed)
                 .header("Content-Type", "application/json")
                 .header("X-MemBank-Timestamp", ts.to_string())
                 .header("X-MemBank-Signature", signature)
                 .body(raw_body)
                 .send()
                 .await;

  let latency_ms = started.elapsed().as_millis() as i32;
  match resp
  {
    Ok(r) if r.status().is_success() =>
    {
      let status_code = i32::from(r.status().as_u16());
      let _ = record_delivery(pool,
                              event.id.0,
                              app_id.as_str(),
                              &raw_url,
                              event.attempts,
                              Some(status_code),
                              latency_ms,
                              None,
                              true).await;
      Ok(())
    }
    Ok(r) =>
    {
      let status_code = i32::from(r.status().as_u16());
      let excerpt = r.text()
                     .await
                     .unwrap_or_default()
                     .chars()
                     .take(256)
                     .collect::<String>();
      let _ = record_delivery(pool,
                              event.id.0,
                              app_id.as_str(),
                              &raw_url,
                              event.attempts,
                              Some(status_code),
                              latency_ms,
                              Some(&excerpt),
                              false).await;
      Err(format!("webhook HTTP {status_code}: {excerpt}"))
    }
    Err(e) =>
    {
      let msg = e.to_string();
      let _ = record_delivery(pool,
                              event.id.0,
                              app_id.as_str(),
                              &raw_url,
                              event.attempts,
                              None,
                              latency_ms,
                              Some(&msg),
                              false).await;
      Err(msg)
    }
  }
}

#[allow(clippy::too_many_arguments)]
async fn record_delivery(pool: &PgPool,
                         outbox_event_id: Uuid,
                         app_id: &str,
                         webhook_url: &str,
                         attempt_number: i32,
                         http_status: Option<i32>,
                         latency_ms: i32,
                         response_excerpt: Option<&str>,
                         succeeded: bool)
                         -> Result<(), sqlx::Error>
{
  sqlx::query(
              "INSERT INTO webhook_deliveries \
     (id, outbox_event_id, app_id, webhook_url, attempt_number, http_status, latency_ms, \
      response_excerpt, succeeded) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
  ).bind(Uuid::now_v7())
   .bind(outbox_event_id)
   .bind(app_id)
   .bind(webhook_url)
   .bind(attempt_number)
   .bind(http_status)
   .bind(latency_ms)
   .bind(response_excerpt)
   .bind(succeeded)
   .execute(pool)
   .await?;
  Ok(())
}

async fn run_daemon(pool: PgPool, allow_http_dev: bool)
{
  let worker_id = format!("worker-{}", Uuid::now_v7());
  let outbox = PgOutboxQueue::new(pool.clone());
  let http = Client::builder().timeout(Duration::from_secs(5))
                              .redirect(reqwest::redirect::Policy::none())
                              .build()
                              .expect("failed to build HTTP client");

  let mut listener = PgListener::connect_with(&pool).await
                                                    .expect("failed to start PgListener");
  listener.listen("outbox_new")
          .await
          .expect("failed to LISTEN outbox_new");

  let mut poll_tick = tokio::time::interval(Duration::from_secs(5));
  let mut lease_reaper_tick = tokio::time::interval(Duration::from_secs(60));

  tracing::info!(worker_id = %worker_id, "membank-worker daemon started");

  loop
  {
    tokio::select! {
      _ = shutdown_signal() => {
        tracing::info!("membank-worker shutting down gracefully");
        break;
      }
      _ = listener.recv() => {
        drain_outbox(&pool, &outbox, &http, &worker_id, allow_http_dev).await;
      }
      _ = poll_tick.tick() => {
        drain_outbox(&pool, &outbox, &http, &worker_id, allow_http_dev).await;
      }
      _ = lease_reaper_tick.tick() => {
        match outbox.reclaim_stale_leases(MAX_OUTBOX_ATTEMPTS).await
        {
          Ok(n) if n > 0 => tracing::warn!(reclaimed = n, "reclaimed stale outbox leases"),
          Err(e) => tracing::error!(error = %e, "failed to reclaim stale leases"),
          _ => {}
        }
      }
    }
  }
}

async fn drain_outbox(pool: &PgPool,
                      outbox: &PgOutboxQueue,
                      http: &Client,
                      worker_id: &str,
                      allow_http_dev: bool)
{
  loop
  {
    let batch = match outbox.claim_pending_batch(worker_id, 25, 60).await
    {
      Ok(b) => b,
      Err(e) =>
      {
        tracing::error!(error = %e, "failed to claim outbox batch");
        return;
      }
    };

    if batch.is_empty()
    {
      return;
    }

    for event in batch
    {
      match deliver_event(pool, http, &event, allow_http_dev).await
      {
        Ok(()) =>
        {
          if let Err(e) = outbox.mark_delivered(event.id).await
          {
            tracing::error!(event_id = %event.id.0, error = %e, "failed to mark outbox delivered");
          }
        }
        Err(err_msg) =>
        {
          let backoff_secs = exponential_backoff_seconds(event.attempts);
          let next_retry = Utc::now() + ChronoDuration::seconds(backoff_secs);
          tracing::warn!(event_id = %event.id.0,
                         attempts = event.attempts,
                         backoff_secs,
                         error = %err_msg,
                         "webhook delivery failed; scheduling retry/DLQ");
          let _ = outbox.schedule_retry_or_dlq(event.id, next_retry, &err_msg, MAX_OUTBOX_ATTEMPTS)
                        .await;
        }
      }
    }
  }
}

async fn run_audit_ledger(pool: &PgPool)
{
  let negative_wallets: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM wallets WHERE available < 0 OR held < 0")
      .fetch_one(pool)
      .await
      .unwrap_or(-1);

  let dlq_count: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM outbox_events WHERE status = 'dead_letter'")
      .fetch_one(pool)
      .await
      .unwrap_or(-1);

  let ledger_tx_count: i64 =
    sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions").fetch_one(pool)
                                                                  .await
                                                                  .unwrap_or(-1);

  let report = serde_json::json!({
    "ok": negative_wallets == 0,
    "negative_wallets": negative_wallets,
    "ledger_transactions": ledger_tx_count,
    "dead_letter_outbox_events": dlq_count,
  });
  println!("{}", serde_json::to_string_pretty(&report).unwrap());
  if negative_wallets != 0
  {
    std::process::exit(2);
  }
}

async fn run_monthly_tick(pool: &PgPool, game_month_id: i64)
{
  let locked: bool =
    sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(MONTHLY_TICK_ADVISORY_LOCK_KEY)
                                                         .fetch_one(pool)
                                                         .await
                                                         .expect("advisory lock query failed");

  if !locked
  {
    tracing::warn!(game_month_id,
                   "monthly tick already running on another worker");
    return;
  }

  let inserted =
    sqlx::query(
                "INSERT INTO game_calendar_ticks (game_month_id, status) VALUES ($1, 'running') \
     ON CONFLICT (game_month_id) DO NOTHING",
    ).bind(game_month_id)
     .execute(pool)
     .await
     .expect("failed to insert game_calendar_ticks");

  if inserted.rows_affected() == 0
  {
    tracing::info!(game_month_id, "game month tick already recorded; skipping");
  }
  else
  {
    tracing::info!(game_month_id, "executing monthly calendar tick");
    sqlx::query(
                "UPDATE game_calendar_ticks SET status = 'completed', completed_at = now() \
       WHERE game_month_id = $1",
    ).bind(game_month_id)
     .execute(pool)
     .await
     .expect("failed to finalize game_calendar_ticks");
    tracing::info!(game_month_id, "monthly calendar tick completed");
  }

  let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(MONTHLY_TICK_ADVISORY_LOCK_KEY)
                                                      .execute(pool)
                                                      .await;
}

#[tokio::main]
async fn main()
{
  tracing_subscriber::registry()
    .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "membank_worker=info".into()))
    .with(tracing_subscriber::fmt::layer().json())
    .init();

  let database_url = match env::var("DATABASE_URL")
  {
    Ok(v) => v,
    Err(_) =>
    {
      tracing::error!("DATABASE_URL environment variable is required");
      std::process::exit(1);
    }
  };
  let allow_http_dev = matches!(env::var("ALLOW_HTTP_WEBHOOKS_DEV").unwrap_or_default()
                                                                   .to_ascii_lowercase()
                                                                   .as_str(),
                                "1" | "true" | "yes");

  let pool = PgPoolOptions::new().max_connections(10)
                                 .acquire_timeout(Duration::from_secs(5))
                                 .connect(&database_url)
                                 .await
                                 .expect("failed to connect to PostgreSQL");

  let args: Vec<String> = env::args().collect();
  let cmd = args.get(1).map(String::as_str).unwrap_or("daemon");

  match cmd
  {
    "daemon" => run_daemon(pool, allow_http_dev).await,
    "migrate" =>
    {
      run_migrations(&pool).await
                           .expect("failed to apply migrations");
      tracing::info!("migrations applied successfully");
    }
    "audit-ledger" => run_audit_ledger(&pool).await,
    "dlq-retry" =>
    {
      let raw = args.get(2)
                    .expect("usage: membank-worker dlq-retry <event-uuid>");
      let id = Uuid::parse_str(raw).expect("invalid UUID");
      let outbox = PgOutboxQueue::new(pool);
      let ok = outbox.retry_dead_letter(id)
                     .await
                     .expect("failed to retry DLQ event");
      tracing::info!(event_id = %id, requeued = ok, "dlq-retry executed");
    }
    "tick-monthly" =>
    {
      let raw = args.get(2)
                    .expect("usage: membank-worker tick-monthly <game-month-id>");
      let month_id: i64 = raw.parse().expect("invalid game-month-id integer");
      run_monthly_tick(&pool, month_id).await;
    }
    other =>
    {
      tracing::error!(command = other,
                      "unknown command (supported: daemon, migrate, audit-ledger, dlq-retry, tick-monthly)");
      std::process::exit(1);
    }
  }
}
