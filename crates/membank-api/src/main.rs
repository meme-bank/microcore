use std::time::Duration;

use membank_api::{
  build_app,
  config::ApiConfig,
};
use membank_data::run_migrations;
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::{
  EnvFilter,
  layer::SubscriberExt,
  util::SubscriberInitExt,
};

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
  tracing::info!("shutdown signal received, draining connections");
}

#[tokio::main]
async fn main()
{
  tracing_subscriber::registry().with(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                                        "membank_api=info,tower_http=info".into()
                                      }))
                                .with(tracing_subscriber::fmt::layer().json())
                                .init();

  let cfg = match ApiConfig::from_env()
  {
    Ok(c) => c,
    Err(e) =>
    {
      tracing::error!(error = %e, "invalid configuration");
      std::process::exit(1);
    }
  };

  let pool = PgPoolOptions::new().max_connections(20)
                                 .acquire_timeout(Duration::from_secs(5))
                                 .connect(&cfg.database_url)
                                 .await
                                 .expect("failed to connect to PostgreSQL");

  if cfg.run_migrations
  {
    run_migrations(&pool).await
                         .expect("failed to apply PostgreSQL migrations");
    tracing::info!("PostgreSQL migrations applied");
  }

  let app = build_app(pool, cfg.allow_dev_auth, cfg.enable_graphiql);

  let listener =
    tokio::net::TcpListener::bind(&cfg.bind_addr).await
                                                 .expect("failed to bind TCP listener");
  tracing::info!(addr = %cfg.bind_addr, "membank-api listening");

  axum::serve(listener, app).with_graceful_shutdown(shutdown_signal())
                            .await
                            .expect("server error");
}
