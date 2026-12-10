//! Stream query results with bounded buffering and a separate completion result.

use std::pin::Pin;
use std::task::Poll;

use futures_util::future::{self, BoxFuture, MaybeDone};
use futures_util::{StreamExt as _, TryStreamExt as _};
use tokio::sync::{mpsc, oneshot};
use tokio_postgres::error::Severity;
use tracing::Instrument as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_postgres::{BeginAnswer, GuestBegin, GuestConnection, SqlError};

use super::transaction::{
    SharedTxnState, close_statement_access, record_late_claim, record_setup,
    record_unanswered_setup, restore_connection,
};
use super::values::{
    PreparedCount, columns_of, decode_row, guest_params, map_query_error, refuse_extra_values,
};
use super::{SqlRows, SqlValue};

const STREAM_BATCH_ROWS: usize = 500;

/// The answer of a sent setup batch, and whether its last statement started.
type SetupAnswer = (Result<BeginAnswer, SqlError>, bool);

/// The answer of a setup batch that a statement sent. It outlives the
/// statement, so that the host can read the answer of a held claim.
type SentSetup = Option<MaybeDone<BoxFuture<'static, SetupAnswer>>>;

pub(super) async fn open_stream(
    mut connection: GuestConnection,
    held: Option<GuestBegin>,
    state: SharedTxnState,
    execution: InvocationExecution,
    sql: String,
    params: Vec<SqlValue>,
    statement_span: tracing::Span,
) -> Result<SqlRows, SqlError> {
    let (opened, started) = oneshot::channel();
    let (rows, mut batches) = mpsc::channel(1);
    let (outcome, finished) = oneshot::channel();
    let claim = held.is_some() && state.lock().is_ok_and(|transaction| transaction.claim);
    tokio::spawn(async move {
        let mut opened = Some(opened);
        let mut can_rollback = false;
        let mut setup: SentSetup = None;
        let result = tokio::select! {
            result = execution.run(async {
                let conn = connection.connection();
                async {
                    // The first statement sends the held setup batch. The
                    // statement follows it before the host waits for an answer.
                    if let Some(mut begin) = held {
                        let results = begin.send(conn).await?;
                        setup = Some(future::maybe_done(Box::pin(async move {
                            let mut last_started = false;
                            let answer = begin.answer(results, Some(&mut last_started)).await;
                            (answer, last_started)
                        })));
                    }
                    let prepare_span = if conn.is_prepared(&sql) {
                        tracing::Span::none()
                    } else {
                        tracing::info_span!("wamn.postgres.prepare_statement")
                    };
                    let prepared = poll_alongside(
                        conn.prepare(&sql, &[]).instrument(prepare_span),
                        &mut setup,
                    )
                    .await;
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            keep_setup(&mut setup, &state, &mut can_rollback).await?;
                            return Err(statement_error(error, &mut can_rollback));
                        }
                    };
                    let columns = columns_of(&prepared);
                    if params.len() > prepared.params().len() {
                        keep_setup(&mut setup, &state, &mut can_rollback).await?;
                        opened.take().expect("a query opens once").send(Ok(columns)).map_err(|_| SqlError::ConnectionUnavailable)?;
                        let refusal = refuse_extra_values(&params, &prepared)?;
                        // PostgreSQL's refusal of the Bind message leaves a transaction to roll back.
                        can_rollback = true;
                        return Err(refusal);
                    }
                    let values = PreparedCount::new(guest_params(&params), prepared.params().len());
                    let mut query = std::pin::pin!(future::maybe_done(conn.client().query_raw(&prepared, values)));
                    send_behind_setup(&mut setup, query.as_mut(), &state, &mut can_rollback).await?;
                    opened.take().expect("a query opens once").send(Ok(columns)).map_err(|_| SqlError::ConnectionUnavailable)?;
                    query.as_mut().await;
                    let stream = query.as_mut().take_output().expect("the query answers once");
                    // A row stream reports a closed connection if it is polled after its end.
                    let mut stream = std::pin::pin!(stream
                        .map_err(|error| statement_error(error, &mut can_rollback))?
                        .fuse());
                    let search_path = conn.search_path();
                    loop {
                        let permit = rows.reserve().await.map_err(|_| SqlError::ConnectionUnavailable)?;
                        let mut batch = Vec::new();
                        for _ in 0..STREAM_BATCH_ROWS {
                            let Some(row) = stream.try_next().await.map_err(|error| statement_error(error, &mut can_rollback))? else { break; };
                            batch.push(decode_row(&row, search_path)?);
                        }
                        if batch.is_empty() { break; }
                        permit.send(batch);
                    }
                    Ok::<_, SqlError>(())
                }
                .instrument(statement_span)
                .await
            }) => result.unwrap_or_else(|| Err(interrupted_sql_error(&execution))),
            () = rows.closed() => Err(SqlError::ConnectionUnavailable),
        };
        let deadline_passed = tokio::time::Instant::now() >= execution.deadline();
        // A statement that ended before its claim answered still reads the
        // answer, which the statement timeout of the batch bounds.
        let late = match setup.take() {
            Some(mut sent) if claim => {
                (&mut sent).await;
                Pin::new(&mut sent).take_output()
            }
            _ => None,
        };
        // Release the connection before reporting completion.
        match &result {
            Ok(()) => restore_connection(connection, &state),
            Err(error) => {
                match late {
                    Some((answer, last_started)) => {
                        can_rollback = record_late_claim(&state, answer, last_started, deadline_passed);
                    }
                    None => record_unanswered_setup(&state, error),
                }
                close_statement_access(&state, can_rollback.then_some(connection));
            }
        }
        drop(rows);
        if let Some(opened) = opened { let _ = opened.send(result.map(|()| Vec::new())); }
        else { let _ = outcome.send(Ok(result)); }
    }.instrument(tracing::Span::current()));
    let columns = started
        .await
        .map_err(|_| SqlError::ConnectionUnavailable)??;
    Ok(SqlRows {
        columns,
        batches: Box::pin(futures_util::stream::poll_fn(move |context| {
            batches.poll_recv(context)
        })),
        finished: Box::pin(async move {
            finished
                .await
                .unwrap_or(Ok(Err(SqlError::ConnectionUnavailable)))
        }),
    })
}

/// Poll the setup answer each time `work` is polled, so that an unread answer
/// of one never holds back the answer of the other.
async fn poll_alongside<W: Future>(work: W, setup: &mut SentSetup) -> W::Output {
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|context| {
        if let Some(setup) = setup {
            let _ = Pin::new(setup).poll(context);
        }
        work.as_mut().poll(context)
    })
    .await
}

/// Wait for the setup answer and keep it. The first poll of the query sends
/// it, and the host polls it only while the setup answer is pending or good.
async fn send_behind_setup<Q: Future>(
    setup: &mut SentSetup,
    mut query: Pin<&mut MaybeDone<Q>>,
    state: &SharedTxnState,
    can_rollback: &mut bool,
) -> Result<(), SqlError> {
    std::future::poll_fn(|context| {
        let answered = setup
            .as_mut()
            .is_none_or(|setup| Pin::new(setup).poll(context).is_ready());
        let failed = setup
            .as_mut()
            .is_some_and(|setup| matches!(Pin::new(setup).output_mut(), Some((Err(_), _))));
        if !failed {
            let _ = query.as_mut().poll(context);
        }
        if answered {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    keep_setup(setup, state, can_rollback).await
}

/// Wait for the setup answer and keep it. A setup error is the statement's error.
async fn keep_setup(
    setup: &mut SentSetup,
    state: &SharedTxnState,
    can_rollback: &mut bool,
) -> Result<(), SqlError> {
    let Some(sent) = setup else {
        return Ok(());
    };
    sent.await;
    let Some((answer, last_started)) = setup
        .take()
        .and_then(|mut sent| Pin::new(&mut sent).take_output())
    else {
        return Ok(());
    };
    record_setup(state, answer, last_started).map_err(|failure| {
        *can_rollback = failure.rollback;
        failure.error
    })
}

/// Map a statement error and record whether the host can roll back on its connection.
fn statement_error(error: tokio_postgres::Error, can_rollback: &mut bool) -> SqlError {
    *can_rollback = error
        .as_db_error()
        .is_some_and(|error| error.parsed_severity() == Some(Severity::Error))
        && !stale_statement(&error);
    map_query_error(error)
}

pub(super) fn stale_statement(error: &tokio_postgres::Error) -> bool {
    error
        .code()
        .is_some_and(|code| matches!(code.code(), "26000" | "0A000"))
}

pub(super) fn interrupted_sql_error(execution: &InvocationExecution) -> SqlError {
    if tokio::time::Instant::now() >= execution.deadline() {
        SqlError::StatementTimeout
    } else {
        SqlError::ConnectionUnavailable
    }
}
