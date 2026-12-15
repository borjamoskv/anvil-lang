use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqliteSynchronous};
use std::time::Duration;

pub(crate) fn fingerprint(key: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(key.as_bytes()))
}

pub(crate) fn is_fingerprint(id: &str) -> bool {
    id.strip_prefix("sha256:")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn generate() -> String {
    format!(
        "anvil-{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub(crate) async fn connect(bootstrap: Option<&str>) -> Result<SqlitePool, sqlx::Error> {
    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite:anvil.db".into());
    open(&url, bootstrap).await
}

async fn open(url: &str, bootstrap: Option<&str>) -> Result<SqlitePool, sqlx::Error> {
    let options = url
        .parse::<SqliteConnectOptions>()?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5))
        .synchronous(SqliteSynchronous::Normal);
    let pool = SqlitePool::connect_with(options).await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS exergy_keys (
            key_id TEXT PRIMARY KEY NOT NULL,
            owner_id TEXT NOT NULL,
            tier TEXT DEFAULT 'SOVEREIGN',
            status TEXT DEFAULT 'ACTIVE'
        )",
    )
    .execute(&pool)
    .await?;

    if let Some(key) = bootstrap {
        if key.len() < 32 || !key.bytes().all(|b| b.is_ascii_graphic()) || is_fingerprint(key) {
            return Err(sqlx::Error::InvalidArgument(
                "ANVIL_BOOTSTRAP_KEY requires a secret of at least 32 visible ASCII characters"
                    .into(),
            ));
        }
        // Check all rows in the same statement so a restart never reactivates a revoked key.
        sqlx::query(
            "INSERT INTO exergy_keys (key_id, owner_id, tier, status)
             SELECT ?, 'bootstrap', 'SOVEREIGN', 'ACTIVE'
             WHERE NOT EXISTS (SELECT 1 FROM exergy_keys)",
        )
        .bind(fingerprint(key))
        .execute(&pool)
        .await?;
    }
    Ok(pool)
}

pub(crate) async fn add(
    pool: &SqlitePool,
    key: &str,
    owner: &str,
    tier: &str,
) -> Result<(), sqlx::Error> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) || is_fingerprint(key) {
        return Err(sqlx::Error::InvalidArgument(
            "Expected a non-empty secret using visible ASCII characters".into(),
        ));
    }
    let id = fingerprint(key);
    let result = sqlx::query(
        "INSERT INTO exergy_keys (key_id, owner_id, tier, status)
         SELECT ?, ?, ?, 'ACTIVE' WHERE NOT EXISTS (
            SELECT 1 FROM exergy_keys WHERE key_id IN (?, ?)
         )",
    )
    .bind(&id)
    .bind(owner)
    .bind(tier)
    .bind(&id)
    .bind(key)
    .execute(pool)
    .await?;
    if result.rows_affected() != 1 {
        return Err(sqlx::Error::InvalidArgument(
            "Key already registered".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn lookup(
    pool: &SqlitePool,
    key: &str,
) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
    // Older databases store raw keys. A stored fingerprint must never authenticate as one.
    if key.trim().is_empty() || is_fingerprint(key) {
        return Ok(None);
    }
    sqlx::query_as(
        "SELECT owner_id, tier FROM exergy_keys WHERE key_id IN (?, ?) AND status = 'ACTIVE'",
    )
    .bind(fingerprint(key))
    .bind(key)
    .fetch_optional(pool)
    .await
}

pub(crate) async fn revoke(pool: &SqlitePool, key: &str) -> Result<(), sqlx::Error> {
    let result = sqlx::query("UPDATE exergy_keys SET status = 'REVOKED' WHERE key_id IN (?, ?)")
        .bind(fingerprint(key))
        .bind(key)
        .execute(pool)
        .await?;
    if result.rows_affected() == 0 {
        return Err(sqlx::Error::RowNotFound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fresh_database_seeds_once_and_preserves_revocation_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = format!("sqlite:{}", dir.path().join("anvil.db").display());
        let key = generate();
        let changed = generate();
        assert_ne!(key, changed);

        let pool = open(&db, Some(&key)).await.unwrap();
        assert_eq!(lookup(&pool, &key).await.unwrap().unwrap().0, "bootstrap");
        let stored: String = sqlx::query_scalar("SELECT key_id FROM exergy_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored, fingerprint(&key));
        assert!(lookup(&pool, &stored).await.unwrap().is_none());
        revoke(&pool, &stored).await.unwrap();
        pool.close().await;

        for candidate in [&key, &changed] {
            let pool = open(&db, Some(candidate)).await.unwrap();
            assert!(lookup(&pool, &key).await.unwrap().is_none());
            assert!(lookup(&pool, &changed).await.unwrap().is_none());
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM exergy_keys")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(rows, 1);
            pool.close().await;
        }
    }

    #[tokio::test]
    async fn existing_keys_and_new_fingerprints_share_validation_and_revocation() {
        let pool = open("sqlite::memory:", None).await.unwrap();
        sqlx::query("INSERT INTO exergy_keys (key_id, owner_id) VALUES ('old-key', 'owner')")
            .execute(&pool)
            .await
            .unwrap();
        let key = generate();
        add(&pool, &key, "owner", "COMMERCIAL").await.unwrap();
        for secret in ["old-key", &key] {
            assert_eq!(lookup(&pool, secret).await.unwrap().unwrap().0, "owner");
            assert!(lookup(&pool, &fingerprint(secret)).await.unwrap().is_none());
            revoke(&pool, secret).await.unwrap();
            assert!(lookup(&pool, secret).await.unwrap().is_none());
            assert!(add(&pool, secret, "copy", "COMMERCIAL").await.is_err());
        }
    }

    #[tokio::test]
    async fn weak_bootstrap_credentials_are_rejected_without_printing_them() {
        let error = open("sqlite::memory:", Some("weak-secret"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("ANVIL_BOOTSTRAP_KEY"));
        assert!(!error.to_string().contains("weak-secret"));
    }
}
