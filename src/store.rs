use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

#[derive(Debug)]
pub struct OverrideStore {
    conn: Connection,
}

impl OverrideStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).context("opening override database")?;
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS accounts (
                address TEXT PRIMARY KEY,
                matrix_handle TEXT NOT NULL
            )",
            [],
        )?;
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS challenge_threads (
                room TEXT NOT NULL,
                cycle TEXT NOT NULL,
                event_id TEXT NOT NULL,
                PRIMARY KEY (room, cycle)
            );
            CREATE TABLE IF NOT EXISTS sent_notifications (
                room TEXT NOT NULL,
                notification_key TEXT NOT NULL,
                PRIMARY KEY (room, notification_key)
            );
            CREATE TABLE IF NOT EXISTS signed_accounts (
                address TEXT PRIMARY KEY,
                matrix_handle TEXT NOT NULL UNIQUE
            );
            CREATE TABLE IF NOT EXISTS address_challenges (
                matrix_handle TEXT PRIMARY KEY,
                address TEXT NOT NULL,
                message TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS media_poi (
                room TEXT NOT NULL,
                root TEXT NOT NULL,
                cycle TEXT NOT NULL,
                address TEXT NOT NULL,
                event_id TEXT NOT NULL,
                PRIMARY KEY (room, root, cycle, address)
            );",
        )?;
        Ok(())
    }

    pub fn set_matrix_handle(&self, address: &str, matrix_handle: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO signed_accounts (address, matrix_handle) VALUES (?1, ?2)",
            params![address, matrix_handle],
        )?;
        Ok(())
    }

    pub fn set_imported_matrix_handle(&self, address: &str, matrix_handle: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO accounts (address, matrix_handle) VALUES (?1, ?2)",
            params![address, matrix_handle],
        )?;
        Ok(())
    }

    pub fn unset_by_matrix_handle(&self, matrix_handle: &str) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let rows = tx.execute("DELETE FROM signed_accounts WHERE matrix_handle = ?1", [matrix_handle])?
            + tx.execute("DELETE FROM accounts WHERE matrix_handle = ?1", [matrix_handle])?;
        tx.execute("DELETE FROM address_challenges WHERE matrix_handle = ?1", [matrix_handle])?;
        tx.commit()?;
        Ok(rows > 0)
    }

    pub fn issue_address_challenge(&self, address: &str, sender: &str, now: u64) -> Result<String> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|err| anyhow::anyhow!("generating address nonce: {err}"))?;
        let nonce = hex::encode(random);
        let message = format!("Kappa Sigma Mu Matrix address link\nMatrix user: {sender}\nKusama address: {address}\nNonce: {nonce}");
        self.conn.execute(
            "INSERT OR REPLACE INTO address_challenges (matrix_handle, address, message, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![sender, address, message, now + 600],
        )?;
        Ok(message)
    }

    pub fn verify_address_challenge(&self, address: &str, sender: &str, signature: &str, now: u64) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let message: Option<String> = tx.query_row(
            "SELECT message FROM address_challenges WHERE matrix_handle = ?1 AND address = ?2 AND expires_at > ?3",
            params![sender, address, now], |row| row.get(0),
        ).optional()?;
        let Some(message) = message else { return Ok(false); };
        if !crate::signatures::verify(address, &message, signature) {
            return Ok(false);
        }
        tx.execute(
            "INSERT OR REPLACE INTO signed_accounts (address, matrix_handle) VALUES (?1, ?2)",
            params![address, sender],
        )?;
        tx.execute("DELETE FROM address_challenges WHERE matrix_handle = ?1", [sender])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn media_poi_confirmed(&self, room: &str, root: &str, cycle: u64, address: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM media_poi WHERE room = ?1 AND root = ?2 AND cycle = ?3 AND address = ?4)",
            params![room, root, cycle.to_string(), address], |row| row.get(0),
        )?)
    }

    pub fn confirm_media_poi(&self, room: &str, root: &str, cycle: u64, address: &str, event_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO media_poi (room, root, cycle, address, event_id) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (room, root, cycle, address) DO NOTHING",
            params![room, root, cycle.to_string(), address, event_id],
        )?;
        Ok(())
    }

    pub fn matrix_handle_for_address(&self, address: &str) -> Result<Option<String>> {
        let mut statement = self
            .conn
            .prepare("SELECT matrix_handle FROM signed_accounts WHERE address = ?1")?;
        let result = statement.query_row(params![address], |row| row.get(0));
        match result {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn address_for_matrix_handle(&self, matrix_handle: &str) -> Result<Option<String>> {
        let mut statement = self
            .conn
            .prepare("SELECT address FROM signed_accounts WHERE matrix_handle = ?1")?;
        let result = statement.query_row(params![matrix_handle], |row| row.get(0));
        match result {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn list_overrides(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT address, matrix_handle FROM signed_accounts UNION SELECT address, matrix_handle FROM accounts ORDER BY matrix_handle")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn challenge_thread(&self, room: &str, cycle: u64) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT event_id FROM challenge_threads WHERE room = ?1 AND cycle = ?2",
                params![room, cycle.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn latest_challenge_thread(&self, room: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT event_id FROM challenge_threads WHERE room = ?1
                 ORDER BY length(cycle) DESC, cycle DESC LIMIT 1",
                params![room],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_challenge_thread(&self, room: &str, cycle: u64, event_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO challenge_threads (room, cycle, event_id) VALUES (?1, ?2, ?3)
             ON CONFLICT (room, cycle) DO NOTHING",
            params![room, cycle.to_string(), event_id],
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

    pub fn legacy_matrix_handle_for_address(&self, address: &str) -> Result<Option<String>> {
        self.conn.query_row(
            "SELECT matrix_handle FROM accounts WHERE address = ?1",
            [address],
            |row| row.get(0),
        ).optional().map_err(Into::into)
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
    fn creates_updates_reads_and_deletes_overrides() {
        let store = store();
        assert_eq!(store.matrix_handle_for_address("addr").unwrap(), None);
        assert_eq!(
            store.address_for_matrix_handle("@user:matrix.org").unwrap(),
            None
        );

        store.set_matrix_handle("addr", "@user:matrix.org").unwrap();
        assert_eq!(
            store.matrix_handle_for_address("addr").unwrap().as_deref(),
            Some("@user:matrix.org")
        );
        assert_eq!(
            store
                .address_for_matrix_handle("@user:matrix.org")
                .unwrap()
                .as_deref(),
            Some("addr")
        );

        store
            .set_matrix_handle("addr", "@updated:matrix.org")
            .unwrap();
        assert_eq!(
            store.matrix_handle_for_address("addr").unwrap().as_deref(),
            Some("@updated:matrix.org")
        );

        assert!(!store.unset_by_matrix_handle("@missing:matrix.org").unwrap());
        assert!(store.unset_by_matrix_handle("@updated:matrix.org").unwrap());
        assert_eq!(store.matrix_handle_for_address("addr").unwrap(), None);
    }

    #[test]
    fn challenge_threads_are_idempotent_and_isolated_by_room_and_cycle() {
        let store = store();
        assert_eq!(store.challenge_thread("room", 0).unwrap(), None);
        store.set_challenge_thread("room", 0, "$first").unwrap();
        store.set_challenge_thread("room", 0, "$first").unwrap();
        store.set_challenge_thread("room", 0, "$replacement").unwrap();
        store.set_challenge_thread("other-room", 0, "$other").unwrap();
        store.set_challenge_thread("room", 9, "$nine").unwrap();
        store.set_challenge_thread("room", 10, "$ten").unwrap();

        assert_eq!(
            store.challenge_thread("room", 0).unwrap().as_deref(),
            Some("$first")
        );
        assert_eq!(
            store.challenge_thread("other-room", 0).unwrap().as_deref(),
            Some("$other")
        );
        assert_eq!(
            store.latest_challenge_thread("room").unwrap().as_deref(),
            Some("$ten")
        );
        assert_eq!(store.challenge_thread("room", 2).unwrap(), None);
    }

    #[test]
    fn sent_notifications_are_idempotent_and_isolated_by_room_and_key() {
        let store = store();
        assert!(!store.notification_sent("room", "event").unwrap());
        store.mark_notification_sent("room", "event").unwrap();
        store.mark_notification_sent("room", "event").unwrap();
        assert!(store.notification_sent("room", "event").unwrap());
        assert!(!store.notification_sent("other-room", "event").unwrap());
        assert!(!store.notification_sent("room", "other-event").unwrap());
        store.mark_notification_sent("other-room", "event").unwrap();
        assert!(store.notification_sent("other-room", "event").unwrap());
    }

    #[test]
    fn media_poi_is_isolated_by_room_thread_cycle_and_account() {
        let store = store();
        assert!(!store.media_poi_confirmed("room", "$root", 0, "defender").unwrap());
        store.confirm_media_poi("room", "$root", 0, "defender", "$image").unwrap();
        store.confirm_media_poi("room", "$root", 0, "defender", "$image").unwrap();
        assert!(store.media_poi_confirmed("room", "$root", 0, "defender").unwrap());
        assert!(!store.media_poi_confirmed("other", "$root", 0, "defender").unwrap());
        assert!(!store.media_poi_confirmed("room", "$next", 0, "defender").unwrap());
        assert!(!store.media_poi_confirmed("room", "$root", 1, "defender").unwrap());
        assert!(!store.media_poi_confirmed("room", "$root", 0, "candidate").unwrap());
    }

    #[test]
    fn notification_state_survives_reopen_and_preserves_existing_overrides() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("overrides.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (
                    address TEXT PRIMARY KEY,
                    matrix_handle TEXT NOT NULL
                );
                INSERT INTO accounts (address, matrix_handle) VALUES ('addr', '@user:example.org');
                CREATE TABLE weekly_threads (
                    room TEXT NOT NULL, week TEXT NOT NULL, event_id TEXT NOT NULL,
                    PRIMARY KEY (room, week)
                );
                INSERT INTO weekly_threads VALUES ('room', '1795996800', '$legacy');",
            )
            .unwrap();
        }
        let values = [
            0,
            i64::MAX as u64,
            i64::MAX as u64 + 1,
            u64::MAX - 1,
            u64::MAX,
        ];
        {
            let store = OverrideStore::open(&path).unwrap();
            for value in values {
                store
                    .set_challenge_thread("room", value, &format!("${value}"))
                    .unwrap();
                store.confirm_media_poi("room", "$root", value, "defender", "$image").unwrap();
            }
            store.mark_notification_sent("room", "event").unwrap();
        }
        {
            let store = OverrideStore::open(&path).unwrap();
            for value in values {
                assert_eq!(
                    store.challenge_thread("room", value).unwrap(),
                    Some(format!("${value}"))
                );
                assert!(store.media_poi_confirmed("room", "$root", value, "defender").unwrap());
                assert!(!store.media_poi_confirmed("other-room", "$root", value, "defender").unwrap());
                assert_eq!(store.challenge_thread("other-room", value).unwrap(), None);
            }
            assert!(!store.media_poi_confirmed("room", "$root", 1, "defender").unwrap());
            assert!(store.notification_sent("room", "event").unwrap());
            assert!(!store.notification_sent("other-room", "event").unwrap());
            assert_eq!(
                store.list_overrides().unwrap(),
                vec![("addr".to_string(), "@user:example.org".to_string())]
            );
            store
                .set_matrix_handle("addr", "@updated:example.org")
                .unwrap();
            assert!(
                store
                    .unset_by_matrix_handle("@updated:example.org")
                    .unwrap()
            );
            assert!(store.notification_sent("room", "event").unwrap());
            assert!(store.media_poi_confirmed("room", "$root", u64::MAX, "defender").unwrap());
            assert_eq!(
                store.challenge_thread("room", u64::MAX).unwrap(),
                Some(format!("${}", u64::MAX))
            );
            let legacy: String = store.conn.query_row(
                "SELECT event_id FROM weekly_threads WHERE room = 'room' AND week = '1795996800'",
                [],
                |row| row.get(0),
            ).unwrap();
            assert_eq!(legacy, "$legacy");
        }
    }
}
