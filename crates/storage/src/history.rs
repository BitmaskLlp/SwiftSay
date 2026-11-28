use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, params};

use crate::{StorageError, create_private_directory, parent_directory, user_directory};

pub struct History {
    connection: Connection,
}

#[derive(Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: i64,
    pub created_at: i64,
    pub duration: Duration,
    pub transcript: String,
}

impl History {
    pub fn open() -> Result<Self, StorageError> {
        Self::open_at(user_directory(true)?.join("history.sqlite3"))
    }

    pub fn open_at(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref();
        create_private_directory(parent_directory(path))?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        drop(options.open(path)?);

        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.execute_batch(
            "PRAGMA secure_delete = ON;
             PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS transcripts (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 created_at INTEGER NOT NULL,
                 duration_ms INTEGER NOT NULL,
                 transcript TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS transcripts_by_date ON transcripts(created_at, id);",
        )?;
        Ok(Self { connection })
    }

    pub fn record(
        &self,
        transcript: &str,
        duration: Duration,
        retention_days: u32,
    ) -> Result<(), StorageError> {
        if retention_days == 0 {
            return Ok(());
        }
        let now = unix_seconds();
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "DELETE FROM transcripts WHERE created_at < ?1",
            [now - i64::from(retention_days) * 86_400],
        )?;
        let duration_ms = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        transaction.execute(
            "INSERT INTO transcripts (created_at, duration_ms, transcript) VALUES (?1, ?2, ?3)",
            params![now, duration_ms, transcript],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn list(&self, retention_days: u32) -> Result<Vec<HistoryEntry>, StorageError> {
        if retention_days == 0 {
            return Ok(Vec::new());
        }
        self.prune(retention_days)?;
        let mut statement = self.connection.prepare(
            "SELECT id, created_at, duration_ms, transcript FROM transcripts
             ORDER BY created_at DESC, id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(HistoryEntry {
                id: row.get(0)?,
                created_at: row.get(1)?,
                duration: Duration::from_millis(row.get::<_, i64>(2)?.max(0) as u64),
                transcript: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn prune(&self, retention_days: u32) -> Result<(), StorageError> {
        if retention_days > 0 {
            self.connection.execute(
                "DELETE FROM transcripts WHERE created_at < ?1",
                [unix_seconds() - i64::from(retention_days) * 86_400],
            )?;
        }
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<(), StorageError> {
        self.connection
            .execute("DELETE FROM transcripts WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), StorageError> {
        self.connection.execute("DELETE FROM transcripts", [])?;
        Ok(())
    }
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_and_clear_remove_transcript_from_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let history = History::open_at(&path).unwrap();
        let expired = "sentinel-transcript-expired-2d881b";
        let live = "sentinel-transcript-live-2d881b";
        history.connection.execute(
            "INSERT INTO transcripts (created_at, duration_ms, transcript) VALUES (?1, 250, ?2)",
            params![unix_seconds() - 8 * 86_400, expired],
        ).unwrap();
        history.record(live, Duration::from_millis(750), 7).unwrap();
        history
            .record("disabled", Duration::from_millis(10), 0)
            .unwrap();
        let all = history.list(7).unwrap();
        assert_eq!(all.len(), 1);
        assert!(all[0].transcript == live);
        assert_eq!(all[0].duration, Duration::from_millis(750));

        drop(history);
        let history = History::open_at(&path).unwrap();
        assert!(history.list(7).unwrap()[0].transcript == live);
        history.clear().unwrap();
        assert!(history.list(7).unwrap().is_empty());
        drop(history);
        let persisted = fs::read(&path).unwrap();
        for sentinel in [expired, live, "disabled"] {
            assert!(
                !persisted
                    .windows(sentinel.len())
                    .any(|bytes| bytes == sentinel.as_bytes())
            );
        }
    }

    #[test]
    fn delete_removes_only_the_selected_entry() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open_at(dir.path().join("history.sqlite3")).unwrap();
        history.record("first", Duration::ZERO, 1).unwrap();
        history.record("second", Duration::ZERO, 1).unwrap();
        let all = history.list(1).unwrap();
        assert_eq!(all.len(), 2);
        history.delete(all[0].id).unwrap();
        let remaining = history.list(1).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, all[1].id);
    }
}
