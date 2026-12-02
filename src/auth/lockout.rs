//! Sign-in lockout per account name and address.
//!
//! After the security policy's `lockout_attempts` wrong passwords in a row
//! for one name from one address, that name is locked *from that address*
//! for `lockout_minutes`. Only failures count: a right password from any
//! address that is not locked still signs in, so someone guessing from
//! elsewhere cannot lock the owner out. Guessing from many addresses is
//! capped by the per-account limiter (`AppState::login_user_limiter`).
//!
//! Names are keyed as typed (lower case), whether or not an account has
//! them, so a locked name answers the same way as a locked account and the
//! answers reveal nothing about which names exist. The rows live in
//! `login_lockouts` so a lockout survives a restart.

use sqlx::SqlitePool;

use crate::{db, error::AppResult};

/// Answer for a name that is locked from the caller's address.
pub const LOCKED: &str = "too many failed sign-ins from this address, try again later";

/// Rows kept at most; past this the oldest unlocked rows go first.
const MAX_ROWS: i64 = 20_000;

/// Unlocked rows untouched this long are forgotten (the failures were not
/// "in a row" any more in any useful sense).
pub const IDLE_MS: i64 = 7 * 86_400_000;

/// Seconds until `name` may try again from `ip`, if it is locked there.
pub async fn locked(pool: &SqlitePool, name: &str, ip: &str) -> AppResult<Option<u64>> {
    let now = db::now_ms();
    let until: Option<i64> = sqlx::query_scalar(
        "SELECT locked_until FROM login_lockouts WHERE username = ? AND ip = ? AND locked_until > ?",
    )
    .bind(name)
    .bind(ip)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    Ok(until.map(|until| ((until - now) as u64).div_ceil(1000).max(1)))
}

/// Count a wrong password for `name` from `ip`. Returns `true` when this
/// failure locked the name there (the count then starts again at zero).
pub async fn failed(
    pool: &SqlitePool,
    name: &str,
    ip: &str,
    policy: &crate::security::policy::Policy,
) -> AppResult<bool> {
    let now = db::now_ms();
    let failures: i64 = sqlx::query_scalar(
        "INSERT INTO login_lockouts (username, ip, failures, locked_until, updated_at)
         VALUES (?, ?, 1, 0, ?)
         ON CONFLICT(username, ip) DO UPDATE SET
           failures = failures + 1,
           updated_at = excluded.updated_at
         RETURNING failures",
    )
    .bind(name)
    .bind(ip)
    .bind(now)
    .fetch_one(pool)
    .await?;
    let lock = policy.lockout_enabled && failures >= policy.lockout_attempts;
    if lock {
        sqlx::query(
            "UPDATE login_lockouts SET failures = 0, locked_until = ? WHERE username = ? AND ip = ?",
        )
        .bind(now + policy.lockout_minutes * 60_000)
        .bind(name)
        .bind(ip)
        .execute(pool)
        .await?;
    }
    bound(pool, now).await?;
    Ok(lock)
}

/// A right password for `name` from `ip`: its failures there are forgotten.
pub async fn clear(pool: &SqlitePool, name: &str, ip: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM login_lockouts WHERE username = ? AND ip = ?")
        .bind(name)
        .bind(ip)
        .execute(pool)
        .await?;
    Ok(())
}

/// A new password for an account: its lockouts end everywhere.
pub async fn clear_account(pool: &SqlitePool, user_id: i64) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM login_lockouts
         WHERE username = (SELECT lower(username) FROM users WHERE id = ?)",
    )
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Forget idle unlocked rows (also run by the periodic clean-up) and keep
/// the table under [`MAX_ROWS`].
pub async fn bound(pool: &SqlitePool, now: i64) -> AppResult<()> {
    sqlx::query("DELETE FROM login_lockouts WHERE updated_at < ? AND locked_until <= ?")
        .bind(now - IDLE_MS)
        .bind(now)
        .execute(pool)
        .await?;
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM login_lockouts")
        .fetch_one(pool)
        .await?;
    if rows > MAX_ROWS {
        sqlx::query(
            "DELETE FROM login_lockouts WHERE rowid IN (
               SELECT rowid FROM login_lockouts WHERE locked_until <= ?
               ORDER BY updated_at LIMIT ?)",
        )
        .bind(now)
        .bind(rows - MAX_ROWS)
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::policy::Policy;

    async fn pool() -> (tempfile::TempDir, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(&dir.path().join("rast.db"), 2).await.unwrap();
        (dir, pool)
    }

    #[tokio::test]
    async fn failures_lock_one_name_from_one_address() {
        let (_dir, pool) = pool().await;
        let policy = Policy::default();
        for n in 1..policy.lockout_attempts {
            assert!(
                !failed(&pool, "sari", "198.51.100.1", &policy)
                    .await
                    .unwrap(),
                "{n}"
            );
            assert_eq!(locked(&pool, "sari", "198.51.100.1").await.unwrap(), None);
        }
        assert!(failed(&pool, "sari", "198.51.100.1", &policy)
            .await
            .unwrap());
        let left = locked(&pool, "sari", "198.51.100.1")
            .await
            .unwrap()
            .unwrap();
        assert!(left > (policy.lockout_minutes as u64 - 1) * 60, "{left}");
        // Another address, another name: free.
        assert_eq!(locked(&pool, "sari", "198.51.100.2").await.unwrap(), None);
        assert_eq!(locked(&pool, "budi", "198.51.100.1").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_right_password_forgets_that_addresss_failures() {
        let (_dir, pool) = pool().await;
        let policy = Policy::default();
        for _ in 1..policy.lockout_attempts {
            failed(&pool, "sari", "198.51.100.1", &policy)
                .await
                .unwrap();
        }
        clear(&pool, "sari", "198.51.100.1").await.unwrap();
        assert!(!failed(&pool, "sari", "198.51.100.1", &policy)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn lockout_off_never_locks() {
        let (_dir, pool) = pool().await;
        let policy = Policy {
            lockout_enabled: false,
            ..Policy::default()
        };
        for _ in 0..policy.lockout_attempts * 2 {
            assert!(!failed(&pool, "sari", "198.51.100.1", &policy)
                .await
                .unwrap());
        }
        assert_eq!(locked(&pool, "sari", "198.51.100.1").await.unwrap(), None);
    }
}
