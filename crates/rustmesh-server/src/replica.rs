//! The standby's copy of the main server's database, kept with PostgreSQL's logical
//! replication. The databases never see the network: the standby's connects to a local port,
//! and the link between both servers carries the bytes.
use rustmesh_cluster::{local::Standby, messages::StandbyState};
use rustmesh_core::{Error, MIGRATOR, Result, ids};
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{net::SocketAddr, str::FromStr};
use tokio::sync::watch;
use uuid::Uuid;

const PUBLICATION: &str = "rustmesh";
const SUBSCRIPTION: &str = "rustmesh";

async fn run(db: &PgPool, sql: impl Into<String>) -> Result<()> {
    sqlx::raw_sql(AssertSqlSafe(sql.into())).execute(db).await?;
    Ok(())
}

// On the main --------------------------------------------------------------------------

async fn tables(db: &PgPool) -> Result<String> {
    // Each server migrates its own database, so that table is not copied.
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT quote_ident(tablename) FROM pg_tables
         WHERE schemaname = 'public' AND tablename <> '_sqlx_migrations' ORDER BY 1",
    )
    .fetch_all(db)
    .await?;
    Ok(names.join(", "))
}

/// Gets ready for a standby: which tables to send, who may read them, and a slot that keeps
/// what the standby has not received yet.
pub async fn offer(db: &PgPool, seed: [u8; 32]) -> Result<Standby> {
    let level: String = sqlx::query_scalar("SHOW wal_level").fetch_one(db).await?;
    if level != "logical" {
        return Err(Error::Conflict {
            code: "wal_level",
            message: "PostgreSQL needs wal_level=logical; see the cluster guide",
        });
    }
    let id = Uuid::new_v4().simple().to_string();
    let name = format!("rustmesh_{id}");
    let password: String = ids::random_bytes::<24>().iter().map(|b| format!("{b:02x}")).collect();
    let tables = tables(db).await?;
    run(db, format!("DROP PUBLICATION IF EXISTS {PUBLICATION}")).await?;
    run(db, format!("CREATE PUBLICATION {PUBLICATION} FOR TABLE {tables}")).await?;
    run(db, format!("CREATE ROLE {name} LOGIN REPLICATION PASSWORD '{password}'")).await?;
    run(db, format!("GRANT SELECT ON {tables} TO {name}")).await?;
    run(db, format!("SELECT pg_create_logical_replication_slot('{name}', 'pgoutput')")).await?;
    let source: String = sqlx::query_scalar("SELECT current_database()").fetch_one(db).await?;
    Ok(Standby {
        source,
        database: format!("rustmesh_copy_{id}"),
        slot: name.clone(),
        user: name,
        password,
        signing_seed: seed,
    })
}

/// Includes tables that an update added.
pub async fn refresh_offer(db: &PgPool) -> Result<()> {
    let tables = tables(db).await?;
    let slots: Vec<String> = our_slots(db).await?;
    for slot in slots {
        run(db, format!("ALTER PUBLICATION {PUBLICATION} SET TABLE {tables}")).await?;
        run(db, format!("GRANT SELECT ON {tables} TO {slot}")).await?;
    }
    Ok(())
}

async fn our_slots(db: &PgPool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT slot_name::text FROM pg_replication_slots
         WHERE database = current_database() AND slot_name ~ '^rustmesh_[0-9a-f]{32}$'",
    )
    .fetch_all(db)
    .await?)
}

/// Forgets every standby. A slot left behind would make the disk fill up.
pub async fn withdraw(db: &PgPool) -> Result<()> {
    for slot in our_slots(db).await? {
        for _ in 0..50 {
            sqlx::query(
                "SELECT pg_terminate_backend(active_pid) FROM pg_replication_slots
                 WHERE slot_name = $1 AND active_pid IS NOT NULL",
            )
            .bind(&slot)
            .execute(db)
            .await?;
            let dropped = sqlx::query(
                "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots
                 WHERE slot_name = $1 AND active_pid IS NULL",
            )
            .bind(&slot)
            .execute(db)
            .await;
            if dropped.is_ok_and(|d| d.rows_affected() == 1) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        run(db, format!("DROP OWNED BY {slot}")).await?;
        run(db, format!("DROP ROLE {slot}")).await?;
    }
    run(db, format!("DROP PUBLICATION IF EXISTS {PUBLICATION}")).await
}

/// How far behind the standby is, in bytes, or `None` if its slot is lost and it has to start
/// over.
pub async fn behind(db: &PgPool) -> Result<Option<i64>> {
    let row: Option<(Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT wal_status, pg_wal_lsn_diff(pg_current_wal_lsn(), confirmed_flush_lsn)::bigint
         FROM pg_replication_slots
         WHERE database = current_database() AND slot_name ~ '^rustmesh_[0-9a-f]{32}$'",
    )
    .fetch_optional(db)
    .await?;
    Ok(match row {
        Some((Some(status), Some(bytes))) if status != "lost" => Some(bytes.max(0)),
        _ => None,
    })
}

/// Where the main's database listens, for the end of the tunnel.
pub fn database_address(url: &str) -> Result<(String, u16)> {
    let o = PgConnectOptions::from_str(url)?;
    Ok((o.get_host().to_owned(), o.get_port()))
}

// On the standby ---------------------------------------------------------------------------

/// One connection at most, and closed as soon as it is dropped.
async fn open(url: &str, database: Option<&str>) -> Result<PgPool> {
    let options = with_database(url, database)?;
    Ok(PgPoolOptions::new().max_connections(1).connect_with(options).await?)
}

/// Starts copying into a new, empty database. `door` is where this server's PostgreSQL finds
/// the local end of the tunnel.
pub async fn start(url: &str, s: &Standby, door: &str, port: u16) -> Result<()> {
    let admin = open(url, None).await?;
    run(&admin, format!("CREATE DATABASE {}", s.database)).await?;
    let c = open(url, Some(&s.database)).await?;
    MIGRATOR.run(&c).await.map_err(Error::internal)?;
    run(
        &c,
        format!(
            "CREATE SUBSCRIPTION {SUBSCRIPTION} CONNECTION 'host={door} port={port} user={} \
             password={} dbname={} sslmode=disable connect_timeout=5' PUBLICATION {PUBLICATION} \
             WITH (create_slot = false, slot_name = '{}')",
            s.user, s.password, s.source, s.slot
        ),
    )
    .await
}

/// After an update: brings the copy to the new structure and picks up new tables.
pub async fn resume(url: &str, s: &Standby) -> Result<()> {
    let c = open(url, Some(&s.database)).await?;
    MIGRATOR.run(&c).await.map_err(Error::internal)?;
    // Fails while the main is away, and then there is nothing new either.
    if let Err(e) = run(&c, format!("ALTER SUBSCRIPTION {SUBSCRIPTION} REFRESH PUBLICATION")).await
    {
        tracing::warn!("the copy of the main's data did not refresh: {e}");
    }
    Ok(())
}

pub async fn state(url: &str, s: &Standby) -> StandbyState {
    let look = async {
        let c = open(url, Some(&s.database)).await?;
        let (tables, pending): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE srsubstate <> 'r') FROM pg_subscription_rel",
        )
        .fetch_one(&c)
        .await?;
        Ok::<_, Error>(tables > 0 && pending == 0)
    };
    match look.await {
        Ok(ready) => StandbyState { ready, error: None },
        Err(e) => StandbyState { ready: false, error: Some(e.to_string()) },
    }
}

/// Stops following the main. The copy becomes a normal database.
async fn detach(c: &PgPool) -> Result<()> {
    run(c, format!("ALTER SUBSCRIPTION {SUBSCRIPTION} DISABLE")).await?;
    // The slot is on the main, which may be gone.
    run(c, format!("ALTER SUBSCRIPTION {SUBSCRIPTION} SET (slot_name = NONE)")).await?;
    run(c, format!("DROP SUBSCRIPTION {SUBSCRIPTION}")).await
}

pub async fn stop(url: &str, s: &Standby) -> Result<()> {
    if let Ok(c) = open(url, Some(&s.database)).await {
        detach(&c).await?;
        c.close().await;
    }
    let admin = open(url, None).await?;
    run(&admin, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", s.database)).await
}

/// Turns the copy into the database of the new main, which is `own` in the list of servers.
pub async fn take_over(url: &str, s: &Standby, own: Uuid) -> Result<()> {
    let c = open(url, Some(&s.database)).await?;
    detach(&c).await?;
    // Counters are not copied. The margin covers what the old main used but never sent.
    run(
        &c,
        "SELECT setval('object_version', (SELECT coalesce(max(version), 0) + 100000 FROM objects));
         SELECT setval(pg_get_serial_sequence('audit_log', 'id'),
                       (SELECT coalesce(max(id), 0) + 100000 FROM audit_log))",
    )
    .await?;
    sqlx::query(
        "INSERT INTO cluster_settings (name, region, capacity)
         SELECT name, region, capacity FROM servers WHERE id = $1
         ON CONFLICT (only_row) DO UPDATE SET name = excluded.name, region = excluded.region,
             capacity = excluded.capacity, hosts = true, standby = NULL, automatic = false",
    )
    .bind(own)
    .execute(&c)
    .await?;
    sqlx::query("DELETE FROM servers WHERE id = $1").bind(own).execute(&c).await?;
    Ok(())
}

/// A look at the copy.
pub async fn pool(url: &str, s: &Standby) -> Result<PgPool> {
    open(url, Some(&s.database)).await
}

/// The configured address, pointed at another database of the same server.
pub fn with_database(url: &str, database: Option<&str>) -> Result<PgConnectOptions> {
    let o = PgConnectOptions::from_str(url)?;
    Ok(match database {
        Some(d) => o.database(d),
        None => o,
    })
}

/// The standby's end: whatever connects to `door` ends up in the main's database.
pub async fn carry(
    door: SocketAddr,
    links: watch::Receiver<Option<rustmesh_cluster::Link>>,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(door).await.map_err(Error::internal)?;
    loop {
        let Ok((mut from, _)) = listener.accept().await else { continue };
        let link = links.borrow().clone();
        let Some(link) = link.filter(rustmesh_cluster::Link::is_open) else { continue };
        tokio::spawn(async move {
            let request = rustmesh_cluster::messages::ToMain::Database;
            if let Ok((send, receive)) = link.tunnel(&request).await {
                let mut to = tokio::io::join(receive, send);
                let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
            }
        });
    }
}
