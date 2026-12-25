use crate::{Error, Result};
use redis::aio::ConnectionManager;

/// Fixed-window attempt counter shared by every process through Valkey.
#[derive(Clone)]
pub struct Limiter {
    conn: ConnectionManager,
}

#[derive(Clone, Copy)]
pub struct Limit {
    pub max: u64,
    pub window_secs: u64,
}

impl Limiter {
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    /// Counts one attempt and fails once the window's budget is spent. If Valkey is
    /// unreachable this returns an error: logins stop rather than run unprotected.
    pub async fn hit(&self, key: &str, limit: Limit) -> Result<()> {
        // INCR and EXPIRE must be atomic, or a crash in between leaves a permanent lock.
        let script = redis::Script::new(
            "local n = redis.call('INCR', KEYS[1])
             if n == 1 then redis.call('EXPIRE', KEYS[1], ARGV[1]) end
             return {n, redis.call('TTL', KEYS[1])}",
        );
        let (count, ttl): (u64, i64) = script
            .key(format!("rl:{key}"))
            .arg(limit.window_secs)
            .invoke_async(&mut self.conn.clone())
            .await?;
        if count > limit.max {
            return Err(Error::RateLimited { retry_after: ttl.max(1) as u64 });
        }
        Ok(())
    }

    pub async fn clear(&self, key: &str) -> Result<()> {
        let _: () =
            redis::cmd("DEL").arg(format!("rl:{key}")).query_async(&mut self.conn.clone()).await?;
        Ok(())
    }

    pub async fn ping(&self) -> Result<()> {
        let _: String = redis::cmd("PING").query_async(&mut self.conn.clone()).await?;
        Ok(())
    }
}
