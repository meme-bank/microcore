mod auth;
mod config;
mod error;
mod graphql;
mod rest;

use std::time::Duration;

use async_graphql::http::GraphiQLSource;
use async_graphql_axum::{
  GraphQLRequest,
  GraphQLResponse,
};
use axum::{
  Router,
  extract::State,
  http::HeaderMap,
  response::{
    Html,
    IntoResponse,
  },
  routing::get,
};
use membank_data::{
  PgSearchRepository,
  PgUnitOfWork,
  run_migrations,
};
use sqlx::postgres::PgPoolOptions;
use tower_http::{
  cors::CorsLayer,
  timeout::TimeoutLayer,
  trace::TraceLayer,
};
use tracing_subscriber::{
  EnvFilter,
  layer::SubscriberExt,
  util::SubscriberInitExt,
};

use crate::{
  auth::extract_user,
  config::ApiConfig,
  graphql::{
    AppSchema,
    GraphqlDeps,
    build_schema,
  },
  rest::rest_router,
};

#[derive(Clone)]
pub struct AppState
{
  pub uow: PgUnitOfWork,
  pub search: PgSearchRepository,
  pub schema: AppSchema,
  pub allow_dev_auth: bool,
}

async fn graphql_handler(State(state): State<AppState>,
                         headers: HeaderMap,
                         req: GraphQLRequest)
                         -> GraphQLResponse
{
  let mut inner = req.into_inner();
  if let Ok(user) = extract_user(&headers, state.allow_dev_auth)
  {
    inner = inner.data(user);
  }
  state.schema.execute(inner).await.into()
}

async fn graphiql_handler() -> impl IntoResponse
{
  Html(GraphiQLSource::build().endpoint("/graphql").finish())
}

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

  let uow = PgUnitOfWork::new(pool.clone());
  let search = PgSearchRepository::new(pool);
  let schema = build_schema(GraphqlDeps { uow: uow.clone(),
                                          search: search.clone() });

  let state = AppState { uow,
                         search,
                         schema,
                         allow_dev_auth: cfg.allow_dev_auth };

  let graphql_route = if cfg.enable_graphiql
  {
    get(graphiql_handler).post(graphql_handler)
  }
  else
  {
    axum::routing::post(graphql_handler)
  };

  let app =
    Router::new().route("/graphql", graphql_route)
                 .merge(rest_router())
                 .layer(TraceLayer::new_for_http())
                 .layer(TimeoutLayer::with_status_code(axum::http::StatusCode::REQUEST_TIMEOUT,
                                                       Duration::from_secs(15)))
                 .layer(CorsLayer::permissive())
                 .with_state(state);

  let listener =
    tokio::net::TcpListener::bind(&cfg.bind_addr).await
                                                 .expect("failed to bind TCP listener");
  tracing::info!(addr = %cfg.bind_addr, "membank-api listening");

  axum::serve(listener, app).with_graceful_shutdown(shutdown_signal())
                            .await
                            .expect("server error");
}
