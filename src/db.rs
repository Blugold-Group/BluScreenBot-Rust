use rusqlite::{Connection, OptionalExtension, Result, params};
use std::sync::{Arc, Mutex, MutexGuard};

// ponytail: one global lock around SQLite; fine at club scale, use a pool if it ever contends.
// Clone shares the same connection (the cleanup task holds a clone).
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

pub struct ReactionRole {
    pub role_id: u64,
    pub review: bool,
    pub ping_role_id: Option<u64>,
}

pub struct WebhookMessage {
    pub channel_id: u64,
    pub url: String,
    pub message_id: u64,
}

// SQLite stores signed 64-bit ints; Discord snowflakes fit, so round-trip through i64.
fn s(id: u64) -> i64 {
    id as i64
}

impl Db {
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS admin_roles(
                guild_id INTEGER, role_id INTEGER, PRIMARY KEY(guild_id, role_id));
             CREATE TABLE IF NOT EXISTS reaction_roles(
                message_id INTEGER, emoji TEXT, emoji_raw TEXT NOT NULL,
                guild_id INTEGER NOT NULL, channel_id INTEGER NOT NULL, role_id INTEGER NOT NULL,
                review INTEGER NOT NULL, ping_role_id INTEGER,
                PRIMARY KEY(message_id, emoji));
             CREATE TABLE IF NOT EXISTS webhook_messages(
                guild_id INTEGER, name TEXT, channel_id INTEGER NOT NULL,
                webhook_url TEXT NOT NULL, message_id INTEGER NOT NULL,
                PRIMARY KEY(guild_id, name));
             CREATE TABLE IF NOT EXISTS approvals(
                guild_id INTEGER, user_id INTEGER, role_id INTEGER,
                PRIMARY KEY(guild_id, user_id, role_id));
             CREATE TABLE IF NOT EXISTS thread_deletions(
                thread_id INTEGER PRIMARY KEY, decided_at INTEGER NOT NULL,
                warned INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS review_threads(
                guild_id INTEGER, user_id INTEGER, thread_id INTEGER NOT NULL,
                panel_id INTEGER NOT NULL, PRIMARY KEY(guild_id, user_id));
             CREATE TABLE IF NOT EXISTS review_roles(
                guild_id INTEGER, user_id INTEGER, role_id INTEGER,
                PRIMARY KEY(guild_id, user_id, role_id));
             CREATE TABLE IF NOT EXISTS truthnuke_gifs(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                guild_id INTEGER NOT NULL, url TEXT NOT NULL, added_by INTEGER,
                UNIQUE(guild_id, url));",
        )?;
        // Older databases predate `added_by`. Errors only when the column already exists.
        let _ = conn.execute("ALTER TABLE truthnuke_gifs ADD COLUMN added_by INTEGER", []);
        // One-time migration from per-role review rows, so open requests survive the upgrade.
        // Errors only when there's nothing to migrate (table already gone), so ignore them.
        let _ = conn.execute_batch(
            "INSERT OR IGNORE INTO review_roles SELECT guild_id, user_id, role_id FROM pending_reviews;
             DROP TABLE pending_reviews;",
        );
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap()
    }

    // --- admin roles ---

    pub fn admin_roles(&self, guild: u64) -> Result<Vec<u64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT role_id FROM admin_roles WHERE guild_id = ?1")?;
        stmt.query_map([s(guild)], |r| r.get::<_, i64>(0).map(|v| v as u64))?
            .collect()
    }

    pub fn add_admin_role(&self, guild: u64, role: u64) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO admin_roles VALUES (?1, ?2)",
            params![s(guild), s(role)],
        )?;
        Ok(())
    }

    pub fn remove_admin_role(&self, guild: u64, role: u64) -> Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM admin_roles WHERE guild_id = ?1 AND role_id = ?2",
            params![s(guild), s(role)],
        )? > 0)
    }

    // --- reaction roles ---

    #[allow(clippy::too_many_arguments)]
    pub fn set_reaction_role(
        &self,
        guild: u64,
        channel: u64,
        message: u64,
        emoji: &str,
        emoji_raw: &str,
        role: u64,
        review: bool,
        ping_role: Option<u64>,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO reaction_roles
             (message_id, emoji, emoji_raw, guild_id, channel_id, role_id, review, ping_role_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                s(message),
                emoji,
                emoji_raw,
                s(guild),
                s(channel),
                s(role),
                review,
                ping_role.map(s)
            ],
        )?;
        Ok(())
    }

    pub fn get_reaction_role(&self, message: u64, emoji: &str) -> Result<Option<ReactionRole>> {
        self.conn()
            .query_row(
                "SELECT role_id, review, ping_role_id FROM reaction_roles
                 WHERE message_id = ?1 AND emoji = ?2",
                params![s(message), emoji],
                |r| {
                    Ok(ReactionRole {
                        role_id: r.get::<_, i64>(0)? as u64,
                        review: r.get(1)?,
                        ping_role_id: r.get::<_, Option<i64>>(2)?.map(|v| v as u64),
                    })
                },
            )
            .optional()
    }

    /// Drop every reaction role on a message; returns how many there were.
    pub fn remove_message_roles(&self, message: u64) -> Result<usize> {
        self.conn().execute(
            "DELETE FROM reaction_roles WHERE message_id = ?1",
            [s(message)],
        )
    }

    pub fn remove_reaction_role(&self, message: u64, emoji: &str) -> Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM reaction_roles WHERE message_id = ?1 AND emoji = ?2",
            params![s(message), emoji],
        )? > 0)
    }

    /// (channel_id, message_id, emoji_raw, role_id, review, ping_role_id) for a guild.
    #[allow(clippy::type_complexity)]
    pub fn list_reaction_roles(
        &self,
        guild: u64,
    ) -> Result<Vec<(u64, u64, String, u64, bool, Option<u64>)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT channel_id, message_id, emoji_raw, role_id, review, ping_role_id
             FROM reaction_roles WHERE guild_id = ?1",
        )?;
        stmt.query_map([s(guild)], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, i64>(1)? as u64,
                r.get(2)?,
                r.get::<_, i64>(3)? as u64,
                r.get(4)?,
                r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
            ))
        })?
        .collect()
    }

    /// (emoji_raw, role_id, review) on one message, oldest first.
    pub fn message_roles(&self, message: u64) -> Result<Vec<(String, u64, bool)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT emoji_raw, role_id, review FROM reaction_roles
             WHERE message_id = ?1 ORDER BY rowid",
        )?;
        stmt.query_map([s(message)], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?))
        })?
        .collect()
    }

    /// Every (channel_id, message_id, emoji_raw) whose reaction grants `role`.
    pub fn reaction_sources(&self, role: u64) -> Result<Vec<(u64, u64, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT channel_id, message_id, emoji_raw FROM reaction_roles WHERE role_id = ?1",
        )?;
        stmt.query_map([s(role)], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, i64>(1)? as u64,
                r.get(2)?,
            ))
        })?
        .collect()
    }

    // --- review approvals (remembered so re-reacting skips review) ---

    pub fn add_approval(&self, guild: u64, user: u64, role: u64) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO approvals VALUES (?1, ?2, ?3)",
            params![s(guild), s(user), s(role)],
        )?;
        Ok(())
    }

    pub fn is_approved(&self, guild: u64, user: u64, role: u64) -> Result<bool> {
        self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM approvals
             WHERE guild_id = ?1 AND user_id = ?2 AND role_id = ?3)",
            params![s(guild), s(user), s(role)],
            |r| r.get(0),
        )
    }

    // --- open reviews: one thread per person, holding every role they're waiting on ---

    /// False if that role is already waiting for review.
    pub fn add_review_role(&self, guild: u64, user: u64, role: u64) -> Result<bool> {
        Ok(self.conn().execute(
            "INSERT OR IGNORE INTO review_roles VALUES (?1, ?2, ?3)",
            params![s(guild), s(user), s(role)],
        )? > 0)
    }

    pub fn remove_review_role(&self, guild: u64, user: u64, role: u64) -> Result<()> {
        self.conn().execute(
            "DELETE FROM review_roles WHERE guild_id = ?1 AND user_id = ?2 AND role_id = ?3",
            params![s(guild), s(user), s(role)],
        )?;
        Ok(())
    }

    /// Roles waiting for review, in request order.
    pub fn review_roles(&self, guild: u64, user: u64) -> Result<Vec<u64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT role_id FROM review_roles WHERE guild_id = ?1 AND user_id = ?2 ORDER BY rowid",
        )?;
        stmt.query_map(params![s(guild), s(user)], |r| {
            r.get::<_, i64>(0).map(|v| v as u64)
        })?
        .collect()
    }

    pub fn set_review_thread(&self, guild: u64, user: u64, thread: u64, panel: u64) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO review_threads VALUES (?1, ?2, ?3, ?4)",
            params![s(guild), s(user), s(thread), s(panel)],
        )?;
        Ok(())
    }

    /// (thread_id, panel message id) of the person's open review, if any.
    pub fn review_thread(&self, guild: u64, user: u64) -> Result<Option<(u64, u64)>> {
        self.conn()
            .query_row(
                "SELECT thread_id, panel_id FROM review_threads WHERE guild_id = ?1 AND user_id = ?2",
                params![s(guild), s(user)],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
            )
            .optional()
    }

    pub fn remove_review_thread(&self, guild: u64, user: u64) -> Result<()> {
        self.conn().execute(
            "DELETE FROM review_threads WHERE guild_id = ?1 AND user_id = ?2",
            params![s(guild), s(user)],
        )?;
        Ok(())
    }

    // --- review threads scheduled for deletion ---

    /// `decided_at` is unix seconds.
    pub fn schedule_deletion(&self, thread: u64, decided_at: u64) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO thread_deletions (thread_id, decided_at) VALUES (?1, ?2)",
            params![s(thread), s(decided_at)],
        )?;
        Ok(())
    }

    /// (thread_id, decided_at, warned)
    pub fn pending_deletions(&self) -> Result<Vec<(u64, u64, bool)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT thread_id, decided_at, warned FROM thread_deletions")?;
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, i64>(1)? as u64,
                r.get(2)?,
            ))
        })?
        .collect()
    }

    pub fn mark_warned(&self, thread: u64) -> Result<()> {
        self.conn().execute(
            "UPDATE thread_deletions SET warned = 1 WHERE thread_id = ?1",
            [s(thread)],
        )?;
        Ok(())
    }

    /// Returns whether the thread was scheduled.
    pub fn cancel_deletion(&self, thread: u64) -> Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM thread_deletions WHERE thread_id = ?1",
            [s(thread)],
        )? > 0)
    }

    // --- webhook messages ---

    pub fn set_webhook_message(
        &self,
        guild: u64,
        name: &str,
        channel: u64,
        url: &str,
        message: u64,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO webhook_messages VALUES (?1, ?2, ?3, ?4, ?5)",
            params![s(guild), name, s(channel), url, s(message)],
        )?;
        Ok(())
    }

    pub fn get_webhook_message(&self, guild: u64, name: &str) -> Result<Option<WebhookMessage>> {
        self.conn()
            .query_row(
                "SELECT channel_id, webhook_url, message_id FROM webhook_messages
                 WHERE guild_id = ?1 AND name = ?2",
                params![s(guild), name],
                |r| {
                    Ok(WebhookMessage {
                        channel_id: r.get::<_, i64>(0)? as u64,
                        url: r.get(1)?,
                        message_id: r.get::<_, i64>(2)? as u64,
                    })
                },
            )
            .optional()
    }

    pub fn remove_webhook_message(&self, guild: u64, name: &str) -> Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM webhook_messages WHERE guild_id = ?1 AND name = ?2",
            params![s(guild), name],
        )? > 0)
    }

    /// (name, channel_id) for a guild.
    pub fn list_webhook_messages(&self, guild: u64) -> Result<Vec<(String, u64)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT name, channel_id FROM webhook_messages WHERE guild_id = ?1")?;
        stmt.query_map([s(guild)], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?
            .collect()
    }

    // --- truthnuke gifs ---

    /// Returns the new GIF's id, or `None` if that URL is already stored for the guild.
    pub fn add_truthnuke_gif(&self, guild: u64, url: &str, added_by: u64) -> Result<Option<i64>> {
        self.conn()
            .query_row(
                "INSERT OR IGNORE INTO truthnuke_gifs (guild_id, url, added_by)
                 VALUES (?1, ?2, ?3) RETURNING id",
                params![s(guild), url, s(added_by)],
                |r| r.get(0),
            )
            .optional()
    }

    /// Remove a GIF by id, returning its URL if it existed in this guild.
    pub fn remove_truthnuke_gif_by_id(&self, guild: u64, id: i64) -> Result<Option<String>> {
        self.conn()
            .query_row(
                "DELETE FROM truthnuke_gifs WHERE guild_id = ?1 AND id = ?2 RETURNING url",
                params![s(guild), id],
                |r| r.get(0),
            )
            .optional()
    }

    /// Remove a GIF by URL, returning its id if it existed in this guild.
    pub fn remove_truthnuke_gif_by_url(&self, guild: u64, url: &str) -> Result<Option<i64>> {
        self.conn()
            .query_row(
                "DELETE FROM truthnuke_gifs WHERE guild_id = ?1 AND url = ?2 RETURNING id",
                params![s(guild), url],
                |r| r.get(0),
            )
            .optional()
    }

    /// (id, url, added_by) for a guild, oldest first. `added_by` is None for GIFs added
    /// before it was tracked.
    pub fn list_truthnuke_gifs(&self, guild: u64) -> Result<Vec<(i64, String, Option<u64>)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, url, added_by FROM truthnuke_gifs WHERE guild_id = ?1 ORDER BY id",
        )?;
        stmt.query_map([s(guild)], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, Option<i64>>(2)?.map(|v| v as u64),
            ))
        })?
        .collect()
    }

    pub fn random_truthnuke_gif(&self, guild: u64) -> Result<Option<String>> {
        self.conn()
            .query_row(
                "SELECT url FROM truthnuke_gifs WHERE guild_id = ?1 ORDER BY RANDOM() LIMIT 1",
                [s(guild)],
                |r| r.get(0),
            )
            .optional()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_added_by_to_old_truthnuke_table() {
        let path = std::env::temp_dir().join(format!("bsb-tn-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE truthnuke_gifs(id INTEGER PRIMARY KEY AUTOINCREMENT,
                 guild_id INTEGER NOT NULL, url TEXT NOT NULL, UNIQUE(guild_id, url));
                 INSERT INTO truthnuke_gifs (guild_id, url) VALUES (1, 'https://a.com/x.gif');",
            )
            .unwrap();
        let db = Db::open(path.to_str().unwrap()).unwrap();
        assert_eq!(
            db.list_truthnuke_gifs(1).unwrap(),
            vec![(1, "https://a.com/x.gif".into(), None)]
        );
        db.add_truthnuke_gif(1, "https://a.com/y.gif", 7).unwrap();
        drop(db);
        let db = Db::open(path.to_str().unwrap()).unwrap(); // rerun is safe
        assert_eq!(db.list_truthnuke_gifs(1).unwrap()[1].2, Some(7));
        drop(db);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn migrates_old_pending_reviews() {
        let path = std::env::temp_dir().join(format!("bsb-migrate-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE pending_reviews(guild_id INTEGER, user_id INTEGER, role_id INTEGER,
                 thread_id INTEGER, PRIMARY KEY(guild_id, user_id, role_id));
                 INSERT INTO pending_reviews VALUES (1, 2, 9, 55);",
            )
            .unwrap();
        let db = Db::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.review_roles(1, 2).unwrap(), vec![9]);
        drop(db);
        Db::open(path.to_str().unwrap()).unwrap(); // reopening after migration still works
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn round_trips() {
        let db = Db::open(":memory:").unwrap();
        let big = u64::MAX - 5; // snowflakes above i64::MAX must survive the cast

        db.add_admin_role(1, big).unwrap();
        db.add_admin_role(1, big).unwrap(); // idempotent
        assert_eq!(db.admin_roles(1).unwrap(), vec![big]);
        assert!(db.remove_admin_role(1, big).unwrap());
        assert!(db.admin_roles(1).unwrap().is_empty());

        db.set_reaction_role(1, 2, 3, "123", "<:uwec:123>", 9, true, Some(10))
            .unwrap();
        let rr = db.get_reaction_role(3, "123").unwrap().unwrap();
        assert!(rr.review && rr.role_id == 9 && rr.ping_role_id == Some(10));
        assert!(db.get_reaction_role(3, "nope").unwrap().is_none());
        assert_eq!(
            db.reaction_sources(9).unwrap(),
            vec![(2, 3, "<:uwec:123>".into())]
        );
        assert_eq!(db.list_reaction_roles(1).unwrap().len(), 1);
        assert_eq!(
            db.message_roles(3).unwrap(),
            vec![("<:uwec:123>".into(), 9, true)]
        );
        assert!(db.remove_reaction_role(3, "123").unwrap());
        db.set_reaction_role(1, 2, 4, "x", "x", 9, false, None)
            .unwrap();
        db.set_reaction_role(1, 2, 4, "y", "y", 8, false, None)
            .unwrap();
        assert_eq!(db.remove_message_roles(4).unwrap(), 2);
        assert!(db.message_roles(4).unwrap().is_empty());

        db.set_webhook_message(1, "rules", 2, "https://x", 4)
            .unwrap();
        assert_eq!(
            db.get_webhook_message(1, "rules")
                .unwrap()
                .unwrap()
                .message_id,
            4
        );
        assert_eq!(
            db.list_webhook_messages(1).unwrap(),
            vec![("rules".into(), 2)]
        );
        assert!(db.remove_webhook_message(1, "rules").unwrap());

        assert!(!db.is_approved(1, 2, 9).unwrap());
        db.add_approval(1, 2, 9).unwrap();
        db.add_approval(1, 2, 9).unwrap(); // idempotent
        assert!(db.is_approved(1, 2, 9).unwrap());
        assert!(!db.is_approved(1, 3, 9).unwrap());

        assert!(db.add_review_role(1, 2, 9).unwrap());
        assert!(!db.add_review_role(1, 2, 9).unwrap()); // second react while open
        assert!(db.add_review_role(1, 2, 8).unwrap()); // bundled second role
        assert_eq!(db.review_roles(1, 2).unwrap(), vec![9, 8]);
        db.remove_review_role(1, 2, 9).unwrap();
        assert_eq!(db.review_roles(1, 2).unwrap(), vec![8]);
        assert_eq!(db.review_thread(1, 2).unwrap(), None);
        db.set_review_thread(1, 2, 55, 56).unwrap();
        assert_eq!(db.review_thread(1, 2).unwrap(), Some((55, 56)));
        db.remove_review_thread(1, 2).unwrap();
        assert_eq!(db.review_thread(1, 2).unwrap(), None);

        db.schedule_deletion(7, 1000).unwrap();
        db.mark_warned(7).unwrap();
        assert_eq!(db.pending_deletions().unwrap(), vec![(7, 1000, true)]);
        assert!(db.cancel_deletion(7).unwrap());
        assert!(!db.cancel_deletion(7).unwrap());

        assert_eq!(db.random_truthnuke_gif(1).unwrap(), None);
        assert!(db.list_truthnuke_gifs(1).unwrap().is_empty());
        let id1 = db
            .add_truthnuke_gif(1, "https://tenor.com/view/one-1", 5)
            .unwrap()
            .unwrap();
        assert_eq!(
            db.add_truthnuke_gif(1, "https://tenor.com/view/one-1", 5)
                .unwrap(),
            None
        ); // duplicate in same guild
        let id2 = db
            .add_truthnuke_gif(1, "https://tenor.com/view/two-2", u64::MAX - 1)
            .unwrap()
            .unwrap();
        assert!(id2 > id1);
        let other = db
            .add_truthnuke_gif(2, "https://tenor.com/view/one-1", 5)
            .unwrap()
            .unwrap(); // separate guild
        assert_eq!(
            db.list_truthnuke_gifs(1).unwrap(),
            vec![
                (id1, "https://tenor.com/view/one-1".into(), Some(5)),
                (
                    id2,
                    "https://tenor.com/view/two-2".into(),
                    Some(u64::MAX - 1)
                ),
            ]
        );
        let picked = db.random_truthnuke_gif(1).unwrap().unwrap();
        assert!(
            picked == "https://tenor.com/view/one-1" || picked == "https://tenor.com/view/two-2"
        );
        assert_eq!(db.remove_truthnuke_gif_by_id(1, other).unwrap(), None); // wrong guild
        assert_eq!(
            db.remove_truthnuke_gif_by_id(1, id1).unwrap(),
            Some("https://tenor.com/view/one-1".into())
        );
        assert_eq!(db.remove_truthnuke_gif_by_id(1, id1).unwrap(), None);
        assert_eq!(
            db.remove_truthnuke_gif_by_url(1, "https://tenor.com/view/two-2")
                .unwrap(),
            Some(id2)
        );
        assert_eq!(db.random_truthnuke_gif(1).unwrap(), None);
        assert_eq!(db.list_truthnuke_gifs(2).unwrap().len(), 1);
    }
}
