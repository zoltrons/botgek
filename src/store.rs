//! Persistent record store (SQLite).
//!
//! For every converted card the bot stores **which user shared which message**. Used for:
//!
//! - **Apps → Sil permission:** finds the user who shared a card (with the impersonation webhook
//!   the message author is neither the bot nor the user).
//! - **AI guard:** replies to cards do not trigger the AI chat.
//!
//! Records are kept in a **file** and survive restarts, crashes and updates. `BOTGEK_DB_PATH` sets
//! the path; the default is `botgek.db` in the working directory (Docker:
//! `BOTGEK_DB_PATH=/app/data/botgek.db` on the persistent `botgek-data` volume). Tests use an
//! in-memory database (`:memory:`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OptionalExtension, params};
use serenity::all::{ChannelId, GuildId, MessageId, UserId};
use std::sync::LazyLock;
use tracing::{error, info, warn};

/// Default name of the database file (relative to the working directory).
pub const DEFAULT_DB_FILE: &str = "botgek.db";
/// Beyond this number the **oldest** records are pruned: message ids are time-ordered snowflakes,
/// so the largest ids are the newest cards. The file stays bounded while in practice nothing is
/// forgotten.
pub const MAX_RECORDS: i64 = 200_000;
/// Pruning is checked once per this many writes, not on every write.
const PRUNE_EVERY: u64 = 512;
/// Maximum duration of a diagnostic query (MCP `db_query`). It holds the same single connection as
/// card writes; without a limit an endless `WITH RECURSIVE` query would lock the records forever.
const QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The single shared database connection.
///
/// Opening it **may fail**, and that error does not panic inside the `LazyLock`: a panic would skip
/// the startup diagnostics (and `exit(1)`). The error is stored; [`init`] passes it to startup
/// unchanged, and flows that need records keep working without a panic.
static DB: LazyLock<Result<Db, String>> = LazyLock::new(|| {
    Db::open(&default_path()).inspect_err(|err| {
        error!("Record database could not be opened: {err}");
    })
});
/// Maximum X accounts kept in the share counter.
const AVATAR_SHARE_ROWS: i64 = 10_000;
/// Writes since the last pruning.
static WRITES: AtomicU64 = AtomicU64::new(0);
static DB_SLOT: LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(1)));

/// Serialize blocking SQLite work off the Tokio workers; cancellation cannot release
/// the permit while the native operation is still running.
pub async fn blocking<T: Send + Default + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
    let Ok(permit) = DB_SLOT.clone().acquire_owned().await else {
        return T::default();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    })
    .await
    {
        Ok(result) => result,
        Err(error) => {
            warn!("SQLite worker failed: {error}");
            T::default()
        }
    }
}

/// The opened database; `None` if opening failed (logged once, on first access).
fn database() -> Option<&'static Db> {
    DB.as_ref().ok()
}

/// Result of a read-only diagnostic query (the MCP `db_query` tool).
///
/// Column names are kept and values become JSON. BLOBs are represented by size only, so no content
/// leaks. `truncated` tells that rows were left out because of `limit`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub returned: usize,
    pub truncated: bool,
}

/// Runs a **read-only** query on the record database.
///
/// Only a single `SELECT`/`WITH` statement is accepted; `rusqlite` also verifies that it is
/// read-only (`Statement::readonly`). Write attempts fail with `InvalidQuery`. The result has at
/// most `limit` rows (max 200).
pub fn query_readonly(sql: &str, limit: usize) -> Result<QueryResult, String> {
    let trimmed = sql.trim();
    let without_trailing = trimmed.trim_end_matches(';').trim();
    let lowered = without_trailing.to_ascii_lowercase();
    if without_trailing.is_empty()
        || !(lowered.starts_with("select") || lowered.starts_with("with"))
    {
        return Err("only a single SELECT/WITH query is accepted".to_string());
    }
    if without_trailing.contains(';') {
        return Err(
            "send a single query: a second statement after a semicolon was rejected".to_string(),
        );
    }

    let db = database().ok_or_else(|| "the record database is not open".to_string())?;
    let limit = limit.clamp(1, 200);
    db.query_readonly(without_trailing, limit)
}

/// Sizes of the database files in bytes (`main`/`wal`/`shm`).
///
/// In WAL mode new rows go to the `-wal` file first, so the main file alone understates disk usage.
/// `None`:
/// in-memory or closed.
pub fn file_sizes() -> Option<serde_json::Value> {
    let path = database()?.path();
    if path == ":memory:" {
        return None;
    }
    let size = |candidate: &str| {
        std::fs::metadata(candidate)
            .ok()
            .map(|metadata| metadata.len())
    };
    Some(serde_json::json!({
        "main": size(path),
        "wal": size(&format!("{path}-wal")),
        "shm": size(&format!("{path}-shm"))
    }))
}

/// Size of the database file in bytes (`None` for `:memory:`).
pub fn file_bytes() -> Option<u64> {
    let path = database()?.path();
    if path == ":memory:" {
        return None;
    }
    std::fs::metadata(path).ok().map(|metadata| metadata.len())
}

/// Runs the read-only diagnostic query on a blocking worker (MCP `db_query`).
///
/// Uses the same database slot: it does not block a card write in progress, but never accesses the
/// SQLite connection in parallel.
pub async fn query_readonly_blocking(sql: String, limit: usize) -> Result<QueryResult, String> {
    let Ok(permit) = DB_SLOT.clone().acquire_owned().await else {
        return Err("SQLite worker unavailable".to_string());
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        query_readonly(&sql, limit)
    })
    .await
    {
        Ok(result) => result,
        Err(error) => Err(format!("SQLite worker failed: {error}")),
    }
}

/// Path of the record database (may be `:memory:`; `None` if it is not open).
pub fn path() -> Option<String> {
    database().map(|db| db.path().to_string())
}

/// Number of recorded cards (`None` if the database is not open).
pub fn record_count() -> Option<i64> {
    database().map(Db::count)
}

/// Links converted since the database exists.
pub fn converted_links() -> u64 {
    database()
        .and_then(|db| db.converted_links().ok())
        .and_then(|links| u64::try_from(links).ok())
        .unwrap_or(0)
}

pub fn healthy() -> bool {
    DB.as_ref().is_ok_and(|db| {
        db.path() != ":memory:"
            && db
                .with_connection(crate::telemetry::DbOp::Healthy, |connection| {
                    connection.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
                })
                .is_ok()
    })
}

/// Card made from a source message (see [`Db::cards_for_source`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCard {
    pub card_id: MessageId,
    pub channel_id: ChannelId,
    /// The link the card was made from; empty in old records.
    pub source_url: String,
}

/// A Letterboxd account followed by a channel and the last diary entry sent there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LetterboxdFollow {
    pub guild_id: GuildId,
    pub channel_id: ChannelId,
    pub username: String,
    pub last_entry: u64,
}

/// Result of adding a follow.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum FollowOutcome {
    Added,
    Exists,
    /// The server's follow limit is reached.
    Full,
    #[default]
    Failed,
}

/// SQLite wrapper. Queries work on a single row (primary key) and take microseconds, so the API is
/// synchronous.
pub struct Db {
    connection: Mutex<Connection>,
    path: String,
}

impl Db {
    /// Opens the database, creates the schema and applies the performance pragmas. No in-memory
    /// fallback: an error is returned rather than starting without persistence.
    pub fn open(path: &str) -> Result<Self, String> {
        let connection = Self::connect(path).map_err(|err| {
            format!("persistent SQLite database could not be opened ({path}): {err}")
        })?;
        Ok(Self {
            connection: Mutex::new(connection),
            path: path.to_string(),
        })
    }

    fn connect(path: &str) -> Result<Connection, rusqlite::Error> {
        let connection = Connection::open(path)?;
        // WAL: reads and writes run in parallel and a sudden shutdown loses no data.
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        // 8 MiB page cache + temporary tables in memory: keeps periodic reads (Letterboxd follow
        // feed etc.) from causing disk I/O and cgroup CPU throttling.
        connection.pragma_update(None, "cache_size", -8000)?;
        connection.pragma_update(None, "temp_store", "MEMORY")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS cards (
                 message_id INTEGER PRIMARY KEY,
                 channel_id INTEGER NOT NULL,
                 author_id  INTEGER NOT NULL,
                 created_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS letterboxd_follows (
                 channel_id INTEGER NOT NULL,
                 username   TEXT    NOT NULL,
                 guild_id   INTEGER NOT NULL,
                 last_entry INTEGER NOT NULL,
                 PRIMARY KEY (channel_id, username)
             );
             CREATE TABLE IF NOT EXISTS avatar_shares (
                 handle    TEXT    PRIMARY KEY,
                 emoji     TEXT    NOT NULL,
                 shares    INTEGER NOT NULL,
                 shared_at INTEGER NOT NULL,
                 verified  INTEGER
             );
             CREATE TABLE IF NOT EXISTS guild_settings (
                 guild_id INTEGER PRIMARY KEY,
                 settings TEXT    NOT NULL
             );
             CREATE TABLE IF NOT EXISTS user_locales (
                 user_id INTEGER PRIMARY KEY,
                 locale  TEXT    NOT NULL
             );
             CREATE TABLE IF NOT EXISTS ignored_users (
                 user_id INTEGER PRIMARY KEY
             );
             CREATE INDEX IF NOT EXISTS idx_letterboxd_follows_guild
                 ON letterboxd_follows(guild_id);",
        )?;
        Self::migrate_source_columns(&connection)?;
        if !Self::has_column(&connection, "avatar_shares", "verified")? {
            connection.execute_batch("ALTER TABLE avatar_shares ADD COLUMN verified INTEGER;")?;
        }
        Self::create_link_counter(&connection)?;
        Ok(connection)
    }

    /// Total of converted links. Card records are pruned and deleted, so they cannot be counted
    /// later: a trigger counts every new record. The upsert of an existing one does not fire it.
    fn create_link_counter(connection: &Connection) -> Result<(), rusqlite::Error> {
        connection.execute_batch(
            "BEGIN;
             CREATE TABLE IF NOT EXISTS counters (
                 name  TEXT    PRIMARY KEY,
                 value INTEGER NOT NULL
             );
             INSERT OR IGNORE INTO counters SELECT 'links', COUNT(*) FROM cards;
             CREATE TRIGGER IF NOT EXISTS count_links AFTER INSERT ON cards BEGIN
                 UPDATE counters SET value = value + 1 WHERE name = 'links';
             END;
             COMMIT;",
        )
    }

    fn converted_links(&self) -> Result<i64, String> {
        self.with_connection(crate::telemetry::DbOp::Count, |connection| {
            connection.query_row(
                "SELECT value FROM counters WHERE name = 'links'",
                [],
                |row| row.get(0),
            )
        })
    }

    fn has_column(
        connection: &Connection,
        table: &str,
        column: &str,
    ) -> Result<bool, rusqlite::Error> {
        connection
            .prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?
            .exists([table, column])
    }

    /// Adds the source message columns to an old schema (card → source message mapping).
    ///
    /// `source_id` is the message with the user's link; edit/delete events reach the card through
    /// it. `source_url` is the link the card was made from, used to tell whether an edit changed
    /// it. Old records stay `NULL`.
    fn migrate_source_columns(connection: &Connection) -> Result<(), rusqlite::Error> {
        if !Self::has_column(connection, "cards", "source_id")? {
            connection.execute_batch(
                "ALTER TABLE cards ADD COLUMN source_id INTEGER;
                 ALTER TABLE cards ADD COLUMN source_url TEXT;",
            )?;
        }
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS cards_source_id ON cards(source_id)
                 WHERE source_id IS NOT NULL;",
        )
    }

    /// Path of the database file (`:memory:` for in-memory).
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Writes a card record without a source (tests only; production also writes the link).
    #[cfg(test)]
    pub fn remember(&self, message_id: MessageId, channel_id: ChannelId, author_id: UserId) {
        self.remember_with_source(message_id, channel_id, author_id, None, None);
    }

    /// Writes a card record with its source message and link, if any. Source data that is not given
    /// is kept. A link is written even without a source message (Apps → Yenile reads it).
    pub fn remember_with_source(
        &self,
        message_id: MessageId,
        channel_id: ChannelId,
        author_id: UserId,
        source_id: Option<MessageId>,
        source_url: Option<&str>,
    ) {
        let created_at = now_unix();
        let source_id = source_id.map(|id| id.get() as i64);
        let result = self.with_connection(crate::telemetry::DbOp::Remember, |connection| {
            connection
                .execute(
                    "INSERT INTO cards (message_id, channel_id, author_id, created_at, source_id, source_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(message_id) DO UPDATE SET
                     channel_id = excluded.channel_id,
                     author_id  = excluded.author_id,
                     source_id  = COALESCE(excluded.source_id, source_id),
                     source_url = COALESCE(excluded.source_url, source_url)",
                    params![
                        message_id.get() as i64,
                        channel_id.get() as i64,
                        author_id.get() as i64,
                        created_at,
                        source_id,
                        source_url
                    ],
                )
                .map(|_| ())
        });

        if let Err(err) = result {
            warn!("Card record could not be written ({}): {}", message_id, err);
        }
    }

    /// Finds the cards made from a source message (used when the source is edited/deleted).
    pub fn cards_for_source(&self, source_id: MessageId) -> Vec<SourceCard> {
        let result = self.with_connection(crate::telemetry::DbOp::Contains, |connection| {
            connection
                .prepare_cached(
                    "SELECT message_id, channel_id, source_url FROM cards WHERE source_id = ?1
                      ORDER BY message_id",
                )?
                .query_map(params![source_id.get() as i64], |row| {
                    Ok(SourceCard {
                        card_id: MessageId::new(row.get::<_, i64>(0)? as u64),
                        channel_id: ChannelId::new(row.get::<_, i64>(1)? as u64),
                        source_url: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    })
                })?
                .collect()
        });
        result.unwrap_or_else(|err: String| {
            warn!("Cards of the source message could not be read ({source_id}): {err}");
            Vec::new()
        })
    }

    /// Adds or removes a user from the opt-out list; returns whether they are on it now.
    fn toggle_ignored(&self, user: UserId) -> Result<bool, String> {
        let user = user.get() as i64;
        self.with_connection(crate::telemetry::DbOp::Ignored, |connection| {
            let removed = connection.execute(
                "DELETE FROM ignored_users WHERE user_id = ?1",
                params![user],
            )?;
            if removed == 0 {
                connection.execute(
                    "INSERT INTO ignored_users (user_id) VALUES (?1)",
                    params![user],
                )?;
            }
            Ok(removed == 0)
        })
    }

    fn is_ignored(&self, user: UserId) -> Result<bool, String> {
        self.with_connection(crate::telemetry::DbOp::Ignored, |connection| {
            connection
                .prepare_cached("SELECT 1 FROM ignored_users WHERE user_id = ?1")?
                .exists(params![user.get() as i64])
        })
    }

    /// Deletes the record (when the card is deleted from Discord).
    pub fn forget(&self, message_id: MessageId) {
        let result = self.with_connection(crate::telemetry::DbOp::Forget, |connection| {
            connection
                .execute(
                    "DELETE FROM cards WHERE message_id = ?1",
                    params![message_id.get() as i64],
                )
                .map(|_| ())
        });

        if let Err(err) = result {
            warn!("Card record could not be deleted ({}): {}", message_id, err);
        }
    }

    /// Moves the record to a new message id (when the card is sent again; sharer and source are
    /// kept).
    pub fn move_card(&self, from: MessageId, to: MessageId) {
        let result = self.with_connection(crate::telemetry::DbOp::Remember, |connection| {
            connection
                .execute(
                    "UPDATE cards SET message_id = ?2 WHERE message_id = ?1",
                    params![from.get() as i64, to.get() as i64],
                )
                .map(|_| ())
        });
        if let Err(err) = result {
            warn!(
                "Card record could not be moved ({} → {}): {}",
                from, to, err
            );
        }
    }

    /// User who shared the card (`None` without a record).
    pub fn author(&self, message_id: MessageId) -> Option<UserId> {
        self.query_one(
            crate::telemetry::DbOp::Author,
            "SELECT author_id FROM cards WHERE message_id = ?1",
            message_id,
        )
        .and_then(|value| u64::try_from(value).ok())
        .map(UserId::new)
    }

    /// The link the card was made from (`None` for old or missing records).
    pub fn source_url(&self, message_id: MessageId) -> Option<String> {
        self.with_connection(crate::telemetry::DbOp::Author, |connection| {
            connection
                .query_row(
                    "SELECT source_url FROM cards WHERE message_id = ?1",
                    params![message_id.get() as i64],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()
        })
        .ok()
        .flatten()
        .flatten()
    }

    /// Is there a record for this message? (card recognition)
    pub fn contains(&self, message_id: MessageId) -> bool {
        self.query_one(
            crate::telemetry::DbOp::Contains,
            "SELECT 1 FROM cards WHERE message_id = ?1",
            message_id,
        )
        .is_some()
    }

    /// Total number of records (log/diagnostics).
    pub fn count(&self) -> i64 {
        self.with_connection(crate::telemetry::DbOp::Count, |connection| {
            connection.query_row("SELECT COUNT(*) FROM cards", [], |row| row.get::<_, i64>(0))
        })
        .unwrap_or(0)
    }

    /// Runs a read-only query; write statements are rejected with `InvalidQuery`.
    fn query_readonly(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        self.with_connection(crate::telemetry::DbOp::Query, |connection| {
            // When time runs out the watchdog thread interrupts the running statement
            // (`SQLITE_INTERRUPT`). After the query has ended `interrupt` has no effect; the
            // watchdog is joined before the connection is released.
            let interrupt = connection.get_interrupt_handle();
            let (finished, done) = std::sync::mpsc::channel::<()>();
            let watchdog = std::thread::spawn(move || {
                if done.recv_timeout(QUERY_TIMEOUT)
                    == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    interrupt.interrupt();
                }
            });
            let result = run_readonly(connection, sql, limit);
            let _ = finished.send(());
            let _ = watchdog.join();
            result
        })
    }

    /// Keeps the newest `keep` records and deletes older ones. Returns the number of deleted
    /// records.
    pub fn prune(&self, keep: i64) -> usize {
        self.with_connection(crate::telemetry::DbOp::Prune, |connection| {
            let total: i64 = connection
                .prepare_cached("SELECT COUNT(*) FROM cards")?
                .query_row([], |row| row.get(0))?;
            let excess = total - keep.max(0);
            if excess <= 0 {
                return Ok(0);
            }
            connection
                .prepare_cached(
                    "DELETE FROM cards
                      WHERE message_id IN (SELECT message_id FROM cards ORDER BY message_id ASC LIMIT ?1)",
                )?
                .execute(params![excess])
        })
        .unwrap_or(0)
    }

    fn query_one(
        &self,
        op: crate::telemetry::DbOp,
        sql: &str,
        message_id: MessageId,
    ) -> Option<i64> {
        let result = self.with_connection(op, |connection| {
            connection
                .prepare_cached(sql)?
                .query_row(params![message_id.get() as i64], |row| row.get::<_, i64>(0))
                .optional()
        });

        match result {
            Ok(value) => value,
            Err(err) => {
                warn!("Card record could not be read ({}): {}", message_id, err);
                None
            }
        }
    }

    /// Adds a Letterboxd follow to a channel. `last_entry`: the newest entry so far (older ones are
    /// not sent). Not added if the server has reached `limit` follows.
    pub fn follow_letterboxd(
        &self,
        guild_id: GuildId,
        channel_id: ChannelId,
        username: &str,
        last_entry: u64,
        limit: i64,
    ) -> FollowOutcome {
        let channel = channel_id.get() as i64;
        let guild = guild_id.get() as i64;
        let result = self.with_connection(crate::telemetry::DbOp::Follow, |connection| {
            let exists = connection
                .prepare(
                    "SELECT 1 FROM letterboxd_follows WHERE channel_id = ?1 AND username = ?2",
                )?
                .exists(params![channel, username])?;
            if exists {
                return Ok(FollowOutcome::Exists);
            }
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM letterboxd_follows WHERE guild_id = ?1",
                params![guild],
                |row| row.get(0),
            )?;
            if count >= limit {
                return Ok(FollowOutcome::Full);
            }
            connection.execute(
                "INSERT INTO letterboxd_follows (channel_id, username, guild_id, last_entry)
                 VALUES (?1, ?2, ?3, ?4)",
                params![channel, username, guild, last_entry as i64],
            )?;
            Ok(FollowOutcome::Added)
        });
        result.unwrap_or_else(|err| {
            warn!("Letterboxd follow could not be written ({channel_id}, {username}): {err}");
            FollowOutcome::Failed
        })
    }

    /// Removes a follow; `false` if there is none.
    pub fn unfollow_letterboxd(&self, channel_id: ChannelId, username: &str) -> bool {
        self.with_connection(crate::telemetry::DbOp::Follow, |connection| {
            connection.execute(
                "DELETE FROM letterboxd_follows WHERE channel_id = ?1 AND username = ?2",
                params![channel_id.get() as i64, username],
            )
        })
        .inspect_err(|err| {
            warn!("Letterboxd follow could not be deleted ({channel_id}, {username}): {err}");
        })
        .is_ok_and(|removed| removed > 0)
    }

    /// Follows, sorted by username; with `guild_id` only those of that server (the feed reads all
    /// of them).
    pub fn letterboxd_follows(&self, guild_id: Option<GuildId>) -> Vec<LetterboxdFollow> {
        let guild = guild_id.map(|id| id.get() as i64);
        self.with_connection(crate::telemetry::DbOp::Follow, |connection| {
            connection
                .prepare(
                    "SELECT channel_id, username, last_entry, guild_id FROM letterboxd_follows
                     WHERE ?1 IS NULL OR guild_id = ?1 ORDER BY username, channel_id",
                )?
                .query_map(params![guild], |row| {
                    Ok(LetterboxdFollow {
                        guild_id: GuildId::new(row.get::<_, i64>(3)? as u64),
                        channel_id: ChannelId::new(row.get::<_, i64>(0)? as u64),
                        username: row.get(1)?,
                        last_entry: row.get::<_, i64>(2)? as u64,
                    })
                })?
                .collect()
        })
        .unwrap_or_else(|err| {
            warn!("Letterboxd follows could not be read: {err}");
            Vec::new()
        })
    }

    /// Accounts followed by at least one channel of the server, unique and sorted by name.
    pub fn letterboxd_guild_users(&self, guild_id: GuildId) -> Vec<String> {
        self.with_connection(crate::telemetry::DbOp::Follow, |connection| {
            connection
                .prepare(
                    "SELECT DISTINCT username FROM letterboxd_follows
                     WHERE guild_id = ?1 ORDER BY username",
                )?
                .query_map(params![guild_id.get() as i64], |row| row.get(0))?
                .collect()
        })
        .unwrap_or_else(|err| {
            warn!("The server's Letterboxd accounts could not be read: {err}");
            Vec::new()
        })
    }

    /// Advances the last entry sent to a channel (never backwards; no effect if the follow was
    /// deleted meanwhile). `false` if the write failed: unless the caller remembers the entry, the
    /// same post repeats every round.
    pub fn set_letterboxd_last_entry(
        &self,
        channel_id: ChannelId,
        username: &str,
        entry: u64,
    ) -> bool {
        let result = self.with_connection(crate::telemetry::DbOp::Follow, |connection| {
            connection.execute(
                "UPDATE letterboxd_follows SET last_entry = ?3
                 WHERE channel_id = ?1 AND username = ?2 AND last_entry < ?3",
                params![channel_id.get() as i64, username, entry as i64],
            )
        });
        result
            .inspect_err(|err| {
                warn!(
                    "Last Letterboxd entry could not be written ({channel_id}, {username}): {err}"
                );
            })
            .is_ok()
    }

    /// Counts a card share of an X account and stores the name of its current avatar emoji (when
    /// the avatar changes the old emoji loses its protection and is eventually deleted).
    pub fn record_avatar_share(&self, handle: &str, emoji: &str, now: i64) {
        let result = self.with_connection(crate::telemetry::DbOp::Avatar, |connection| {
            connection.execute(
                "INSERT INTO avatar_shares (handle, emoji, shares, shared_at) VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(handle) DO UPDATE SET
                     emoji = excluded.emoji, shares = shares + 1, shared_at = excluded.shared_at",
                params![handle, emoji, now],
            )
        });
        if let Err(err) = result {
            warn!("Avatar share could not be written ({handle}): {err}");
        }
    }

    /// Stores whether an X account is verified. An account without a counted share gets a row with 0
    /// shares: its card may be counted a moment later.
    pub fn record_verified(&self, handle: &str, verified: bool, now: i64) {
        let result = self.with_connection(crate::telemetry::DbOp::Avatar, |connection| {
            connection.execute(
                "INSERT INTO avatar_shares (handle, emoji, shares, shared_at, verified)
                 VALUES (?1, '', 0, ?2, ?3)
                 ON CONFLICT(handle) DO UPDATE SET verified = excluded.verified
                 WHERE verified IS NOT excluded.verified",
                params![handle, now, verified],
            )
        });
        if let Err(err) = result {
            warn!("Verified mark could not be written ({handle}): {err}");
        }
    }

    /// Is the X account known to be verified?
    pub fn is_verified(&self, handle: &str) -> bool {
        self.with_connection(crate::telemetry::DbOp::Avatar, |connection| {
            connection
                .prepare("SELECT 1 FROM avatar_shares WHERE handle = ?1 AND verified = 1")?
                .exists([handle])
        })
        .unwrap_or_else(|err| {
            warn!("Verified mark could not be read ({handle}): {err}");
            false
        })
    }

    /// Avatar emojis of the `top` most shared accounts: these are not deleted. The counter table is
    /// limited to [`AVATAR_SHARE_ROWS`] accounts (the least shared are dropped).
    pub fn pinned_avatar_emojis(&self, top: i64) -> Vec<String> {
        self.with_connection(crate::telemetry::DbOp::Avatar, |connection| {
            connection.execute(
                "DELETE FROM avatar_shares WHERE handle NOT IN (
                     SELECT handle FROM avatar_shares
                     ORDER BY shares DESC, shared_at DESC LIMIT ?1)",
                params![AVATAR_SHARE_ROWS],
            )?;
            let mut statement = connection.prepare(
                "SELECT emoji FROM avatar_shares ORDER BY shares DESC, shared_at DESC LIMIT ?1",
            )?;
            statement
                .query_map(params![top], |row| row.get(0))?
                .collect()
        })
        .unwrap_or_else(|err| {
            warn!("Permanent avatars could not be read: {err}");
            Vec::new()
        })
    }

    /// Settings of all servers as `(server id, JSON)`.
    fn guild_settings(&self) -> Result<Vec<(String, String)>, String> {
        self.with_connection(crate::telemetry::DbOp::Settings, |connection| {
            connection
                .prepare("SELECT guild_id, settings FROM guild_settings")?
                .query_map([], |row| {
                    Ok((
                        (row.get::<_, i64>(0)? as u64).to_string(),
                        row.get::<_, String>(1)?,
                    ))
                })?
                .collect()
        })
    }

    /// Writes (`Some`) or deletes (`None`) server settings; all rows or none.
    fn save_guild_settings(&self, rows: &[(GuildId, Option<String>)]) -> Result<(), String> {
        self.with_connection(crate::telemetry::DbOp::Settings, |connection| {
            let transaction = connection.unchecked_transaction()?;
            for (guild, settings) in rows {
                let guild = guild.get() as i64;
                match settings {
                    Some(settings) => transaction.execute(
                        "INSERT INTO guild_settings (guild_id, settings) VALUES (?1, ?2)
                         ON CONFLICT(guild_id) DO UPDATE SET settings = excluded.settings",
                        params![guild, settings],
                    )?,
                    None => transaction.execute(
                        "DELETE FROM guild_settings WHERE guild_id = ?1",
                        params![guild],
                    )?,
                };
            }
            transaction.commit()
        })
    }

    /// Deletes everything kept for a server the bot has left, except its settings (those go
    /// through `settings::update_guild`).
    fn forget_guild(&self, guild_id: GuildId) -> Result<usize, String> {
        self.with_connection(crate::telemetry::DbOp::Follow, |connection| {
            connection.execute(
                "DELETE FROM letterboxd_follows WHERE guild_id = ?1",
                params![guild_id.get() as i64],
            )
        })
    }

    fn remember_user_locale(&self, user: UserId, locale: &str) -> Result<usize, String> {
        self.with_connection(crate::telemetry::DbOp::Locale, |connection| {
            connection.execute(
                "INSERT INTO user_locales (user_id, locale) VALUES (?1, ?2)
                 ON CONFLICT(user_id) DO UPDATE SET locale = excluded.locale
                     WHERE locale <> excluded.locale",
                params![user.get() as i64, locale],
            )
        })
    }

    fn user_locale(&self, user: UserId) -> Result<Option<String>, String> {
        self.with_connection(crate::telemetry::DbOp::Locale, |connection| {
            connection
                .query_row(
                    "SELECT locale FROM user_locales WHERE user_id = ?1",
                    params![user.get() as i64],
                    |row| row.get(0),
                )
                .optional()
        })
    }

    /// Runs a single query on the locked connection.
    fn with_connection<T>(
        &self,
        op: crate::telemetry::DbOp,
        query: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
    ) -> Result<T, String> {
        let started = std::time::Instant::now();
        // A poisoned lock is recovered: the SQLite connection is consistent even after a panic
        // mid-query; otherwise a single panic would disable the store until a restart.
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = query(&connection).map_err(|err| err.to_string());
        crate::telemetry::db_op(op, started.elapsed(), result.is_ok());
        result
    }
}

/// Checks that the prepared statement is read-only and turns at most `limit` rows into JSON.
fn run_readonly(
    connection: &Connection,
    sql: &str,
    limit: usize,
) -> Result<QueryResult, rusqlite::Error> {
    let mut statement = connection.prepare(sql)?;
    if !statement.readonly() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let columns = statement
        .column_names()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut rows = statement.query([])?;
    let mut values = Vec::new();
    let mut truncated = false;
    while let Some(row) = rows.next()? {
        if values.len() >= limit {
            truncated = true;
            break;
        }
        values.push(
            (0..columns.len())
                .map(|index| Ok(value_to_json(row.get_ref(index)?)))
                .collect::<Result<Vec<_>, rusqlite::Error>>()?,
        );
    }
    let returned = values.len();
    Ok(QueryResult {
        columns,
        rows: values,
        returned,
        truncated,
    })
}

/// Writes a card record (message → sharing user). A light counter triggers pruning of the oldest
/// records.
pub fn remember_card(
    message_id: MessageId,
    channel_id: ChannelId,
    author_id: UserId,
    source_url: &str,
) {
    let Some(db) = database() else {
        return;
    };
    db.remember_with_source(message_id, channel_id, author_id, None, Some(source_url));
    count_write(db);
}

/// Increments the write counter; prunes the oldest records once per [`PRUNE_EVERY`] writes.
fn count_write(db: &Db) {
    if WRITES.fetch_add(1, Ordering::Relaxed) + 1 >= PRUNE_EVERY {
        WRITES.store(0, Ordering::Relaxed);
        prune_db(db);
    }
}

/// Records a card with its source message (to follow edits/deletions).
pub fn remember_card_for_source(
    message_id: MessageId,
    channel_id: ChannelId,
    author_id: UserId,
    source_id: MessageId,
    source_url: &str,
) {
    let Some(db) = database() else {
        return;
    };
    db.remember_with_source(
        message_id,
        channel_id,
        author_id,
        Some(source_id),
        Some(source_url),
    );
    count_write(db);
}

/// The cards made from this source message.
pub fn cards_for_source(source_id: MessageId) -> Vec<SourceCard> {
    database().map_or_else(Vec::new, |db| db.cards_for_source(source_id))
}

/// `None` if the choice could not be saved.
pub fn toggle_ignored(user: UserId) -> Option<bool> {
    database()?
        .toggle_ignored(user)
        .inspect_err(|err| warn!("Opt-out could not be saved: {err}"))
        .ok()
}

/// Did the user opt out of automatic cards?
pub fn is_ignored(user: UserId) -> bool {
    database().is_some_and(|db| {
        db.is_ignored(user)
            .inspect_err(|err| warn!("Opt-out could not be read: {err}"))
            .unwrap_or(false)
    })
}

/// Deletes the record (when the message is deleted from Discord).
pub fn forget_card(message_id: MessageId) {
    if let Some(db) = database() {
        db.forget(message_id);
    }
}

/// Moves the card record to a new message id.
pub fn move_card(from: MessageId, to: MessageId) {
    if let Some(db) = database() {
        db.move_card(from, to);
    }
}

pub fn follow_letterboxd(
    guild_id: GuildId,
    channel_id: ChannelId,
    username: &str,
    last_entry: u64,
    limit: i64,
) -> FollowOutcome {
    database().map_or(FollowOutcome::Failed, |db| {
        db.follow_letterboxd(guild_id, channel_id, username, last_entry, limit)
    })
}

pub fn unfollow_letterboxd(channel_id: ChannelId, username: &str) -> bool {
    database().is_some_and(|db| db.unfollow_letterboxd(channel_id, username))
}

pub fn letterboxd_guild_users(guild_id: GuildId) -> Vec<String> {
    database().map_or_else(Vec::new, |db| db.letterboxd_guild_users(guild_id))
}

pub fn letterboxd_follows(guild_id: Option<GuildId>) -> Vec<LetterboxdFollow> {
    database().map_or_else(Vec::new, |db| db.letterboxd_follows(guild_id))
}

pub fn set_letterboxd_last_entry(channel_id: ChannelId, username: &str, entry: u64) -> bool {
    database().is_some_and(|db| db.set_letterboxd_last_entry(channel_id, username, entry))
}

const NOT_OPEN: &str = "the record database is not open";

pub fn guild_settings() -> Result<Vec<(String, String)>, String> {
    let db = database().ok_or(NOT_OPEN)?;
    db.guild_settings()
}

pub fn save_guild_settings(rows: &[(GuildId, Option<String>)]) -> Result<(), String> {
    let db = database().ok_or(NOT_OPEN)?;
    db.save_guild_settings(rows)
}

pub fn forget_guild(guild_id: GuildId) {
    if let Some(Err(err)) = database().map(|db| db.forget_guild(guild_id)) {
        warn!("Records of the left server could not be deleted ({guild_id}): {err}");
    }
}

pub fn remember_user_locale(user: UserId, locale: &str) {
    if let Some(Err(err)) = database().map(|db| db.remember_user_locale(user, locale)) {
        warn!("User language could not be written: {err}");
    }
}

/// Discord client language the user last used the bot with.
pub fn user_locale(user: UserId) -> Option<String> {
    database()?
        .user_locale(user)
        .inspect_err(|err| warn!("User language could not be read: {err}"))
        .ok()
        .flatten()
}

/// User who shared the card.
pub fn card_author(message_id: MessageId) -> Option<UserId> {
    database().and_then(|db| db.author(message_id))
}

pub fn record_avatar_share(handle: &str, emoji: &str) {
    if let Some(db) = database() {
        db.record_avatar_share(handle, emoji, now_unix());
    }
}

pub fn record_verified(handle: &str, verified: bool) {
    if let Some(db) = database() {
        db.record_verified(handle, verified, now_unix());
    }
}

pub fn is_verified(handle: &str) -> bool {
    database().is_some_and(|db| db.is_verified(handle))
}

pub fn pinned_avatar_emojis(top: i64) -> Vec<String> {
    database().map_or_else(Vec::new, |db| db.pinned_avatar_emojis(top))
}

/// The link the card was made from.
pub fn card_source_url(message_id: MessageId) -> Option<String> {
    database().and_then(|db| db.source_url(message_id))
}

/// Is there a record for this message?
pub fn is_card(message_id: MessageId) -> bool {
    database().is_some_and(|db| db.contains(message_id))
}

/// Prepares the record database (schema + pruning) and logs a summary.
///
/// **Returns an error** if opening failed; the caller must stop the startup (no panic/abort).
pub fn init() -> Result<(), String> {
    init_with(DB.as_ref())
}

/// Decision core of [`init`]: pure and testable (the open error reaches startup unchanged).
fn init_with(database: Result<&Db, &String>) -> Result<(), String> {
    let db = database.map_err(Clone::clone)?;
    if db.path() == ":memory:" && !cfg!(test) {
        return Err(
            "persistent SQLite could not be opened; refusing to start with an ephemeral in-memory store".to_string(),
        );
    }
    info!(
        "Record database ready: {} ({} card records)",
        db.path(),
        db.count()
    );
    prune_db(db);
    Ok(())
}

/// Prunes the oldest records (deletes nothing below the limit).
fn prune_db(db: &Db) {
    let removed = db.prune(MAX_RECORDS);
    if removed > 0 {
        info!(
            "Record database pruned: {} old card records deleted",
            removed
        );
    }
}

/// Database path: `BOTGEK_DB_PATH` → `botgek.db` in the working directory. Tests use an in-memory
/// database, so nothing leaks into the real file or between tests.
fn default_path() -> String {
    if cfg!(test) {
        return ":memory:".to_string();
    }

    std::env::var("BOTGEK_DB_PATH")
        .map(|path| path.trim().to_string())
        .ok()
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| DEFAULT_DB_FILE.to_string())
}

/// Turns an SQLite value into JSON. BLOB content is represented by size only on purpose: diagnostic
/// queries must not dump binary data.
fn value_to_json(value: rusqlite::types::ValueRef<'_>) -> serde_json::Value {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(number) => serde_json::Value::from(number),
        ValueRef::Real(number) => serde_json::Number::from_f64(number)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        ValueRef::Text(text) => {
            serde_json::Value::String(String::from_utf8_lossy(text).into_owned())
        }
        ValueRef::Blob(blob) => serde_json::Value::String(format!("<blob {} bytes>", blob.len())),
    }
}

fn now_unix() -> i64 {
    i64::try_from(crate::utils::unix_secs()).unwrap_or(i64::MAX)
}

/// Path of a temporary test file (removed with `cleanup` afterwards).
#[cfg(test)]
fn test_db_path(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("botgek-store-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temporary directory");
    dir.join(format!("{name}.db"))
}

#[cfg(test)]
fn cleanup(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let candidate = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
        if candidate.exists() {
            let _ = std::fs::remove_file(candidate);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_test(path: &str) -> Db {
        Db::open(path).expect("test database")
    }

    impl Db {
        fn card_for_source(&self, source_id: MessageId) -> Option<SourceCard> {
            self.cards_for_source(source_id).into_iter().next()
        }
    }

    #[test]
    fn link_total_survives_deletion_pruning_and_reopening() {
        let path = test_db_path("links");
        cleanup(&path);
        let name = path.display().to_string();
        let (channel, user) = (ChannelId::new(1), UserId::new(1));
        {
            let db = open_test(&name);
            // A database from before the counter starts with its existing cards.
            db.remember(MessageId::new(1), channel, user);
            let reset = "DROP TABLE counters; DROP TRIGGER count_links;";
            db.connection.lock().unwrap().execute_batch(reset).unwrap();
        }
        let db = open_test(&name);
        assert_eq!(db.converted_links(), Ok(1));
        db.remember(MessageId::new(2), channel, user);
        db.remember(MessageId::new(2), channel, user);
        db.move_card(MessageId::new(2), MessageId::new(3));
        assert_eq!(db.converted_links(), Ok(2), "the same card counts once");
        db.forget(MessageId::new(3));
        db.prune(0);
        drop(db);
        assert_eq!(open_test(&name).converted_links(), Ok(2));
        cleanup(&path);
    }

    #[test]
    fn guild_settings_and_user_locales_round_trip() {
        let db = open_test(":memory:");
        let (a, b) = (GuildId::new(1), GuildId::new(u64::MAX));
        db.save_guild_settings(&[(a, Some("{}".into())), (b, Some("old".into()))])
            .unwrap();
        db.save_guild_settings(&[(a, None), (b, Some("new".into()))])
            .unwrap();
        assert_eq!(
            db.guild_settings().unwrap(),
            [(u64::MAX.to_string(), "new".to_string())]
        );

        let user = UserId::new(5);
        assert_eq!(db.user_locale(user).unwrap(), None);
        db.remember_user_locale(user, "tr").unwrap();
        db.remember_user_locale(user, "en-US").unwrap();
        assert_eq!(db.user_locale(user).unwrap().as_deref(), Some("en-US"));
    }

    #[test]
    fn one_source_can_have_several_cards_and_opting_out_toggles() {
        let db = open_test(":memory:");
        let (source, channel, user) = (MessageId::new(9), ChannelId::new(1), UserId::new(1));
        for card in [12, 11] {
            db.remember_with_source(MessageId::new(card), channel, user, Some(source), Some("u"));
        }
        let ids: Vec<u64> = db
            .cards_for_source(source)
            .iter()
            .map(|card| card.card_id.get())
            .collect();
        assert_eq!(ids, [11, 12]);

        assert_eq!(db.is_ignored(user), Ok(false));
        assert_eq!(db.toggle_ignored(user), Ok(true));
        assert_eq!(db.is_ignored(user), Ok(true));
        assert_eq!(db.toggle_ignored(user), Ok(false));
        assert_eq!(db.is_ignored(user), Ok(false));
    }

    #[test]
    fn leaving_a_server_removes_only_its_follows() {
        let db = open_test(":memory:");
        for guild in [1, 2] {
            db.follow_letterboxd(GuildId::new(guild), ChannelId::new(guild), "user", 0, 5);
        }
        db.forget_guild(GuildId::new(1)).unwrap();
        let left = db.letterboxd_follows(None);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].channel_id, ChannelId::new(2));
    }

    #[test]
    fn most_shared_accounts_keep_their_current_avatar_emoji() {
        let db = open_test(":memory:");
        for _ in 0..3 {
            db.record_avatar_share("frequent", "xav_1", 10);
        }
        db.record_avatar_share("rare", "xav_2", 20);
        db.record_avatar_share("orta", "xav_3", 30);
        db.record_avatar_share("orta", "xav_3", 30);
        assert_eq!(db.pinned_avatar_emojis(2), ["xav_1", "xav_3"]);
        // The avatar changed: the new emoji is protected, the old one no longer; the counter goes
        // on.
        db.record_avatar_share("frequent", "xav_9", 40);
        assert_eq!(db.pinned_avatar_emojis(1), ["xav_9"]);
    }

    #[test]
    fn verified_mark_is_kept_next_to_the_share_counter() {
        let db = open_test(":memory:");
        // The mark may arrive before or after the share is counted.
        db.record_verified("early", true, 10);
        db.record_avatar_share("early", "xav_1", 20);
        db.record_avatar_share("late", "xav_2", 30);
        assert!(!db.is_verified("late"), "unknown");
        db.record_verified("late", true, 40);
        assert!(db.is_verified("early") && db.is_verified("late"));
        assert_eq!(db.pinned_avatar_emojis(2), ["xav_2", "xav_1"]);
        db.record_verified("late", false, 50);
        assert!(!db.is_verified("late"), "the account lost its mark");
        assert!(!db.is_verified("stranger"));
    }

    /// An endless query is interrupted and the connection stays usable.
    #[test]
    fn runaway_diagnostic_query_is_interrupted() {
        let db = open_test(":memory:");
        let started = std::time::Instant::now();
        let result = db.query_readonly(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
             SELECT count(*) FROM c",
            10,
        );
        assert!(result.is_err());
        assert!(started.elapsed() < QUERY_TIMEOUT * 3);
        let ok = db
            .query_readonly("SELECT 1", 10)
            .expect("the connection must be usable");
        assert_eq!(ok.rows, vec![vec![serde_json::json!(1)]]);
    }

    #[test]
    fn letterboxd_follow_lifecycle_and_guild_limit() {
        let db = open_test(":memory:");
        let (guild, channel) = (GuildId::new(1), ChannelId::new(10));
        assert_eq!(
            db.follow_letterboxd(guild, channel, "ana", 5, 2),
            FollowOutcome::Added
        );
        assert_eq!(
            db.follow_letterboxd(guild, channel, "ana", 9, 2),
            FollowOutcome::Exists
        );
        db.follow_letterboxd(guild, ChannelId::new(11), "ana", 0, 2);
        assert_eq!(
            db.follow_letterboxd(guild, channel, "bob", 0, 2),
            FollowOutcome::Full
        );

        assert!(db.set_letterboxd_last_entry(channel, "ana", 7));
        assert!(db.set_letterboxd_last_entry(channel, "ana", 6)); // never goes back
        let follows = db.letterboxd_follows(Some(guild));
        assert_eq!(follows.len(), 2);
        let first = follows.iter().find(|f| f.channel_id == channel).unwrap();
        assert_eq!((first.guild_id, first.last_entry), (guild, 7));
        assert_eq!(db.letterboxd_follows(None).len(), 2);
        assert!(db.letterboxd_follows(Some(GuildId::new(2))).is_empty());
        assert_eq!(db.letterboxd_guild_users(guild), vec!["ana".to_string()]);
        assert!(db.letterboxd_guild_users(GuildId::new(2)).is_empty());

        assert!(db.unfollow_letterboxd(channel, "ana"));
        assert!(!db.unfollow_letterboxd(channel, "ana"));
        db.with_connection(crate::telemetry::DbOp::Query, |connection| {
            connection.pragma_update(None, "query_only", true)
        })
        .unwrap();
        assert!(
            !db.set_letterboxd_last_entry(ChannelId::new(11), "ana", 8),
            "a failed write must be reported"
        );
        assert_eq!(db.letterboxd_follows(Some(guild)).len(), 1);
    }

    #[test]
    fn moved_card_keeps_author_and_source() {
        let db = open_test(":memory:");
        db.remember_with_source(
            MessageId::new(1),
            ChannelId::new(9),
            UserId::new(42),
            Some(MessageId::new(7)),
            Some("https://x.com/u/status/1"),
        );
        db.move_card(MessageId::new(1), MessageId::new(2));

        assert!(!db.contains(MessageId::new(1)));
        assert_eq!(db.author(MessageId::new(2)), Some(UserId::new(42)));
        let card = db
            .card_for_source(MessageId::new(7))
            .expect("the source must be kept");
        assert_eq!(card.card_id, MessageId::new(2));
        assert_eq!(card.source_url, "https://x.com/u/status/1");
        assert_eq!(
            db.source_url(MessageId::new(2)).as_deref(),
            Some("https://x.com/u/status/1")
        );

        // A card without a source message carries its link too; an old record has none.
        db.remember_with_source(
            MessageId::new(3),
            ChannelId::new(9),
            UserId::new(42),
            None,
            Some("https://open.spotify.com/track/abc"),
        );
        assert_eq!(
            db.source_url(MessageId::new(3)).as_deref(),
            Some("https://open.spotify.com/track/abc")
        );
        assert!(db.card_for_source(MessageId::new(3)).is_none());
        db.remember(MessageId::new(4), ChannelId::new(9), UserId::new(42));
        assert_eq!(db.source_url(MessageId::new(4)), None);
    }

    #[test]
    fn records_survive_reopening_the_file() {
        let path = test_db_path("persistence");
        cleanup(&path);
        let path_str = path.display().to_string();

        {
            let db = open_test(&path_str);
            db.remember(MessageId::new(1_000), ChannelId::new(9), UserId::new(42));
            assert_eq!(db.count(), 1);
        }

        // The bot restarted: a new connection must see the same record.
        let reopened = open_test(&path_str);
        assert_eq!(
            reopened.author(MessageId::new(1_000)),
            Some(UserId::new(42))
        );
        assert!(reopened.contains(MessageId::new(1_000)));
        assert_eq!(reopened.author(MessageId::new(2_000)), None);
        assert!(!reopened.contains(MessageId::new(2_000)));

        cleanup(&path);
    }

    /// When the original could not be deleted, the source is attached later to a card written
    /// without one.
    #[test]
    fn source_can_be_attached_to_an_existing_card() {
        let db = open_test(":memory:");
        let url = "https://x.com/u/status/1";
        db.remember_with_source(
            MessageId::new(20),
            ChannelId::new(1),
            UserId::new(2),
            None,
            Some(url),
        );
        assert_eq!(db.card_for_source(MessageId::new(10)), None);
        db.remember_with_source(
            MessageId::new(20),
            ChannelId::new(1),
            UserId::new(2),
            Some(MessageId::new(10)),
            Some(url),
        );
        let card = db
            .card_for_source(MessageId::new(10))
            .expect("the card must be found");
        assert_eq!(
            (card.card_id, card.source_url.as_str()),
            (MessageId::new(20), url)
        );
        assert_eq!(db.author(MessageId::new(20)), Some(UserId::new(2)));
    }

    #[test]
    fn card_is_found_by_its_source_message() {
        let db = open_test(":memory:");
        db.remember_with_source(
            MessageId::new(20),
            ChannelId::new(1),
            UserId::new(2),
            Some(MessageId::new(10)),
            Some("https://x.com/u/status/1"),
        );
        // Writing again without a source must not delete an existing mapping.
        db.remember(MessageId::new(20), ChannelId::new(1), UserId::new(2));

        let card = db
            .card_for_source(MessageId::new(10))
            .expect("the card must be found");
        assert_eq!(card.card_id, MessageId::new(20));
        assert_eq!(card.source_url, "https://x.com/u/status/1");
        assert_eq!(db.card_for_source(MessageId::new(11)), None);

        db.forget(MessageId::new(20));
        assert_eq!(db.card_for_source(MessageId::new(10)), None);
    }

    #[test]
    fn old_schema_gains_new_columns() {
        let path = test_db_path("migrate_source");
        cleanup(&path);
        {
            let connection = Connection::open(&path).expect("old database");
            connection
                .execute_batch(
                    "CREATE TABLE cards (
                         message_id INTEGER PRIMARY KEY,
                         channel_id INTEGER NOT NULL,
                         author_id  INTEGER NOT NULL,
                         created_at INTEGER NOT NULL
                     );
                     INSERT INTO cards VALUES (5, 1, 2, 0);
                     CREATE TABLE avatar_shares (
                         handle    TEXT    PRIMARY KEY,
                         emoji     TEXT    NOT NULL,
                         shares    INTEGER NOT NULL,
                         shared_at INTEGER NOT NULL
                     );
                     INSERT INTO avatar_shares VALUES ('old', 'xav_1', 7, 0);",
                )
                .expect("old schema");
        }
        let db = open_test(&path.display().to_string());
        assert!(
            db.contains(MessageId::new(5)),
            "the old record must be kept"
        );
        db.remember_with_source(
            MessageId::new(6),
            ChannelId::new(1),
            UserId::new(2),
            Some(MessageId::new(7)),
            Some("u"),
        );
        assert!(db.card_for_source(MessageId::new(7)).is_some());
        db.record_verified("old", true, 1);
        assert!(db.is_verified("old"));
        assert_eq!(db.pinned_avatar_emojis(1), ["xav_1"]);
        cleanup(&path);
    }

    #[test]
    fn forgetting_a_card_removes_only_that_record() {
        let path = test_db_path("forget");
        cleanup(&path);
        let db = open_test(&path.display().to_string());

        db.remember(MessageId::new(11), ChannelId::new(1), UserId::new(2));
        db.remember(MessageId::new(12), ChannelId::new(1), UserId::new(3));
        db.forget(MessageId::new(11));

        assert!(!db.contains(MessageId::new(11)));
        assert_eq!(db.author(MessageId::new(12)), Some(UserId::new(3)));
        assert_eq!(db.count(), 1);

        cleanup(&path);
    }

    #[test]
    fn pruning_keeps_the_newest_records() {
        let path = test_db_path("prune");
        cleanup(&path);
        let db = open_test(&path.display().to_string());

        for id in 1..=5u64 {
            db.remember(MessageId::new(id), ChannelId::new(1), UserId::new(7));
        }
        assert_eq!(db.prune(3), 2, "the two oldest records must be deleted");

        assert!(!db.contains(MessageId::new(1)));
        assert!(!db.contains(MessageId::new(2)));
        for id in 3..=5u64 {
            assert!(db.contains(MessageId::new(id)), "{id} must stay");
        }
        // Below the limit nothing is deleted.
        assert_eq!(db.prune(10), 0);

        cleanup(&path);
    }

    #[test]
    fn opening_an_unreachable_path_fails_instead_of_going_ephemeral() {
        let path = std::env::temp_dir()
            .join(format!("botgek-store-missing-{}", std::process::id()))
            .join("database.db");
        assert!(Db::open(&path.display().to_string()).is_err());
    }

    #[test]
    fn startup_returns_open_failures_instead_of_aborting() {
        // `init` must pass the open error to startup **unchanged** (a panic/abort would hide the
        // diagnostics).
        let failure =
            "persistent SQLite database could not be opened (/no-such-dir/x.db): unable to open"
                .to_string();
        assert_eq!(init_with(Err(&failure)), Err(failure));
    }

    #[test]
    fn startup_accepts_the_memory_store_used_by_tests() {
        let db = open_test(":memory:");
        assert!(init_with(Ok(&db)).is_ok());
    }

    #[test]
    fn readonly_query_returns_columns_and_rejects_writes() {
        let db = open_test(":memory:");
        db.remember(MessageId::new(11), ChannelId::new(1), UserId::new(2));

        let result = db
            .query_readonly(
                "SELECT message_id, author_id FROM cards ORDER BY message_id",
                10,
            )
            .expect("a read-only query must work");
        assert_eq!(result.columns, vec!["message_id", "author_id"]);
        assert_eq!(result.returned, 1);
        assert!(!result.truncated);
        assert_eq!(result.rows[0][1], serde_json::json!(2));

        assert!(
            db.query_readonly("DELETE FROM cards", 10).is_err(),
            "a write statement must be rejected"
        );
        assert!(
            db.query_readonly("SELECT 1; DROP TABLE cards", 10).is_err(),
            "input with several statements must be rejected"
        );
    }

    #[test]
    fn readonly_query_truncates_at_the_requested_limit() {
        let db = open_test(":memory:");
        for id in 1..=5u64 {
            db.remember(MessageId::new(id), ChannelId::new(1), UserId::new(7));
        }
        let result = db
            .query_readonly("SELECT message_id FROM cards ORDER BY message_id", 2)
            .expect("the query must work");
        assert_eq!(result.returned, 2);
        assert!(result.truncated);
    }
}
