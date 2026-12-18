pub mod auth;
pub mod config;
pub mod error;
pub mod graphql;
pub mod rest;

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
};
use sqlx::PgPool;
use tower_http::{
  cors::CorsLayer,
  timeout::TimeoutLayer,
  trace::TraceLayer,
};

use crate::{
  auth::extract_user,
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

/// Собрать полный HTTP/GraphQL роутер `membank-api` поверх пула PostgreSQL.
pub fn build_app(pool: PgPool, allow_dev_auth: bool, enable_graphiql: bool) -> Router
{
  let uow = PgUnitOfWork::new(pool.clone());
  let search = PgSearchRepository::new(pool);
  let schema = build_schema(GraphqlDeps { uow: uow.clone(),
                                          search: search.clone() });

  let state = AppState { uow,
                         search,
                         schema,
                         allow_dev_auth };

  let graphql_route = if enable_graphiql
  {
    get(graphiql_handler).post(graphql_handler)
  }
  else
  {
    axum::routing::post(graphql_handler)
  };

  Router::new().route("/graphql", graphql_route)
               .merge(rest_router())
               .layer(TraceLayer::new_for_http())
               .layer(TimeoutLayer::with_status_code(axum::http::StatusCode::REQUEST_TIMEOUT,
                                                     Duration::from_secs(15)))
               .layer(CorsLayer::permissive())
               .with_state(state)
}
