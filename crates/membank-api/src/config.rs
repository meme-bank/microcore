use std::env;

#[derive(Debug, Clone)]
pub struct ApiConfig
{
  pub database_url: String,
  pub bind_addr: String,
  pub run_migrations: bool,
  pub enable_graphiql: bool,
  /// Только для локальной разработки (отключено по умолчанию в проде).
  pub allow_dev_auth: bool,
}

impl ApiConfig
{
  pub fn from_env() -> Result<Self, String>
  {
    let database_url =
      env::var("DATABASE_URL").map_err(|_| {
                                "DATABASE_URL environment variable is required".to_string()
                              })?;
    let bind_addr = env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    let run_migrations = parse_bool_env("RUN_MIGRATIONS", false);
    let enable_graphiql = parse_bool_env("ENABLE_GRAPHIQL", true);
    let allow_dev_auth = parse_bool_env("ALLOW_DEV_AUTH", false);

    Ok(Self { database_url,
              bind_addr,
              run_migrations,
              enable_graphiql,
              allow_dev_auth })
  }
}

fn parse_bool_env(key: &str, default: bool) -> bool
{
  match env::var(key)
  {
    Ok(v) => matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
    Err(_) => default,
  }
}
