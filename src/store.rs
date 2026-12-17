use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

#[derive(Debug)]
pub struct OverrideStore {
    conn: Connection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOutcome {
    Linked,
    TakenByOther,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundThread {
    pub event_id: String,
    pub header: String,
}

impl OverrideStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).context("opening override database")?;
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS accounts (
                address TEXT PRIMARY KEY,
                matrix_handle TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS round_threads (
                room TEXT NOT NULL,
                round TEXT NOT NULL,
                event_id TEXT NOT NULL,
                header TEXT NOT NULL,
                PRIMARY KEY (room, round)
            );
            CREATE TABLE IF NOT EXISTS sent_notifications (
                room TEXT NOT NULL,
                notification_key TEXT NOT NULL,
                PRIMARY KEY (room, notification_key)
            );
            CREATE TABLE IF NOT EXISTS poi_media (
                room TEXT NOT NULL,
                event_id TEXT NOT NULL,
                address TEXT NOT NULL,
                recorded_by TEXT NOT NULL,
                file TEXT NOT NULL,
                PRIMARY KEY (room, event_id, address)
            );",
        )?;
        Ok(())
    }

    /// Links `address` to `matrix_handle`, replacing the handle's previous link.
    /// An address already linked to another handle is left untouched.
    pub fn link_address(&self, address: &str, matrix_handle: &str) -> Result<LinkOutcome> {
        let tx = self.conn.unchecked_transaction()?;
        let owner: Option<String> = tx
            .query_row(
                "SELECT matrix_handle FROM accounts WHERE address = ?1",
                [address],
                |row| row.get(0),
            )
            .optional()?;
        if owner.is_some_and(|owner| owner != matrix_handle) {
            return Ok(LinkOutcome::TakenByOther);
        }
        tx.execute("DELETE FROM accounts WHERE matrix_handle = ?1", [matrix_handle])?;
        tx.execute(
            "INSERT INTO accounts (address, matrix_handle) VALUES (?1, ?2)",
            params![address, matrix_handle],
        )?;
        tx.commit()?;
        Ok(LinkOutcome::Linked)
    }

    pub fn set_imported_matrix_handle(&self, address: &str, matrix_handle: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO accounts (address, matrix_handle) VALUES (?1, ?2)",
            params![address, matrix_handle],
        )?;
        Ok(())
    }

    pub fn unset_by_matrix_handle(&self, matrix_handle: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM accounts WHERE matrix_handle = ?1", [matrix_handle])?
            > 0)
    }

    pub fn matrix_handle_for_address(&self, address: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT matrix_handle FROM accounts WHERE address = ?1",
                [address],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn address_for_matrix_handle(&self, matrix_handle: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT address FROM accounts WHERE matrix_handle = ?1 ORDER BY address LIMIT 1",
                [matrix_handle],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_overrides(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT address, matrix_handle FROM accounts ORDER BY matrix_handle, address")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn round_thread(&self, room: &str, round: u64) -> Result<Option<RoundThread>> {
        self.conn
            .query_row(
                "SELECT event_id, header FROM round_threads WHERE room = ?1 AND round = ?2",
                params![room, round.to_string()],
                |row| Ok(RoundThread { event_id: row.get(0)?, header: row.get(1)? }),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn latest_round_thread(&self, room: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT event_id FROM round_threads WHERE room = ?1
                 ORDER BY length(round) DESC, round DESC LIMIT 1",
                [room],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_round_thread(&self, room: &str, round: u64, event_id: &str, header: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO round_threads (room, round, event_id, header) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (room, round) DO NOTHING",
            params![room, round.to_string(), event_id, header],
        )?;
        Ok(())
    }

    pub fn set_round_header(&self, room: &str, round: u64, header: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE round_threads SET header = ?3 WHERE room = ?1 AND round = ?2",
            params![room, round.to_string(), header],
        )?;
        Ok(())
    }

    pub fn notification_sent(&self, room: &str, key: &str) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM sent_notifications WHERE room = ?1 AND notification_key = ?2
                )",
                params![room, key],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    pub fn mark_notification_sent(&self, room: &str, key: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sent_notifications (room, notification_key) VALUES (?1, ?2)
             ON CONFLICT (room, notification_key) DO NOTHING",
            params![room, key],
        )?;
        Ok(())
    }

    pub fn record_poi(
        &self,
        room: &str,
        event_id: &str,
        address: &str,
        recorded_by: &str,
        file: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO poi_media (room, event_id, address, recorded_by, file)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![room, event_id, address, recorded_by, file],
        )?;
        Ok(())
    }

    pub fn poi_records(&self, address: &str) -> Result<Vec<(String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT event_id, file FROM poi_media WHERE address = ?1 ORDER BY event_id",
        )?;
        let rows = statement.query_map([address], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn store() -> OverrideStore {
        OverrideStore::open(":memory:").unwrap()
    }

    #[test]
    fn linking_refuses_taken_addresses_and_replaces_own_link() {
        let store = store();
        assert_eq!(store.link_address("a", "@alice:x").unwrap(), LinkOutcome::Linked);
        assert_eq!(store.link_address("a", "@bob:x").unwrap(), LinkOutcome::TakenByOther);
        assert_eq!(store.matrix_handle_for_address("a").unwrap().as_deref(), Some("@alice:x"));

        assert_eq!(store.link_address("a", "@alice:x").unwrap(), LinkOutcome::Linked);
        assert_eq!(store.link_address("b", "@alice:x").unwrap(), LinkOutcome::Linked);
        assert_eq!(store.matrix_handle_for_address("a").unwrap(), None);
        assert_eq!(store.address_for_matrix_handle("@alice:x").unwrap().as_deref(), Some("b"));

        assert_eq!(store.link_address("a", "@bob:x").unwrap(), LinkOutcome::Linked);
        assert!(store.unset_by_matrix_handle("@alice:x").unwrap());
        assert!(!store.unset_by_matrix_handle("@alice:x").unwrap());
        assert_eq!(store.list_overrides().unwrap(), vec![("a".into(), "@bob:x".into())]);
    }

    #[test]
    fn round_threads_are_idempotent_isolated_and_keep_latest_header() {
        let store = store();
        store.set_round_thread("room", 9, "$nine", "h9").unwrap();
        store.set_round_thread("room", 9, "$replacement", "other").unwrap();
        store.set_round_thread("room", 10, "$ten", "h10").unwrap();
        store.set_round_thread("other", 11, "$eleven", "h11").unwrap();
        store.set_round_header("room", 10, "h10b").unwrap();

        assert_eq!(
            store.round_thread("room", 9).unwrap(),
            Some(RoundThread { event_id: "$nine".into(), header: "h9".into() })
        );
        assert_eq!(store.round_thread("room", 10).unwrap().unwrap().header, "h10b");
        assert_eq!(store.latest_round_thread("room").unwrap().as_deref(), Some("$ten"));
        assert_eq!(store.round_thread("other", 9).unwrap(), None);
    }

    #[test]
    fn state_survives_reopen_and_keeps_existing_accounts() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("overrides.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (address TEXT PRIMARY KEY, matrix_handle TEXT NOT NULL);
                 INSERT INTO accounts VALUES ('addr', '@user:example.org');",
            )
            .unwrap();
        }
        let large = u64::MAX;
        {
            let store = OverrideStore::open(&path).unwrap();
            store.set_round_thread("room", large, "$max", "h").unwrap();
            store.set_round_thread("room", 9, "$nine", "h").unwrap();
            store.mark_notification_sent("room", "event").unwrap();
            store.record_poi("room", "$img", "addr", "@mod:x", "poi/addr.jpg").unwrap();
        }
        let store = OverrideStore::open(&path).unwrap();
        assert_eq!(store.latest_round_thread("room").unwrap().as_deref(), Some("$max"));
        assert!(store.notification_sent("room", "event").unwrap());
        assert!(!store.notification_sent("other", "event").unwrap());
        assert_eq!(store.poi_records("addr").unwrap(), vec![("$img".into(), "poi/addr.jpg".into())]);
        assert_eq!(store.address_for_matrix_handle("@user:example.org").unwrap().as_deref(), Some("addr"));
    }
}
