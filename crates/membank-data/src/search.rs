use membank_application::error::AppError;
use serde::{
  Deserialize,
  Serialize,
};
use sqlx::{
  PgPool,
  Row,
};
use uuid::Uuid;

fn db_err(e: sqlx::Error) -> AppError { AppError::Repository(e.to_string()) }

/// Документ для индексации в публичной таблице омни-поиска `search_index`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchDocument
{
  pub entity_type: String,
  pub entity_id: String,
  pub title: String,
  pub subtitle: Option<String>,
  pub body: Option<String>,
  pub icon_id: Option<Uuid>,
  pub popularity: f64,
}

/// Результат омни-поиска для центральной поисковой строки главной страницы.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit
{
  pub entity_type: String,
  pub entity_id: String,
  pub title: String,
  pub subtitle: Option<String>,
  pub icon_id: Option<Uuid>,
  pub score: f64,
}

/// Поисковый репозиторий на базе PostgreSQL (`tsvector('russian')` + `pg_trgm`).
#[derive(Clone)]
pub struct PgSearchRepository
{
  pool: PgPool,
}

impl PgSearchRepository
{
  pub fn new(pool: PgPool) -> Self { Self { pool } }

  pub async fn upsert_document(&self, doc: &SearchDocument) -> Result<(), AppError>
  {
    let mut conn = self.pool.acquire().await.map_err(db_err)?;
    Self::upsert_in_tx(&mut conn, doc).await
  }

  /// Обновить документ в `search_index` внутри уже открытой транзакции `PgTx::conn()`.
  pub async fn upsert_in_tx(conn: &mut sqlx::PgConnection,
                            doc: &SearchDocument)
                            -> Result<(), AppError>
  {
    sqlx::query(
      "INSERT INTO search_index (entity_type, entity_id, title, subtitle, body, icon_id, popularity, updated_at) \
       VALUES ($1, $2, $3, $4, $5, $6, $7, now()) \
       ON CONFLICT (entity_type, entity_id) DO UPDATE SET \
         title = EXCLUDED.title, \
         subtitle = EXCLUDED.subtitle, \
         body = EXCLUDED.body, \
         icon_id = EXCLUDED.icon_id, \
         popularity = EXCLUDED.popularity, \
         updated_at = now()",
    )
    .bind(&doc.entity_type)
    .bind(&doc.entity_id)
    .bind(&doc.title)
    .bind(&doc.subtitle)
    .bind(&doc.body)
    .bind(doc.icon_id)
    .bind(doc.popularity)
    .execute(conn)
    .await
    .map_err(db_err)?;
    Ok(())
  }

  pub async fn delete_document(&self, entity_type: &str, entity_id: &str) -> Result<(), AppError>
  {
    let mut conn = self.pool.acquire().await.map_err(db_err)?;
    Self::delete_in_tx(&mut conn, entity_type, entity_id).await
  }

  /// Удалить документ из `search_index` внутри уже открытой транзакции `PgTx::conn()`.
  pub async fn delete_in_tx(conn: &mut sqlx::PgConnection,
                            entity_type: &str,
                            entity_id: &str)
                            -> Result<(), AppError>
  {
    sqlx::query("DELETE FROM search_index WHERE entity_type = $1 AND entity_id = $2")
      .bind(entity_type)
      .bind(entity_id)
      .execute(conn)
      .await
      .map_err(db_err)?;
    Ok(())
  }

  /// Универсальный омни-поиск по публичным сущностям (точное совпадение тикера/ID + `pg_trgm` опечатки
  /// + русская морфология `tsvector` + лёгкий буст по `popularity`).
  pub async fn search(&self,
                      raw_query: &str,
                      entity_types: Option<&[String]>,
                      limit: i64)
                      -> Result<Vec<SearchHit>, AppError>
  {
    let q = raw_query.trim();
    if q.is_empty()
    {
      return Ok(Vec::new());
    }

    let capped_limit = limit.clamp(1, 50);

    let rows = sqlx::query(
      "SELECT entity_type, entity_id, title, subtitle, icon_id, \
       ( \
         CASE WHEN lower(entity_id) = lower($1) OR lower(title) = lower($1) THEN 5.0 ELSE 0.0 END + \
         word_similarity($1, title)::double precision * 2.5 + \
         ts_rank(tsv, plainto_tsquery('russian', $1))::double precision * 1.5 + \
         ln(1.0 + GREATEST(popularity, 0.0)) * 0.15 \
       ) AS score \
       FROM search_index \
       WHERE ($2::text[] IS NULL OR entity_type = ANY($2)) \
         AND ( \
           lower(entity_id) = lower($1) \
           OR title % $1 \
           OR title ILIKE ('%' || $1 || '%') \
           OR tsv @@ plainto_tsquery('russian', $1) \
         ) \
       ORDER BY score DESC \
       LIMIT $3",
    )
    .bind(q)
    .bind(entity_types)
    .bind(capped_limit)
    .fetch_all(&self.pool)
    .await
    .map_err(db_err)?;

    let mut hits = Vec::with_capacity(rows.len());
    for row in rows
    {
      hits.push(SearchHit { entity_type: row.try_get("entity_type").map_err(db_err)?,
                            entity_id: row.try_get("entity_id").map_err(db_err)?,
                            title: row.try_get("title").map_err(db_err)?,
                            subtitle: row.try_get("subtitle").map_err(db_err)?,
                            icon_id: row.try_get("icon_id").map_err(db_err)?,
                            score: row.try_get("score").map_err(db_err)? });
    }
    Ok(hits)
  }
}
