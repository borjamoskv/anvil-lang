use rusqlite::{params, Connection, Error, OpenFlags, OptionalExtension, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(crate) struct Ledger {
    path: PathBuf,
    lease_seconds: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    Acquired(String),
    Pending,
    Conflict,
    Complete(u16, String),
}

impl Ledger {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(Error::InvalidPath(path.to_owned()));
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS proof_claims (
                 session_hash BLOB PRIMARY KEY NOT NULL,
                 request_hash BLOB NOT NULL,
                 token TEXT UNIQUE,
                 lease_until INTEGER,
                 status INTEGER CHECK (status BETWEEN 100 AND 599),
                 response TEXT,
                 CHECK ((token IS NULL) = (lease_until IS NULL)),
                 CHECK ((status IS NULL) = (response IS NULL)),
                 CHECK (token IS NULL OR status IS NULL)
             );",
        )?;

        // Allow both CLI invocations (including a legacy retry) before crash recovery.
        let timeout = super::ProcessLimits::from_env().timeout.as_secs();
        let lease_seconds = timeout.saturating_mul(2).saturating_add(30).max(60);
        Ok(Self {
            path: path.to_owned(),
            lease_seconds: lease_seconds.try_into().map_err(|_| Error::InvalidQuery)?,
        })
    }

    fn connect(&self) -> Result<Connection> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        Ok(db)
    }

    pub(crate) fn claim(&self, session_id: &str, client_id: &str, source: &str) -> Result<Claim> {
        let session = Sha256::digest(session_id.as_bytes());
        let request = Sha256::new()
            .chain_update((client_id.len() as u64).to_be_bytes())
            .chain_update(client_id.as_bytes())
            .chain_update(source.as_bytes())
            .finalize();
        let mut db = self.connect()?;
        let tx = db.transaction()?;

        // The atomic upsert fixes the request identity on first use, even after release.
        let token = tx
            .query_row(
                "INSERT INTO proof_claims (session_hash, request_hash, token, lease_until)
                 VALUES (?1, ?2, hex(randomblob(32)), unixepoch() + ?3)
                 ON CONFLICT(session_hash) DO UPDATE SET
                     token = excluded.token, lease_until = excluded.lease_until
                 WHERE request_hash = excluded.request_hash AND status IS NULL
                   AND (lease_until IS NULL OR lease_until <= unixepoch())
                 RETURNING token",
                params![&session[..], &request[..], self.lease_seconds],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(token) = token {
            tx.commit()?;
            return Ok(Claim::Acquired(token));
        }

        tx.query_row(
            "SELECT request_hash = ?2, status, response FROM proof_claims WHERE session_hash = ?1",
            params![&session[..], &request[..]],
            |row| {
                if !row.get::<_, bool>(0)? {
                    return Ok(Claim::Conflict);
                }
                match row.get::<_, Option<u16>>(1)? {
                    Some(status) => Ok(Claim::Complete(status, row.get(2)?)),
                    None => Ok(Claim::Pending),
                }
            },
        )
    }

    pub(crate) fn complete(&self, token: &str, status: u16, response_json: &str) -> Result<()> {
        self.finish(token, Some(status), Some(response_json))
    }

    pub(crate) fn release(&self, token: &str) -> Result<()> {
        self.finish(token, None, None)
    }

    fn finish(&self, token: &str, status: Option<u16>, response: Option<&str>) -> Result<()> {
        // A superseded worker must never overwrite the new owner's result.
        let changed = self.connect()?.execute(
            "UPDATE proof_claims SET token = NULL, lease_until = NULL, status = ?2, response = ?3
             WHERE token = ?1",
            params![token, status, response],
        )?;
        if changed != 1 {
            return Err(Error::QueryReturnedNoRows);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use tempfile::tempdir;

    fn acquire(ledger: &Ledger) -> String {
        match ledger.claim("cs_test_order", "client", "source").unwrap() {
            Claim::Acquired(token) => token,
            other => panic!("expected a fresh reservation, got {other:?}"),
        }
    }

    #[test]
    fn completed_result_survives_restart_only_for_the_original_request() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("ledger.sqlite");
        let ledger = Ledger::open(&path).unwrap();
        let token = acquire(&ledger);
        let result = r#"{"status":"PROVEN_SAFE","certificate_hash":"anv_cert_example"}"#;
        ledger.complete(&token, 200, result).unwrap();
        drop(ledger);

        let ledger = Ledger::open(&path).unwrap();
        assert_eq!(
            ledger.claim("cs_test_order", "client", "source").unwrap(),
            Claim::Complete(200, result.into())
        );
        for (client, source) in [
            ("client", "changed"),
            ("other", "source"),
            ("clients", "ource"),
        ] {
            assert_eq!(
                ledger.claim("cs_test_order", client, source).unwrap(),
                Claim::Conflict
            );
        }
        assert!(ledger.release(&token).is_err());
        assert!(ledger.complete(&token, 200, "{}").is_err());
    }

    #[test]
    fn release_allows_only_the_same_proof_to_retry() {
        let dir = tempdir().unwrap();
        let ledger = Ledger::open(&dir.path().join("ledger.sqlite")).unwrap();
        let token = acquire(&ledger);
        ledger.release(&token).unwrap();
        assert_eq!(
            ledger.claim("cs_test_order", "client", "other").unwrap(),
            Claim::Conflict
        );
        assert_ne!(token, acquire(&ledger));
    }

    #[test]
    fn reservation_persists_digests_without_the_raw_request() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("ledger.sqlite");
        let ledger = Ledger::open(&path).unwrap();
        let fields = [
            "cs_test_example_123",
            "client-example-123",
            "fn private_contract() {}",
        ];
        assert!(matches!(
            ledger.claim(fields[0], fields[1], fields[2]).unwrap(),
            Claim::Acquired(_)
        ));
        let data = std::fs::read(path).unwrap();
        for field in fields {
            assert!(!data
                .windows(field.len())
                .any(|bytes| bytes == field.as_bytes()));
        }
    }

    #[test]
    fn expired_worker_cannot_finish_or_release_a_recovered_claim() {
        let dir = tempdir().unwrap();
        let ledger = Ledger::open(&dir.path().join("ledger.sqlite")).unwrap();
        let token = acquire(&ledger);
        ledger
            .connect()
            .unwrap()
            .execute("UPDATE proof_claims SET lease_until = 0", [])
            .unwrap();
        assert_eq!(
            ledger.claim("cs_test_order", "other", "source").unwrap(),
            Claim::Conflict
        );
        let new_token = acquire(&ledger);
        assert!(ledger.complete(&token, 200, "{}").is_err());
        assert!(ledger.release(&token).is_err());
        ledger.complete(&new_token, 200, "{}").unwrap();
    }

    #[test]
    fn concurrent_connections_elect_exactly_one_worker() {
        let dir = tempdir().unwrap();
        let ledger = Ledger::open(&dir.path().join("ledger.sqlite")).unwrap();
        let start = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let ledger = ledger.clone();
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    ledger.claim("cs_test_order", "client", "source").unwrap()
                })
            })
            .collect();
        let mut acquired = 0;
        for worker in workers {
            match worker.join().unwrap() {
                Claim::Acquired(_) => acquired += 1,
                Claim::Pending => {}
                other => panic!("unexpected concurrent claim: {other:?}"),
            }
        }
        assert_eq!(acquired, 1);
    }

    #[test]
    fn transient_sqlite_databases_are_refused() {
        assert!(Ledger::open(Path::new(":memory:")).is_err());
        assert!(Ledger::open(Path::new("")).is_err());
    }
}
