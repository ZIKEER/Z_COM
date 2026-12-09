use crate::{models::DeviceEntry, segger};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    io::BufReader,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SCAN_ARGUMENT: &str = "--scan-devices";
const SCAN_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy)]
pub(crate) enum Source {
    Serial,
    JLink,
    ProbeRs,
    Environment,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Serial => "串口",
            Self::JLink => "J-Link",
            Self::ProbeRs => "probe-rs",
            Self::Environment => "自定义目标 / 网卡",
        }
    }

    fn arg(self) -> &'static str {
        match self {
            Self::Serial => "serial",
            Self::JLink => "jlink",
            Self::ProbeRs => "probe-rs",
            Self::Environment => "environment",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum ScanData {
    Devices(Vec<DeviceEntry>),
    Environment {
        targets: Result<Vec<String>, String>,
        addresses: Result<Vec<String>, String>,
    },
}

pub(crate) type ScanResult = (Source, Result<ScanData, String>);

pub(crate) fn start(
    context: &eframe::egui::Context,
    config: &crate::models::AppConfig,
    directory: &Path,
) -> crossbeam_channel::Receiver<ScanResult> {
    let (sender, results) = crossbeam_channel::unbounded();
    let mut requests = vec![
        (Source::Serial, OsStr::new("")),
        (Source::Environment, directory.as_os_str()),
    ];
    if config.support_probes {
        requests.push((Source::JLink, OsStr::new(&config.jlink_sdk_path)));
        let generic = if config.show_generic_jtag_adapters {
            "1"
        } else {
            "0"
        };
        requests.push((Source::ProbeRs, OsStr::new(generic)));
    }
    for (source, argument) in requests {
        let argument = argument.to_os_string();
        let response = sender.clone();
        let context = context.clone();
        if let Err(error) = thread::Builder::new()
            .name(format!("scan-{}", source.arg()))
            .spawn(move || {
                let result = scan(source, &argument);
                let _ = response.send((source, result));
                drop(response);
                context.request_repaint();
            })
        {
            let _ = sender.send((source, Err(format!("无法启动扫描任务：{error}"))));
        }
    }
    results
}

fn scan(source: Source, argument: &OsStr) -> Result<ScanData, String> {
    let _jlink_access = match source {
        Source::JLink => Some(segger::lock_for_scan()?),
        _ => None,
    };
    let executable =
        std::env::current_exe().map_err(|error| format!("无法定位扫描程序：{error}"))?;
    let mut command = Command::new(executable);
    command.args([SCAN_ARGUMENT, source.arg()]).arg(argument);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    run_scan_command(&mut command, SCAN_TIMEOUT)
}

fn run_scan_command(command: &mut Command, timeout: Duration) -> Result<ScanData, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("无法启动扫描进程：{error}"))?;
    let stdout = child.stdout.take().expect("扫描进程 stdout 已重定向");
    let deadline = Instant::now() + timeout;
    let (output, result) = crossbeam_channel::bounded(1);
    if let Err(error) = thread::Builder::new()
        .name("scan-output".into())
        .spawn(move || {
            let parsed =
                serde_json::from_reader::<_, Result<ScanData, String>>(BufReader::new(stdout));
            let _ = output.send(parsed);
        })
    {
        stop_child(child);
        return Err(format!("无法读取扫描结果：{error}"));
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= deadline => break Err("扫描超时，请重试".into()),
            Ok(None) => thread::sleep(POLL_INTERVAL),
            Err(error) => break Err(format!("无法获取扫描进程状态：{error}")),
        }
    };
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            stop_child(child);
            return Err(error);
        }
    };
    if !status.success() {
        return Err(format!("扫描进程异常退出（{status}），请重试"));
    }
    result
        .recv_deadline(deadline)
        .map_err(|error| match error {
            crossbeam_channel::RecvTimeoutError::Timeout => "读取扫描结果超时，请重试".to_string(),
            crossbeam_channel::RecvTimeoutError::Disconnected => "无法读取扫描结果".to_string(),
        })?
        .map_err(|error| format!("无法解析扫描结果：{error}"))?
}

fn stop_child(mut child: std::process::Child) {
    let _ = child.kill();
    #[cfg(unix)]
    let _ = thread::Builder::new()
        .name("scan-cleanup".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

pub(crate) fn run_child() -> Option<Result<(), String>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(SCAN_ARGUMENT)) {
        return None;
    }
    Some((|| {
        let source = args.next().ok_or("缺少扫描类型")?;
        let argument = args.next().ok_or("缺少扫描参数")?;
        let result = match source.to_str() {
            Some("serial") => crate::list_serial_devices().map(ScanData::Devices),
            Some("jlink") => {
                segger::list_devices(&argument.to_string_lossy()).map(ScanData::Devices)
            }
            Some("probe-rs") => Ok(ScanData::Devices(crate::list_probe_rs_devices(
                argument == "1",
            ))),
            Some("environment") => Ok(ScanData::Environment {
                targets: crate::transport::list_custom_probe_targets(
                    &Path::new(&argument).join("probe_rs_targets"),
                ),
                addresses: ipv4_addresses(),
            }),
            _ => return Err("未知扫描类型".into()),
        };
        serde_json::to_writer(std::io::stdout().lock(), &result)
            .map_err(|error| format!("无法写入扫描结果：{error}"))
    })())
}

fn ipv4_addresses() -> Result<Vec<String>, String> {
    let interfaces =
        if_addrs::get_if_addrs().map_err(|error| format!("读取网卡列表失败：{error}"))?;
    let mut addresses = vec!["0.0.0.0".into(), "127.0.0.1".into()];
    addresses.extend(
        interfaces
            .into_iter()
            .filter_map(|interface| match interface.addr {
                if_addrs::IfAddr::V4(address) => Some(address.ip.to_string()),
                _ => None,
            }),
    );
    addresses.sort();
    addresses.dedup();
    Ok(addresses)
}

#[derive(Default)]
pub(crate) struct ScanFeedback {
    details: String,
    failed: bool,
}

impl ScanFeedback {
    pub(crate) fn set(&mut self, source: Source, result: Result<String, String>) {
        let (message, failed) = match result {
            Ok(message) => (message, false),
            Err(error) => (error, true),
        };
        self.details = format!("{}：{message}", source.name());
        self.failed = failed;
    }

    pub(crate) fn details(&self) -> &str {
        &self.details
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_scan_returns_a_timeout() {
        #[cfg(windows)]
        let mut blocked = {
            let mut command = Command::new("ping.exe");
            command.args(["-n", "15", "127.0.0.1"]);
            command
        };
        #[cfg(not(windows))]
        let mut blocked = {
            let mut command = Command::new("sleep");
            command.arg("15");
            command
        };
        let started = Instant::now();
        let result = run_scan_command(&mut blocked, Duration::from_millis(150));
        assert_eq!(result.err().as_deref(), Some("扫描超时，请重试"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
