use crate::models::TransportEvent;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

const MAX_PENDING_BYTES: usize = 2 * 1024 * 1024;
const MAX_PENDING_EVENTS: usize = 1024;

#[derive(Clone)]
pub(crate) struct TimedEvent {
    pub event: TransportEvent,
    pub timestamp: String,
    /// 接收时刻，图表按此绘制时间轴
    pub at: chrono::NaiveDateTime,
    pub display: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Counters {
    pub sent: u64,
    pub received: u64,
}

#[derive(Default)]
struct Pending {
    events: VecDeque<TimedEvent>,
    bytes: usize,
    counters: Counters,
    overflow: Option<super::event_spool::EventSpool>,
    connection: Option<TimedEvent>,
    error: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Inbox(Arc<Mutex<Pending>>);

impl Inbox {
    pub fn push(&self, event: TransportEvent) {
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if event.kind == "data" {
            if event.direction == "received" {
                pending.counters.received += event.bytes.len() as u64;
            } else {
                pending.counters.sent += event.bytes.len() as u64;
            }
        }
        let now = chrono::Local::now();
        let timed = TimedEvent {
            event,
            timestamp: now.format("%H:%M:%S%.3f").to_string(),
            at: now.naive_local(),
            display: true,
        };
        if matches!(timed.event.kind.as_str(), "connected" | "disconnected") {
            pending.connection = Some(timed.clone());
        }
        // Once overflow starts, all new events follow it on disk to preserve FIFO order.
        if pending.overflow.is_some()
            || pending.bytes.saturating_add(timed.event.bytes.len()) > MAX_PENDING_BYTES
            || pending.events.len() >= MAX_PENDING_EVENTS
        {
            let result = (|| {
                if pending.overflow.is_none() {
                    pending.overflow = Some(super::event_spool::EventSpool::new()?);
                }
                pending.overflow.as_mut().unwrap().push(&timed)
            })();
            if let Err(error) = result {
                pending.error = Some(format!("写入接收事件缓存失败：{error}"));
            }
        } else {
            pending.bytes += timed.event.bytes.len();
            pending.events.push_back(timed);
        }
    }

    pub fn pop(&self) -> Option<TimedEvent> {
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(event) = pending.events.pop_front() {
            pending.bytes -= event.event.bytes.len();
            return Some(event);
        }
        let result = pending.overflow.as_mut()?.pop();
        match result {
            Ok(event) => {
                if pending.overflow.as_ref().unwrap().is_empty() {
                    pending.overflow = None;
                }
                event
            }
            Err(error) => {
                pending.error = Some(format!("读取接收事件缓存失败：{error}"));
                pending.overflow = None;
                None
            }
        }
    }

    pub fn counters(&self) -> Counters {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .counters
    }

    /// Clearing the page must also exclude data already queued before the click.
    pub fn clear_display(&self) -> Counters {
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        pending.events.clear();
        pending.overflow = None;
        if let Some(mut connection) = pending.connection.clone() {
            connection.display = false;
            pending.events.push_back(connection);
        }
        pending.bytes = 0;
        pending.counters
    }

    pub fn take_error(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .error
            .take()
    }

    pub fn is_empty(&self) -> bool {
        let pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        pending.events.is_empty() && pending.overflow.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clear_excludes_queued_data_but_preserves_connection_state() {
        let inbox = Inbox::default();
        inbox.push(TransportEvent {
            kind: "data".into(),
            direction: "received".into(),
            bytes: b"before clear".to_vec(),
            message: String::new(),
        });
        inbox.push(TransportEvent {
            kind: "disconnected".into(),
            direction: "system".into(),
            bytes: vec![],
            message: "before clear".into(),
        });
        let baseline = inbox.clear_display();
        assert_eq!(baseline.received, 12);
        let state = inbox.pop().unwrap();
        assert_eq!(state.event.kind, "disconnected");
        assert!(!state.display);
        assert_eq!(state.event.message, "before clear");
        assert!(inbox.is_empty());
        inbox.push(TransportEvent {
            kind: "data".into(),
            direction: "received".into(),
            bytes: b"after".to_vec(),
            message: String::new(),
        });
        assert_eq!(inbox.counters().received - baseline.received, 5);
        assert_eq!(inbox.pop().unwrap().event.bytes, b"after");
    }
    #[test]
    fn bounds_display_backlog_without_losing_counters_or_connection_state() {
        let inbox = Inbox::default();
        inbox.push(TransportEvent {
            kind: "connected".into(),
            direction: "system".into(),
            bytes: vec![],
            message: "ready".into(),
        });
        for _ in 0..2000 {
            inbox.push(TransportEvent {
                kind: "data".into(),
                direction: "received".into(),
                bytes: vec![0; 4096],
                message: String::new(),
            });
        }
        assert_eq!(inbox.counters().received, 2000 * 4096);
        {
            let pending = inbox.0.lock().unwrap();
            assert!(pending.bytes <= MAX_PENDING_BYTES);
            assert!(pending.events.len() <= MAX_PENDING_EVENTS);
            assert!(pending.overflow.is_some());
        }
        assert_eq!(inbox.pop().unwrap().event.kind, "connected");
        for _ in 0..2000 {
            let timed = inbox.pop().unwrap();
            assert_eq!(timed.event.bytes, vec![0; 4096]);
            assert_eq!(timed.timestamp, timed.at.format("%H:%M:%S%.3f").to_string());
        }
        assert!(inbox.is_empty());
        assert!(inbox.take_error().is_none());
    }
}
