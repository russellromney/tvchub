//! Database layer for tvchub
//!
//! Uses SQLite for metadata storage. Objects are still stored as files.
//! Compatible with Litestream for continuous replication.

use rusqlite::{Connection, Result, params};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Maximum file size in bytes (5 MB)
pub const MAX_FILE_SIZE: usize = 5 * 1024 * 1024;

/// Database connection wrapper
pub struct Database {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub github_id: i64,
    pub username: String,
    pub avatar_url: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct Repo {
    pub id: i64,
    pub name: String,
    pub owner_id: i64,
    pub owner_username: String,
    pub description: Option<String>,
    pub head_commit: Option<String>,
    pub created_at: String,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub token: String,
    pub user_id: i64,
    pub expires_at: String,
}

impl Database {
    /// Open or create the database
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        let db = Database {
            conn: Mutex::new(conn),
        };
        db.init_schema()?;
        Ok(db)
    }

    /// Initialize the database schema
    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                github_id INTEGER UNIQUE NOT NULL,
                username TEXT UNIQUE NOT NULL,
                avatar_url TEXT,
                created_at TEXT DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                user_id INTEGER NOT NULL REFERENCES users(id),
                expires_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS repos (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                owner_id INTEGER NOT NULL REFERENCES users(id),
                description TEXT,
                head_commit TEXT,
                created_at TEXT DEFAULT (datetime('now')),
                updated_at TEXT,
                UNIQUE(owner_id, name)
            );

            CREATE TABLE IF NOT EXISTS commits (
                hash TEXT PRIMARY KEY,
                repo_id INTEGER NOT NULL REFERENCES repos(id),
                author TEXT NOT NULL,
                message TEXT NOT NULL,
                created_at TEXT DEFAULT (datetime('now'))
            );

            CREATE INDEX IF NOT EXISTS idx_commits_repo ON commits(repo_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);
            CREATE INDEX IF NOT EXISTS idx_repos_owner ON repos(owner_id);
            "
        )?;
        Ok(())
    }

    // ============ User Methods ============

    /// Create or update a user from GitHub OAuth
    pub fn upsert_user(&self, github_id: i64, username: &str, avatar_url: Option<&str>) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO users (github_id, username, avatar_url)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(github_id) DO UPDATE SET
                username = excluded.username,
                avatar_url = excluded.avatar_url",
            params![github_id, username, avatar_url],
        )?;

        let id: i64 = conn.query_row(
            "SELECT id FROM users WHERE github_id = ?1",
            params![github_id],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    /// Get user by ID
    pub fn get_user(&self, id: i64) -> Result<Option<User>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, github_id, username, avatar_url, created_at FROM users WHERE id = ?1"
        )?;

        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(User {
                id: row.get(0)?,
                github_id: row.get(1)?,
                username: row.get(2)?,
                avatar_url: row.get(3)?,
                created_at: row.get(4)?,
            }))
        } else {
            Ok(None)
        }
    }

    /// Get user by username
    pub fn get_user_by_username(&self, username: &str) -> Result<Option<User>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, github_id, username, avatar_url, created_at FROM users WHERE username = ?1"
        )?;

        let mut rows = stmt.query(params![username])?;
        if let Some(row) = rows.next()? {
            Ok(Some(User {
                id: row.get(0)?,
                github_id: row.get(1)?,
                username: row.get(2)?,
                avatar_url: row.get(3)?,
                created_at: row.get(4)?,
            }))
        } else {
            Ok(None)
        }
    }

    // ============ Session Methods ============

    /// Create a new session
    pub fn create_session(&self, token: &str, user_id: i64, expires_at: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (token, user_id, expires_at) VALUES (?1, ?2, ?3)",
            params![token, user_id, expires_at],
        )?;
        Ok(())
    }

    /// Get session and user
    pub fn get_session(&self, token: &str) -> Result<Option<(Session, User)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT s.token, s.user_id, s.expires_at,
                    u.id, u.github_id, u.username, u.avatar_url, u.created_at
             FROM sessions s
             JOIN users u ON s.user_id = u.id
             WHERE s.token = ?1 AND s.expires_at > datetime('now')"
        )?;

        let mut rows = stmt.query(params![token])?;
        if let Some(row) = rows.next()? {
            Ok(Some((
                Session {
                    token: row.get(0)?,
                    user_id: row.get(1)?,
                    expires_at: row.get(2)?,
                },
                User {
                    id: row.get(3)?,
                    github_id: row.get(4)?,
                    username: row.get(5)?,
                    avatar_url: row.get(6)?,
                    created_at: row.get(7)?,
                },
            )))
        } else {
            Ok(None)
        }
    }

    /// Delete a session (logout)
    pub fn delete_session(&self, token: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM sessions WHERE token = ?1", params![token])?;
        Ok(())
    }

    // ============ Repo Methods ============

    /// Create a new repository
    pub fn create_repo(&self, name: &str, owner_id: i64) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO repos (name, owner_id) VALUES (?1, ?2)",
            params![name, owner_id],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Get a repository by owner/name
    pub fn get_repo(&self, owner: &str, name: &str) -> Result<Option<Repo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT r.id, r.name, r.owner_id, u.username, r.description, r.head_commit, r.created_at, r.updated_at
             FROM repos r
             JOIN users u ON r.owner_id = u.id
             WHERE u.username = ?1 AND r.name = ?2"
        )?;

        let mut rows = stmt.query(params![owner, name])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Repo {
                id: row.get(0)?,
                name: row.get(1)?,
                owner_id: row.get(2)?,
                owner_username: row.get(3)?,
                description: row.get(4)?,
                head_commit: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            }))
        } else {
            Ok(None)
        }
    }

    /// List all repositories
    pub fn list_repos(&self) -> Result<Vec<Repo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT r.id, r.name, r.owner_id, u.username, r.description, r.head_commit, r.created_at, r.updated_at
             FROM repos r
             JOIN users u ON r.owner_id = u.id
             ORDER BY r.updated_at DESC, r.created_at DESC"
        )?;

        let repos = stmt.query_map([], |row| {
            Ok(Repo {
                id: row.get(0)?,
                name: row.get(1)?,
                owner_id: row.get(2)?,
                owner_username: row.get(3)?,
                description: row.get(4)?,
                head_commit: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;

        repos.collect()
    }

    /// List repositories for a user
    pub fn list_user_repos(&self, username: &str) -> Result<Vec<Repo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT r.id, r.name, r.owner_id, u.username, r.description, r.head_commit, r.created_at, r.updated_at
             FROM repos r
             JOIN users u ON r.owner_id = u.id
             WHERE u.username = ?1
             ORDER BY r.updated_at DESC, r.created_at DESC"
        )?;

        let repos = stmt.query_map(params![username], |row| {
            Ok(Repo {
                id: row.get(0)?,
                name: row.get(1)?,
                owner_id: row.get(2)?,
                owner_username: row.get(3)?,
                description: row.get(4)?,
                head_commit: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;

        repos.collect()
    }

    /// Update repository HEAD
    pub fn update_head(&self, owner: &str, name: &str, head: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE repos SET head_commit = ?1, updated_at = datetime('now')
             WHERE name = ?2 AND owner_id = (SELECT id FROM users WHERE username = ?3)",
            params![head, name, owner],
        )?;
        Ok(())
    }

    /// Check if repo exists
    pub fn repo_exists(&self, owner: &str, name: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM repos r
             JOIN users u ON r.owner_id = u.id
             WHERE u.username = ?1 AND r.name = ?2",
            params![owner, name],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Record a commit
    pub fn record_commit(&self, owner: &str, repo_name: &str, hash: &str, author: &str, message: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();

        // Get repo id
        let repo_id: i64 = conn.query_row(
            "SELECT r.id FROM repos r
             JOIN users u ON r.owner_id = u.id
             WHERE u.username = ?1 AND r.name = ?2",
            params![owner, repo_name],
            |row| row.get(0),
        )?;

        // Insert commit (ignore if already exists)
        conn.execute(
            "INSERT OR IGNORE INTO commits (hash, repo_id, author, message) VALUES (?1, ?2, ?3, ?4)",
            params![hash, repo_id, author, message],
        )?;

        Ok(())
    }
}

/// Create a shared database handle
pub fn open_database(path: &Path) -> Arc<Database> {
    Arc::new(Database::open(path).expect("Failed to open database"))
}
