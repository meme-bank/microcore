pub mod outbox;
pub mod search;
pub mod uow;

use membank_application::error::AppError;
use sqlx::PgPool;

pub use crate::{
  outbox::{
    ClaimedOutboxEvent,
    PgOutboxQueue,
  },
  search::{
    PgSearchRepository,
    SearchDocument,
    SearchHit,
  },
  uow::{
    PgTx,
    PgUnitOfWork,
  },
};

/// Встроенные SQL-миграции PostgreSQL (`crates/membank-data/migrations/`).
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Применить все неприменённые миграции PostgreSQL при старте сервиса/воркера.
pub async fn run_migrations(pool: &PgPool) -> Result<(), AppError>
{
  MIGRATOR.run(pool)
          .await
          .map_err(|e| AppError::Repository(format!("migration failed: {e}")))
}

#[cfg(test)]
mod tests
{
  use super::*;

  #[test]
  fn migrator_embeds_all_four_schema_migrations_in_order()
  {
    let versions: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
    assert_eq!(versions, vec![1, 2, 3, 4]);
  }
}
