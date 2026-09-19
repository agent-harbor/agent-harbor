// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real PostgreSQL regression for the pool-close boundary used when a rejected
//! hosted credential resolver still has an alias. No driver or pool is mocked.

use anyhow::{Context, Result, ensure};
use sqlx::{Connection, PgConnection, any::AnyPoolOptions};
use std::{
    fs::{self, File},
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

const BOUND: Duration = Duration::from_secs(10);

async fn backend_count(observer: &mut PgConnection, pid: i32) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity \
         WHERE pid = $1 AND datname = current_database()",
    )
    .bind(pid)
    .fetch_one(observer)
    .await?)
}

async fn await_backend_retired(observer: &mut PgConnection, pid: i32) -> Result<()> {
    tokio::time::timeout(BOUND, async {
        while backend_count(observer, pid).await? != 0 {
            // Only allow server retirement scheduling after the actual close;
            // the late-return interleaving below uses explicit notifications.
            tokio::task::yield_now().await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("closed pool's exact PostgreSQL backend did not retire")?
}

async fn late_return_case(log: &mut File) -> Result<()> {
    let database_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        .context("real ephemeral PostgreSQL DATABASE_URL is mandatory; never skip")?;
    sqlx::any::install_default_drivers();
    let mut observer = PgConnection::connect(&database_url).await.map_err(|_| {
        anyhow::anyhow!("connect independent PostgreSQL observer; credentials redacted")
    })?;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let armed = Arc::new(AtomicBool::new(false));
    let hook_entered = entered.clone();
    let hook_release = release.clone();
    let hook_armed = armed.clone();
    let pool = AnyPoolOptions::new()
        .max_connections(4)
        .min_connections(0)
        .idle_timeout(None)
        .max_lifetime(None)
        .after_release(move |_, _| {
            let entered = hook_entered.clone();
            let release = hook_release.clone();
            let armed = hook_armed.clone();
            Box::pin(async move {
                if armed.swap(false, Ordering::AcqRel) {
                    // SQLx checked is_closed before entering this callback.
                    // Its real ping and idle insertion occur after release.
                    entered.notify_one();
                    release.notified().await;
                }
                Ok(true)
            })
        })
        .connect_lazy(&database_url)
        .map_err(|_| anyhow::anyhow!("configure observed PostgreSQL pool; credentials redacted"))?;
    let alias = pool.clone();
    let mut owned_pid = None;
    let primary = async {
        let mut held = pool.acquire().await.context("acquire real PostgreSQL checkout")?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *held).await?;
        owned_pid = Some(pid);
        ensure!(
            backend_count(&mut observer, pid).await? == 1,
            "observer positive control missed held backend"
        );
        // Arm only after bootstrap/acquisition and the real query completed.
        armed.store(true, Ordering::Release);
        drop(held);
        tokio::time::timeout(BOUND, entered.notified())
            .await
            .context("real after_release callback did not reach its barrier")?;
        ensure!(
            pool.size() == 1 && pool.num_idle() == 0,
            "return was not held outside the idle queue"
        );

        let mut closing = Box::pin(pool.close());
        let pending = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(closing.as_mut(), cx).is_pending())
        })
        .await;
        writeln!(
            log,
            "close_pending_before_release={pending}; held_backend_pid={pid}"
        )?;
        // Release even if the observed close result was wrong, preserving red
        // cleanup. No scheduling sleep determines this interleaving.
        release.notify_one();
        ensure!(
            pending,
            "close completed while the actual return was still blocked"
        );
        tokio::time::timeout(BOUND, &mut closing)
            .await
            .context("close did not finish after releasing the callback")?;
        drop(closing);

        let retained = backend_count(&mut observer, pid).await?;
        writeln!(
            log,
            "after_awaited_close: closed={} size={} idle={} exact_server_backends={retained}",
            alias.is_closed(),
            alias.size(),
            alias.num_idle()
        )?;
        ensure!(alias.is_closed(), "close did not close the retained alias");
        ensure!(
            alias.size() == 0,
            "close completed with a live connection retained by its alias"
        );
        ensure!(alias.num_idle() == 0, "close retained idle pool state");
        await_backend_retired(&mut observer, pid).await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;

    // A second close is test-fixture cleanup, never a production workaround.
    // The primary verdict above is saved before removing any observed leak.
    release.notify_one();
    let cleanup = tokio::time::timeout(BOUND, pool.close()).await;
    drop(alias);
    drop(pool);
    let retired = match owned_pid {
        Some(pid) => await_backend_retired(&mut observer, pid).await,
        None => Ok(()),
    };
    let observer_closed = observer.close().await;
    writeln!(
        log,
        "cleanup: pool={cleanup:?}; backend={retired:?}; observer={observer_closed:?}; primary={primary:?}"
    )?;
    primary?;
    cleanup.context("cleanup close did not finish")?;
    retired?;
    observer_closed?;
    Ok(())
}

#[tokio::test]
async fn postgres_pool_close_drains_late_return_while_alias_lives() {
    let log_path = std::env::temp_dir().join(format!(
        "ah-admin-api-pool-close-late-return-{}.log",
        uuid::Uuid::new_v4()
    ));
    let mut log = File::create(&log_path).expect("create unique pool-close log");
    let result = late_return_case(&mut log).await;
    let recorded = writeln!(log, "test_result={result:#?}");
    let flushed = log.flush();
    if let Err(error) = result {
        let bytes = fs::metadata(&log_path).map(|meta| meta.len());
        panic!(
            "{error:#}; full log: {} ({bytes:?} bytes); record={recorded:?}; flush={flushed:?}",
            log_path.display()
        );
    }
    recorded.expect("record pool-close result");
    flushed.expect("flush pool-close log");
}
