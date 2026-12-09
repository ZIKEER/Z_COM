//! Bounded recent receive history with a disk index for older lines.
use super::terminal::{Line, event_line};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

pub(super) const MEMORY_LIMIT: usize = 10 * 1024 * 1024;
const ENTRY_SIZE: usize = std::mem::size_of::<Vec<u8>>();

struct DiskHistory {
    data: File,
    index: File,
    directory: PathBuf,
    data_end: u64,
    lines: u64,
}

impl DiskHistory {
    fn remove(directory: &std::path::Path) -> io::Result<()> {
        for name in ["data", "index"] {
            match fs::remove_file(directory.join(name)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        fs::remove_dir(directory)
    }
    fn new() -> io::Result<Self> {
        let directory = std::env::temp_dir().join(format!(
            "z-com-receive-{}-{}",
            std::process::id(),
            chrono::Local::now()
                .timestamp_nanos_opt()
                .unwrap_or_default()
        ));
        fs::create_dir(&directory)?;
        let open = |name| {
            OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .open(directory.join(name))
        };
        let result = (|| {
            Ok(Self {
                data: open("data")?,
                index: open("index")?,
                directory: directory.clone(),
                data_end: 0,
                lines: 0,
            })
        })();
        if result.is_err() {
            let _ = Self::remove(&directory);
        }
        result
    }

    fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        // Retry after an I/O error overwrites any incomplete record/index entry.
        self.data.seek(SeekFrom::Start(self.data_end))?;
        self.data.write_all(bytes)?;
        self.index.seek(SeekFrom::Start(self.lines * 16))?;
        self.index.write_all(&self.data_end.to_le_bytes())?;
        self.index.write_all(&(bytes.len() as u64).to_le_bytes())?;
        self.data_end += bytes.len() as u64;
        self.lines += 1;
        Ok(())
    }

    fn line(&mut self, row: u64) -> io::Result<Line> {
        self.index.seek(SeekFrom::Start(row * 16))?;
        let mut entry = [0; 16];
        self.index.read_exact(&mut entry)?;
        let offset = u64::from_le_bytes(entry[..8].try_into().unwrap());
        let length = u64::from_le_bytes(entry[8..].try_into().unwrap());
        let length = usize::try_from(length).map_err(|_| io::Error::other("缓存记录过大"))?;
        self.data.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; length];
        self.data.read_exact(&mut bytes)?;
        decode(&bytes)
    }
}

fn decode(bytes: &[u8]) -> io::Result<Line> {
    Line::from_cache_bytes(bytes).ok_or_else(|| io::Error::other("接收缓存记录损坏"))
}

/// Only serialized recent rows live in RAM. Both old rows and their index live on disk.
pub(crate) struct ReceiveBuffer {
    recent: VecDeque<Vec<u8>>,
    resident_bytes: usize,
    first_recent: u64,
    disk: Option<DiskHistory>,
    limit: usize,
    error: Option<String>,
    cache_error: Option<(String, Line)>,
}

impl Default for ReceiveBuffer {
    fn default() -> Self {
        Self {
            recent: VecDeque::new(),
            resident_bytes: 0,
            first_recent: 0,
            disk: None,
            limit: MEMORY_LIMIT,
            error: None,
            cache_error: None,
        }
    }
}

impl Drop for ReceiveBuffer {
    fn drop(&mut self) {
        self.clear();
    }
}

impl ReceiveBuffer {
    pub fn clear(&mut self) {
        // Close both handles before deleting on Windows.
        if let Some(disk) = self.disk.take() {
            let directory = disk.directory.clone();
            drop(disk);
            if let Err(error) = DiskHistory::remove(&directory) {
                self.error = Some(format!("清理接收缓存失败：{error}"));
            }
        }
        self.recent = VecDeque::new();
        self.resident_bytes = 0;
        self.first_recent = 0;
        self.cache_error = None;
    }

    pub fn len(&self) -> u64 {
        self.first_recent + self.recent.len() as u64 + u64::from(self.cache_error.is_some())
    }

    pub fn show_cache_error(&mut self, message: String) -> bool {
        if self
            .cache_error
            .as_ref()
            .is_some_and(|(last, _)| last == &message)
        {
            return false;
        }
        let timestamp = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
        let line = event_line(&timestamp, "error", &message);
        self.cache_error = Some((message, line));
        true
    }

    fn disk(&mut self) -> io::Result<&mut DiskHistory> {
        if self.disk.is_none() {
            self.disk = Some(DiskHistory::new()?);
        }
        Ok(self.disk.as_mut().unwrap())
    }

    pub fn push(&mut self, line: Line) -> io::Result<()> {
        let bytes = line.cache_bytes();
        let size = bytes.capacity();
        loop {
            let capacity = self.recent.capacity();
            let growth = if self.recent.len() == capacity {
                capacity.max(4)
            } else {
                0
            };
            let required = self
                .resident_bytes
                .saturating_add(size)
                .saturating_add((capacity + growth) * ENTRY_SIZE);
            if required <= self.limit {
                self.recent.reserve_exact(growth);
                self.resident_bytes += size;
                self.recent.push_back(bytes);
                return Ok(());
            }
            if self.recent.is_empty() {
                // A previous run of short rows can leave a large vacant ring behind.
                // Release it before admitting a larger row; account for allocated slots.
                if capacity != 0 {
                    self.recent = VecDeque::new();
                    continue;
                }
                self.disk()?.push(&bytes)?;
                self.first_recent += 1;
                return Ok(());
            }
            // Keep the resident row if writing fails. No silent history loss.
            if self.disk.is_none() {
                self.disk = Some(DiskHistory::new()?);
            }
            let oldest = self.recent.front().unwrap();
            self.disk.as_mut().unwrap().push(oldest)?;
            let oldest = self.recent.pop_front().unwrap();
            self.resident_bytes -= oldest.capacity();
            self.first_recent += 1;
        }
    }

    pub fn line(&mut self, index: u64) -> Option<Line> {
        if index >= self.len() {
            return None;
        }
        if index == self.first_recent + self.recent.len() as u64 {
            return self.cache_error.as_ref().map(|(_, line)| line.clone());
        }
        let result = if index < self.first_recent {
            self.disk.as_mut().unwrap().line(index)
        } else {
            decode(&self.recent[(index - self.first_recent) as usize])
        };
        match result {
            Ok(line) => Some(line),
            Err(error) => {
                self.error = Some(format!("读取接收缓存失败：{error}"));
                None
            }
        }
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_above_ten_mib_is_bounded_and_old_rows_support_random_access() {
        let mut buffer = ReceiveBuffer::default();
        let text = "x".repeat(1024);
        for index in 0..12000 {
            buffer
                .push(Line::data(&format!("{index}: {text}")))
                .unwrap();
            assert!(buffer.resident_bytes + buffer.recent.capacity() * ENTRY_SIZE <= MEMORY_LIMIT);
        }
        assert_eq!(buffer.len(), 12000);
        assert!(buffer.first_recent > 0);
        assert_eq!(buffer.disk.as_ref().unwrap().lines, buffer.first_recent);
        assert!(
            buffer.recent.capacity() * std::mem::size_of::<Vec<u8>>()
                + buffer.recent.iter().map(Vec::capacity).sum::<usize>()
                <= MEMORY_LIMIT
        );
        for index in [
            0,
            8000,
            1000,
            11999,
            buffer.first_recent - 1,
            buffer.first_recent,
        ] {
            assert_eq!(
                buffer.line(index).unwrap().plain(),
                format!("{index}: {text}")
            );
        }
        // Writing after reads must append correctly, without overwriting archived rows.
        for index in 12000..12100 {
            buffer
                .push(Line::data(&format!("{index}: {text}")))
                .unwrap();
        }
        assert_eq!(buffer.line(0).unwrap().plain(), format!("0: {text}"));
        assert_eq!(
            buffer.line(12099).unwrap().plain(),
            format!("12099: {text}")
        );
        let directory = buffer.disk.as_ref().unwrap().directory.clone();
        buffer.clear();
        assert!(!directory.exists());
        assert_eq!(buffer.len(), 0);
        assert_eq!(buffer.resident_bytes, 0);
        assert_eq!(buffer.recent.capacity(), 0);
        assert!(buffer.line(0).is_none());
        buffer.push(Line::data("new page")).unwrap();
        assert_eq!(buffer.line(0).unwrap().plain(), "new page");
    }

    #[test]
    fn oversized_row_and_surrounding_rows_keep_their_order_and_styles() {
        let mut buffer = ReceiveBuffer::default();
        buffer.limit = 256;
        let first = super::super::terminal::event_line("00:00:00.000", "error", "中文错误");
        let huge = Line::data(&format!("\u{1b}[31m{}\u{1b}[0m", "large".repeat(100)));
        let last = Line::data("tail");
        for line in [&first, &huge, &last] {
            buffer.push(line.clone()).unwrap();
        }
        assert!(buffer.resident_bytes <= 256);
        assert_eq!(buffer.line(0), Some(first));
        assert_eq!(buffer.line(1), Some(huge));
        assert_eq!(buffer.line(2), Some(last));
        let directory = buffer.disk.as_ref().unwrap().directory.clone();
        drop(buffer);
        assert!(!directory.exists());
    }

    #[test]
    fn failed_spill_keeps_existing_history_and_returns_error() {
        let mut buffer = ReceiveBuffer::default();
        buffer.limit = 128;
        buffer.push(Line::data("first")).unwrap();
        let disk = buffer.disk().unwrap();
        // Replace only the writer handle with a read-only handle to provoke an I/O failure.
        disk.data = File::open(disk.directory.join("data")).unwrap();
        let error = buffer.push(Line::data(&"x".repeat(128))).unwrap_err();
        let message = format!("写入接收缓存失败：{error}");
        assert!(buffer.show_cache_error(message.clone()));
        assert!(!buffer.show_cache_error(message.clone()));
        assert_eq!(buffer.len(), 2);
        assert_eq!(buffer.line(0).unwrap().plain(), "first");
        assert!(buffer.line(1).unwrap().plain().ends_with(&message));
        buffer.clear();
        assert_eq!(buffer.len(), 0);
    }

    #[test]
    fn mixed_record_sizes_also_account_for_vacant_ring_capacity() {
        let mut buffer = ReceiveBuffer::default();
        buffer.limit = 16384;
        for _ in 0..2000 {
            buffer.push(Line::data("small")).unwrap();
        }
        buffer.push(Line::data(&"large".repeat(3000))).unwrap();
        assert!(buffer.resident_bytes + buffer.recent.capacity() * ENTRY_SIZE <= buffer.limit);
        assert_eq!(buffer.line(2000).unwrap().plain(), "large".repeat(3000));
    }
}
