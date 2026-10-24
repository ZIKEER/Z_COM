//! FIFO overflow for receive events; the in-memory inbox never drops burst data.
use super::events::TimedEvent;
use crate::models::TransportEvent;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    event: TransportEvent,
    timestamp: String,
    at: String,
}

pub(super) struct EventSpool {
    file: Option<File>,
    path: PathBuf,
    read: u64,
    end: u64,
}

impl Drop for EventSpool {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

impl EventSpool {
    pub fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "z-com-pending-{}-{}.bin",
            std::process::id(),
            chrono::Local::now()
                .timestamp_nanos_opt()
                .unwrap_or_default()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)?;
        Ok(Self {
            file: Some(file),
            path,
            read: 0,
            end: 0,
        })
    }

    pub fn push(&mut self, timed: &TimedEvent) -> io::Result<()> {
        let record = Record {
            event: timed.event.clone(),
            timestamp: timed.timestamp.clone(),
            at: timed.at.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
        };
        let bytes = serde_json::to_vec(&record)?;
        let file = self.file.as_mut().unwrap();
        file.seek(SeekFrom::Start(self.end))?;
        file.write_all(&(bytes.len() as u64).to_le_bytes())?;
        file.write_all(&bytes)?;
        self.end += 8 + bytes.len() as u64;
        Ok(())
    }

    pub fn pop(&mut self) -> io::Result<Option<TimedEvent>> {
        if self.is_empty() {
            return Ok(None);
        }
        let file = self.file.as_mut().unwrap();
        file.seek(SeekFrom::Start(self.read))?;
        let mut length = [0; 8];
        file.read_exact(&mut length)?;
        let length = u64::from_le_bytes(length);
        let mut bytes =
            vec![0; usize::try_from(length).map_err(|_| io::Error::other("接收事件过大"))?];
        file.read_exact(&mut bytes)?;
        let record: Record = serde_json::from_slice(&bytes)?;
        let at = record
            .at
            .parse::<chrono::NaiveDateTime>()
            .map_err(io::Error::other)?;
        self.read += 8 + length;
        Ok(Some(TimedEvent {
            event: record.event,
            timestamp: record.timestamp,
            at,
            display: true,
        }))
    }

    pub fn is_empty(&self) -> bool {
        self.read == self.end
    }
}
