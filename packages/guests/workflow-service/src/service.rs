//! Drive UTC schedules, expired leases, and the application's pull consumers.

use std::cell::Cell;
use std::pin::pin;
use std::rc::Rc;

use futures::future::{Either, join4, select};
use wit_bindgen::spawn_local;

use crate::bindings::wamn::workflow::run::{
    self, DataChange, HandlerMessage, Header, LeasedRun, Rejection,
};
use crate::bindings::wasi::clocks::{monotonic_clock as clock, system_clock};
use crate::bindings::workflow::{self, MessageHandle, NatsError};
use crate::delivery::{self, NANOS_PER_SECOND};

const UTC_MINUTE: i64 = 60;
const MINUTE_NS: u64 = 60 * NANOS_PER_SECOND;
const RECOVERY_INTERVAL: u64 = 30 * NANOS_PER_SECOND;
const CONSUMER_REFRESH: u64 = 30 * NANOS_PER_SECOND;
const CONSUMER_REOPEN_DELAY: u64 = NANOS_PER_SECOND;
const FETCH_TIMEOUT_MS: u32 = 30_000;
// The host's pull message handle retains its progress acker after settlement.
const PROGRESS_INTERVAL: u64 = 10 * NANOS_PER_SECOND;

pub(crate) async fn serve() {
    join4(schedules(), recover(), consumers(false), consumers(true)).await;
}

async fn schedules() {
    let mut previous = None;
    loop {
        let now = system_clock::now();
        let elapsed = now.seconds.rem_euclid(UTC_MINUTE);
        let mut minute = now.seconds.saturating_sub(elapsed);
        let elapsed = elapsed.unsigned_abs() * NANOS_PER_SECOND + u64::from(now.nanoseconds);
        let next = clock::now().saturating_add(MINUTE_NS - elapsed);
        if previous.is_none_or(|previous| minute > previous) {
            let mut recovering = false;
            loop {
                match run::admit_schedules(minute).await {
                    Ok(runs) => {
                        previous = Some(minute);
                        for run in runs {
                            spawn_local(run_leased(run));
                        }
                        let Some(next_minute) = minute.checked_add(UTC_MINUTE) else {
                            break;
                        };
                        if !recovering || next_minute > system_clock::now().seconds {
                            break;
                        }
                        minute = next_minute;
                    }
                    Err(error) => {
                        eprintln!("admit workflow schedules: {error:?}");
                        recovering = true;
                        clock::wait_for(CONSUMER_REOPEN_DELAY).await;
                    }
                }
            }
        }
        clock::wait_until(next).await;
    }
}

async fn recover() {
    let mut next = clock::now().saturating_add(RECOVERY_INTERVAL);
    loop {
        clock::wait_until(next).await;
        next = clock::now().saturating_add(RECOVERY_INTERVAL);
        loop {
            match run::take_expired().await {
                Ok(Some(run)) => spawn_local(run_leased(run)),
                Ok(None) => break,
                Err(error) => {
                    eprintln!("take expired workflow lease: {error:?}");
                    break;
                }
            }
        }
    }
}

async fn run_leased(run: LeasedRun) {
    if let Err(error) = delivery::run(run).await {
        eprintln!("execute leased workflow: {error:?}");
    }
}

#[derive(PartialEq)]
struct Consumer {
    stream: String,
    name: String,
    workflow_id: Option<String>,
}

struct Worker {
    spec: Consumer,
    enabled: Cell<bool>,
}

async fn consumers(handlers: bool) {
    let mut workers = Vec::<Rc<Worker>>::new();
    loop {
        let enabled: Result<Vec<Consumer>, _> = if handlers {
            run::handler_consumers().await.map(|list| {
                list.into_iter()
                    .map(|item| Consumer {
                        stream: item.stream,
                        name: item.consumer,
                        workflow_id: None,
                    })
                    .collect()
            })
        } else {
            run::data_change_consumers().await.map(|list| {
                list.into_iter()
                    .map(|item| Consumer {
                        stream: item.stream,
                        name: item.consumer,
                        workflow_id: Some(item.workflow_id),
                    })
                    .collect()
            })
        };
        match enabled {
            Ok(enabled) => {
                workers.retain(|worker| {
                    let active = enabled.contains(&worker.spec);
                    worker.enabled.set(active);
                    active
                });
                for spec in enabled {
                    if workers.iter().any(|worker| spec == worker.spec) {
                        continue;
                    }
                    let worker = Rc::new(Worker {
                        spec,
                        enabled: Cell::new(true),
                    });
                    workers.push(Rc::clone(&worker));
                    spawn_local(pull(worker));
                }
            }
            Err(error) => eprintln!("list event consumers: {error:?}"),
        }
        clock::wait_for(CONSUMER_REFRESH).await;
    }
}

async fn pull(worker: Rc<Worker>) {
    while worker.enabled.get() {
        match workflow::open_pull_consumer(worker.spec.stream.clone(), worker.spec.name.clone())
            .await
        {
            Ok(consumer) => {
                while worker.enabled.get() {
                    match consumer.fetch(1, FETCH_TIMEOUT_MS).await {
                        Ok(batch) => {
                            for message in batch.messages {
                                process_message(&worker.spec, &message).await;
                            }
                        }
                        Err(NatsError::NoMessages) => {}
                        Err(error) => {
                            eprintln!("fetch event: {error:?}");
                            break;
                        }
                    }
                }
            }
            Err(error) => eprintln!("open event consumer: {error:?}"),
        }
        clock::wait_for(CONSUMER_REOPEN_DELAY).await;
    }
}

async fn process_message(spec: &Consumer, handle: &MessageHandle) {
    let work = async {
        let message = handle.message();
        let headers = message.headers.into_iter().flatten();
        let admission = if let Some(workflow_id) = &spec.workflow_id {
            run::admit_data_change(DataChange {
                workflow_id: workflow_id.clone(),
                subject: message.subject,
                body: message.body,
                message_ids: headers
                    .filter_map(|header| {
                        header
                            .name
                            .eq_ignore_ascii_case("Nats-Msg-Id")
                            .then_some(header.value)
                    })
                    .collect(),
                stream_sequence: handle.sequence(),
                delivery_count: handle.delivery_count().into(),
            })
            .await
        } else {
            run::handle_event(HandlerMessage {
                consumer: spec.name.clone(),
                subject: message.subject,
                body: message.body,
                headers: headers
                    .map(|header| Header {
                        name: header.name,
                        value: header.value,
                    })
                    .collect(),
                delivery_count: handle.delivery_count().into(),
            })
            .await
            .map(|()| None)
        };
        let leased = match admission {
            Ok(leased) => leased,
            Err(rejection) => {
                let result = match rejection {
                    Rejection::End => handle.term().await,
                    Rejection::RetryAfterMs(ms) => {
                        handle
                            .nak(Some(u32::try_from(ms).unwrap_or(u32::MAX)))
                            .await
                    }
                };
                if let Err(error) = result {
                    eprintln!("settle refused event: {error:?}");
                }
                return None;
            }
        };
        if let Err(error) = handle.ack().await {
            eprintln!("acknowledge accepted event: {error:?}");
            return None;
        }
        leased
    };
    let progress = async {
        loop {
            clock::wait_for(PROGRESS_INTERVAL).await;
            if let Err(error) = handle.in_progress().await {
                eprintln!("extend event acknowledgement wait: {error:?}");
            }
        }
    };
    let leased = match select(pin!(work), pin!(progress)).await {
        Either::Left((leased, _)) => leased,
        Either::Right(_) => unreachable!("the progress loop does not return"),
    };
    if let Some(run) = leased {
        run_leased(run).await;
    }
}
