//! Nested acquires and `PoolConfig::nested_reserve`.
//!
//! Every pool here starts with one idle connection per slot, each on a socket
//! pair whose peer answers every query, so acquire and release run for real
//! without a server. Levels are tracked per tokio task and `block_on` (the
//! test body) has no task id, so each scenario runs in a spawned task.

use super::config::PoolConfig;
use super::connection::PooledConn;
use super::lifecycle::PgPool;
use super::tests::socket_pair_connection;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answer every simple query with `CommandComplete` + `ReadyForQuery`; the
/// pool reset's marker query (`SELECT '<token>'`) also gets its token row.
fn answer_queries(mut peer: tokio::net::UnixStream) {
    tokio::spawn(async move {
        let mut head = [0u8; 5];
        while peer.read_exact(&mut head).await.is_ok() {
            let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
            let mut payload = vec![0u8; len.saturating_sub(4)];
            if peer.read_exact(&mut payload).await.is_err() {
                return;
            }
            if head[0] != b'Q' {
                continue;
            }
            let sql =
                std::str::from_utf8(&payload[..payload.len().saturating_sub(1)]).unwrap_or("");
            let marker = sql
                .strip_prefix("SELECT '")
                .and_then(|rest| rest.strip_suffix('\''));
            let tag: &[u8] = if marker.is_some() {
                b"SELECT 1\0"
            } else {
                b"ROLLBACK\0"
            };
            let mut reply = Vec::new();
            if let Some(token) = marker {
                reply.push(b'D');
                reply.extend_from_slice(&((4 + 2 + 4 + token.len()) as u32).to_be_bytes());
                reply.extend_from_slice(&1i16.to_be_bytes());
                reply.extend_from_slice(&(token.len() as i32).to_be_bytes());
                reply.extend_from_slice(token.as_bytes());
            }
            reply.push(b'C');
            reply.extend_from_slice(&(4 + tag.len() as u32).to_be_bytes());
            reply.extend_from_slice(tag);
            reply.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
            if peer.write_all(&reply).await.is_err() {
                return;
            }
        }
    });
}

/// A pool of `max` slots, `reserve` of them nested, with `max` idle
/// connections ready so no acquire dials out.
async fn pool(max: usize, reserve: &[usize], acquire_timeout: Duration) -> PgPool {
    let pool = PgPool::connect(
        PoolConfig::new_dev("localhost", 5432, "user", "db")
            .min_connections(0)
            .max_connections(max)
            .nested_reserve(reserve)
            .acquire_timeout(acquire_timeout),
    )
    .await
    .expect("pool init");
    let mut idle = pool.inner.connections.lock().await;
    for _ in 0..max {
        let (conn, peer) = socket_pair_connection();
        answer_queries(peer);
        idle.push(PooledConn {
            conn,
            created_at: Instant::now(),
            last_used: Instant::now(),
        });
    }
    drop(idle);
    pool
}

/// Free (shared, per-reserve) slots.
fn free(pool: &PgPool) -> (usize, Vec<usize>) {
    (
        pool.inner.semaphore.available_permits(),
        pool.inner
            .nested_semaphores
            .iter()
            .map(|reserve| reserve.available_permits())
            .collect(),
    )
}

fn registered_tasks(pool: &PgPool) -> usize {
    pool.inner.level_holders.lock().expect("holders").len()
}

/// Run `scenario` in a spawned task, where acquires have a task id.
async fn in_task<F>(scenario: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(scenario).await.expect("scenario task")
}

/// Two tasks each hold one connection, then both ask for a second.
async fn hold_one_then_ask_for_a_second(pool: &PgPool) -> Vec<Result<(), String>> {
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let pool = pool.clone();
        let barrier = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            let first = pool.acquire_raw().await.map_err(|e| e.to_string())?;
            barrier.wait().await;
            let outcome = match pool.acquire_raw().await {
                Ok(second) => {
                    second.release().await;
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            };
            first.release().await;
            outcome
        }));
    }
    let mut outcomes = Vec::new();
    for task in tasks {
        outcomes.push(task.await.expect("task"));
    }
    outcomes
}

#[tokio::test]
async fn test_holders_waiting_for_a_second_connection_deadlock_without_a_reserve() {
    let pool = pool(2, &[], Duration::from_millis(300)).await;
    let outcomes = hold_one_then_ask_for_a_second(&pool).await;
    for outcome in &outcomes {
        let err = outcome
            .as_ref()
            .expect_err("each second acquire waits on a slot the other task holds");
        assert!(err.contains("pool acquire after"), "{err}");
    }
}

#[tokio::test]
