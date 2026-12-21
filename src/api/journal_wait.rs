//! Socket threads wait for an invalidation, never for a payload from a writer.
use super::{
    schema::{JournalRead, Method, Request},
    server::{error_response_json, should_stop_connection, APP_RESPONSE_TIMEOUT},
    ApiRequestMessage, ApiRequestSender,
};
use crate::ipc::LocalStream;
use std::{
    collections::HashMap,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

const PROBE: Duration = Duration::from_millis(20);
type Subscribers = HashMap<u64, mpsc::SyncSender<()>>;
static WAITERS: LazyLock<Mutex<HashMap<String, Subscribers>>> = LazyLock::new(Default::default);

struct Subscription<'a> {
    log: &'a str,
    id: u64,
    rx: mpsc::Receiver<()>,
}
impl<'a> Subscription<'a> {
    fn new(log: &'a str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        WAITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(log.to_owned())
            .or_default()
            .insert(id, tx);
        Self { log, id, rx }
    }
}
impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        let mut guard = WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = guard.get_mut(self.log) {
            entries.remove(&self.id);
            if entries.is_empty() {
                guard.remove(self.log);
            }
        }
    }
}
pub(crate) fn notify(log: &str) {
    let entries = WAITERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(log);
    if let Some(entries) = entries {
        for tx in entries.into_values() {
            let _ = tx.try_send(());
        }
    }
}

pub(super) fn read(
    id: String,
    mut params: JournalRead,
    stream: &mut LocalStream,
    api: &ApiRequestSender,
    running: &Arc<AtomicBool>,
) -> io::Result<Option<String>> {
    let ms = params.wait_ms.take().unwrap_or_default();
    if ms > 25000 {
        return Ok(Some(error_response_json(
            id,
            "invalid_request",
            "wait_ms exceeds 25000".into(),
        )));
    }
    let deadline = Instant::now() + Duration::from_millis(ms);
    // Register before checking the cursor so a racing commit cannot be missed.
    loop {
        let sub = Subscription::new(&params.log_id);
        let request = Request {
            id: id.clone(),
            method: Method::AgentJournalRead(params.clone()),
        };
        let (respond_to, rx) = mpsc::channel();
        if api
            .send(ApiRequestMessage {
                request,
                respond_to,
                response_write_complete: None,
                stream_active: None,
            })
            .is_err()
        {
            return Ok(Some(error_response_json(
                id,
                "server_unavailable",
                "journal unavailable".into(),
            )));
        }
        let expires = Instant::now() + APP_RESPONSE_TIMEOUT;
        let result = loop {
            if should_stop_connection(stream, running)? {
                return Ok(None);
            }
            let remaining = expires.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining.min(PROBE)) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) if !remaining.is_zero() => continue,
                Err(_) => {
                    return Ok(Some(error_response_json(
                        id,
                        "server_unavailable",
                        "journal read unavailable".into(),
                    )))
                }
            }
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&result) else {
            return Ok(Some(result));
        };
        let page = &value["result"]["stream"];
        if !page["events"].as_array().is_some_and(Vec::is_empty)
            || page["paused"].as_str() != params.wait_while_paused.as_deref()
            || !page["gap_from_byte"].is_null()
        {
            return Ok(Some(result));
        }
        loop {
            if should_stop_connection(stream, running)? {
                return Ok(None);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(Some(result));
            }
            if sub.rx.recv_timeout(remaining.min(PROBE)).is_ok() {
                break;
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn count(log: &str) -> usize {
    WAITERS.lock().unwrap().get(log).map_or(0, Subscribers::len)
}

#[cfg(test)]
pub(crate) fn watch(log: &str) -> impl Fn() -> bool + '_ {
    let sub = Subscription::new(log);
    move || {
        let sub = &sub;
        sub.rx.try_recv().is_ok()
    }
}
