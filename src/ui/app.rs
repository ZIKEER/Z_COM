use super::{MainWindow, PlotWindow, Preferences, Preset, Wake, model};
use crate::{
    device_scan::{self, ScanData, ScanFeedback, ScanResult, Source},
    event_sink::EventSink,
    logger::Logger,
    models::{AppConfig, ConnectRequest, DeviceEntry, ExtendedSendConfig, ExtendedSendItem},
    storage,
    transport::TransportManager,
    ui::tasks::{Task, TaskResult, Tasks},
};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

thread_local! {
    static APP: RefCell<Option<App>>=const {RefCell::new(None)};
    static MAIN: RefCell<Option<slint::Weak<MainWindow>>>=const {RefCell::new(None)};
    static TIMER: slint::Timer=Default::default();
    static DEADLINE: Cell<Option<Instant>> = const {Cell::new(None)};
}

fn with_app(f: impl FnOnce(&mut App, &MainWindow)) {
    MAIN.with_borrow(|handle| {
        if let Some(ui) = handle.as_ref().and_then(slint::Weak::upgrade) {
            APP.with_borrow_mut(|state| {
                if let Some(app) = state {
                    f(app, &ui)
                }
            });
        }
    });
}

pub(super) fn schedule() {
    schedule_after(Duration::from_millis(33));
}

fn schedule_after(delay: Duration) {
    let next = Instant::now() + delay;
    if DEADLINE.get().is_some_and(|due| due <= next) {
        return;
    }
    DEADLINE.set(Some(next));
    TIMER.with(|timer| {
        timer.start(slint::TimerMode::SingleShot, delay, || {
            DEADLINE.set(None);
            with_app(App::tick);
        });
    });
}

pub fn run() {
    if let Err(error) = launch() {
        rfd::MessageDialog::new()
            .set_title("Z_COM 启动失败")
            .set_level(rfd::MessageLevel::Error)
            .set_description(error)
            .show();
    }
}

fn launch() -> Result<(), String> {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .select()
            .map_err(|e| e.to_string())?;
    }
    let ui = MainWindow::new().map_err(|e| e.to_string())?;
    let mut app = App::new(Wake::default())?;
    app.initialize(&ui);
    let plot_open = app.plot.open;
    MAIN.set(Some(ui.as_weak()));
    APP.set(Some(app));
    ui.on_action(|name| with_app(|app, ui| app.action(ui, &name)));
    ui.on_choose(|name, value| with_app(|app, ui| app.choose(ui, &name, &value)));
    ui.on_preset(|name, index, value| {
        with_app(|app, ui| app.preset(ui, &name, index as usize, &value))
    });
    ui.on_pointer(|name, x, y| {
        with_app(|app, ui| {
            app.receive_view.pointer(&name, x, y);
            app.draw_receive(ui, true);
        })
    });
    ui.on_resized(|| {
        APP.with(|state| {
            if let Ok(mut state) = state.try_borrow_mut()
                && let Some(app) = state.as_mut()
            {
                app.redraw = true;
            }
        });
        schedule();
    });
    ui.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    ui.show().map_err(|e| e.to_string())?;
    with_app(|app, ui| {
        ui.window().set_size(slint::LogicalSize::new(
            app.config.window_width.max(760) as f32,
            app.config.window_height.max(560) as f32,
        ));
        if plot_open {
            app.open_chart();
        }
        app.tick(ui);
    });
    let result = slint::run_event_loop();
    TIMER.with(slint::Timer::stop);
    if let Some(mut app) = APP.take() {
        app.on_exit();
    }
    MAIN.take();
    result.map_err(|e| e.to_string())
}
struct App {
    plot: crate::ui::plot::NativePlot,
    config: AppConfig,
    extended: ExtendedSendConfig,
    directory: PathBuf,
    instance: Option<crate::InstanceAllocation>,
    transport: Arc<Mutex<TransportManager>>,
    events: crate::ui::events::Inbox,
    tasks: Tasks,
    scan_results: Option<crossbeam_channel::Receiver<ScanResult>>,
    scan_again: bool,
    scan_feedback: [ScanFeedback; 4],
    targets: Vec<String>,
    addresses: Vec<String>,
    sdk_status: String,
    counter_baseline: crate::ui::events::Counters,
    sink: EventSink,
    devices: [Vec<DeviceEntry>; 3],
    receive: crate::ui::receive_buffer::ReceiveBuffer,
    receive_view: crate::ui::receive::ReceiveView,
    connected: bool,
    connecting: Option<Instant>,
    sent: u64,
    received: u64,
    status: String,
    preview_dialog: &'static str,
    wake: Wake,
    chart: Option<PlotWindow>,
    redraw: bool,
    preview_mode: bool,
    crlf: bool,
    auto_send: bool,
    next_auto: Instant,
    dirty: Option<Instant>,
    batch: Vec<ExtendedSendItem>,
    batch_index: usize,
    batch_due: Instant,
    update_info: Option<crate::update::UpdateInfo>,
    update_candidate: Option<crate::update::ResolvedUpdate>,
    update_path: Option<PathBuf>,
    update_events: crossbeam_channel::Receiver<UpdateEvent>,
    update_sender: crossbeam_channel::Sender<UpdateEvent>,
    update_busy: bool,
    update_status: String,
    update_cancel: Arc<std::sync::atomic::AtomicBool>,
}

enum UpdateEvent {
    Checked(
        Result<
            (
                crate::update::UpdateInfo,
                Option<crate::update::ResolvedUpdate>,
            ),
            String,
        >,
    ),
    Progress(u8, String),
    Downloaded(Result<PathBuf, String>),
}

impl App {
    fn open_chart(&mut self) {
        if let Some(chart) = &self.chart {
            let _ = chart.show();
            return;
        }
        let chart = match PlotWindow::new() {
            Ok(chart) => chart,
            Err(error) => {
                self.report_error(error.to_string());
                return;
            }
        };
        chart.on_action(|key| {
            with_app(|app, _| {
                if let Some(ui) = &app.chart {
                    app.plot.action(ui, &key, &app.wake);
                    if app.config.plot_view != app.plot.view {
                        app.config.plot_view = app.plot.view.clone();
                        app.changed();
                    }
                }
            })
        });
        chart.on_edit(|key, index, value| {
            with_app(|app, _| {
                if let Some(ui) = &app.chart {
                    app.plot.edit(ui, &key, index as usize, &value);
                    if app.config.plot_scales != app.plot.scales {
                        app.config.plot_scales = app.plot.scales.clone();
                        app.changed();
                    }
                }
            })
        });
        chart.on_pointer(|key, ratio, delta| {
            with_app(|app, _| {
                if let Some(ui) = &app.chart {
                    app.plot.pointer(ui, &key, ratio.into(), delta.into());
                    if key != "hover" {
                        schedule();
                    }
                }
            })
        });
        chart.on_resized(schedule);
        chart.window().on_close_requested(|| {
            with_app(|app, _| {
                if let Some(chart) = app.chart.take() {
                    app.plot.close(&chart);
                }
            });
            slint::CloseRequestResponse::HideWindow
        });
        if let Err(error) = chart.show() {
            self.report_error(error.to_string());
            return;
        }
        self.plot.show(&chart);
        self.chart = Some(chart);
    }

    fn changed(&mut self) {
        self.dirty = Some(Instant::now());
        schedule();
    }

    fn initialize(&mut self, ui: &MainWindow) {
        let timestamp = env!("Z_COM_BUILD_TIMESTAMP")
            .parse::<i64>()
            .unwrap_or_default();
        if let Some(time) = chrono::DateTime::from_timestamp(timestamp, 0) {
            ui.set_build(
                time.with_timezone(&chrono::Local)
                    .format("%Y/%m/%d %H:%M:%S")
                    .to_string()
                    .into(),
            );
        }
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        ui.set_instance(self.instance.as_ref().map_or(1, |item| item.id as i32));
        ui.set_directory(self.directory.display().to_string().into());
        #[cfg(windows)]
        if !std::env::var_os("WINDIR")
            .is_some_and(|root| PathBuf::from(root).join("Fonts/CascadiaMono.ttf").is_file())
        {
            ui.set_mono_font("Consolas".into());
        }
        #[cfg(not(windows))]
        ui.set_mono_font("DejaVu Sans Mono".into());
        ui.set_side_ratio(self.config.extended_panel_ratio.clamp(0.05, 0.7));
        ui.set_send_ratio(self.config.send_panel_ratio.clamp(0.12, 0.5));
        ui.set_host(self.config.socket_host.clone().into());
        ui.set_port(self.config.socket_port.to_string().into());
        ui.set_chip(self.config.probe_chip.clone().into());
        self.sync_controls(ui);
        self.sync_devices(ui);
        self.sync_presets(ui);
        match self.preview_dialog {
            "baud" => self.choose(ui, "baud", "自定义…"),
            "" => (),
            command => self.action(ui, command),
        }
    }

    fn sync_controls(&self, ui: &MainWindow) {
        let c = &self.config;
        ui.set_mode(c.transport_mode.clone().into());
        ui.set_baud(c.baudrate.clone().into());
        ui.set_protocol(c.socket_protocol.clone().into());
        ui.set_role(option_label(&c.socket_role).into());
        ui.set_reset(c.probe_reset);
        ui.set_follow(c.auto_scroll);
        ui.set_ansi(c.display_ansi);
        ui.set_display(
            if c.display_mode == "MIXED" {
                "HEX+ASCII"
            } else {
                &c.display_mode
            }
            .into(),
        );
        ui.set_hex(c.send_mode == "HEX");
        ui.set_crlf(self.crlf);
        ui.set_expanded(c.preset_panel_visible);
        ui.set_interval(format_interval(c.auto_send_interval).into());
        ui.set_interval_hint(describe_interval(c.auto_send_interval).into());
        ui.set_multiple(self.extended.settings.multi_send);
        ui.set_looping(self.extended.settings.loop_send);
    }

    fn device_list(&self) -> impl Iterator<Item = &DeviceEntry> {
        let groups = if self.config.transport_mode == "probe" {
            &self.devices[1..]
        } else {
            &self.devices[..1]
        };
        groups.iter().flatten()
    }

    fn sync_devices(&self, ui: &MainWindow) {
        let c = &self.config;
        let probe = c.transport_mode == "probe";
        let target = if probe { &c.selected_probe } else { &c.port };
        let options = self.device_list().collect::<Vec<_>>();
        let caption = if probe && !c.support_probes {
            "探针扫描已关闭"
        } else if let Some(found) = options.iter().find(|device| &device.id == target) {
            &found.label
        } else if !target.is_empty() {
            target
        } else if self.scan_results.is_some() {
            "正在刷新…"
        } else if options.is_empty() {
            "未检测到设备"
        } else {
            "请选择设备"
        };
        ui.set_selected(caption.into());
        ui.set_devices(model(
            options.iter().map(|device| device.label.clone().into()),
        ));
        let mut speeds = DEFAULT_BAUDRATES.to_vec();
        for baud in &c.baudrate_history {
            if !speeds.contains(&baud.as_str()) {
                speeds.push(baud);
            }
        }
        speeds.push("自定义…");
        ui.set_speeds(model(speeds.into_iter().map(Into::into)));
        let mut chips = c.probe_chip_history.clone();
        for target in &self.targets {
            if !chips.contains(target) {
                chips.push(target.clone());
            }
        }
        ui.set_chips(model(chips.into_iter().map(Into::into)));
        ui.set_target_count(self.targets.len() as i32);
        ui.set_addresses(model(self.addresses.iter().cloned().map(Into::into)));
        ui.set_details(self.scan_details().into());
    }

    fn sync_presets(&self, ui: &MainWindow) {
        ui.set_presets(model(self.extended.items.iter().map(|item| Preset {
            data: item.data.clone().into(),
            note: item.comment.clone().into(),
            hex: item.is_hex,
            order: item.sort_order.to_string().into(),
            delay: format_interval(item.delay).into(),
            hint: describe_interval(item.delay).into(),
        })));
    }

    fn sync_update(&self, ui: &MainWindow) {
        ui.set_sdk(self.sdk_status.clone().into());
        if ui.get_modal() != "about" {
            return;
        }
        let mut message = self.update_status.clone();
        if let Some(info) = &self.update_info {
            message += &format!(
                "\n{}  {}  {}  {} B\n{}\n{}",
                info.version,
                info.source,
                info.title,
                info.asset_size,
                info.notes,
                info.source_warning
            );
            for source in &info.source_results {
                message += &format!(
                    "\n{}  {}  {}  {}",
                    source.source, source.version, source.state, source.error
                );
            }
        }
        ui.set_update_info(message.into());
        ui.set_busy(self.update_busy);
        ui.set_update_action(
            if self.update_busy {
                "取消下载"
            } else if self.update_path.is_some() {
                "安装并重启"
            } else if self.update_candidate.is_some() {
                "下载更新"
            } else {
                ""
            }
            .into(),
        );
    }

    fn draw_receive(&mut self, ui: &MainWindow, force: bool) {
        self.receive_view.render(
            ui,
            &mut self.receive,
            self.config.auto_scroll,
            self.config.display_ansi,
            force,
        );
        if let Some(error) = self.receive.take_error()
            && self.receive.show_cache_error(error)
        {
            self.redraw = true;
            schedule();
        }
    }

    fn choose(&mut self, ui: &MainWindow, key: &str, value: &str) {
        match key {
            "mode" => self.config.transport_mode = value.into(),
            "device" => {
                let id = self
                    .device_list()
                    .nth(value.parse().unwrap_or(usize::MAX))
                    .map(|device| device.id.clone());
                if let Some(id) = id {
                    if self.config.transport_mode == "probe" {
                        self.config.selected_probe = id;
                    } else {
                        self.config.port = id;
                    }
                }
            }
            "baud" if value == "自定义…" => {
                ui.set_baud_error("".into());
                ui.set_baud_input(self.config.baudrate.clone().into());
                ui.set_modal("baud".into());
                return;
            }
            "baud" => {
                if !value
                    .parse::<u32>()
                    .is_ok_and(|v| (1..=10_000_000).contains(&v))
                {
                    ui.set_baud_error("波特率必须为 1 - 10000000".into());
                    return;
                }
                let mut c = self.config.clone();
                c.baudrate = value.into();
                c.baudrate_history.retain(|val| val != value);
                c.baudrate_history.insert(0, value.into());
                c.baudrate_history.truncate(12);
                if self.connected {
                    self.tasks.send(Task::Apply(c, true));
                } else {
                    self.config = c;
                }
                ui.set_modal("".into());
            }
            "protocol" => self.config.socket_protocol = value.into(),
            "role" => {
                self.config.socket_role = if value == "服务端" {
                    "Server"
                } else {
                    "Client"
                }
                .into()
            }
            "host" | "address" => {
                self.config.socket_host = value.into();
                if key == "address" {
                    ui.set_host(value.into());
                }
            }
            "port" => {
                if let Ok(port @ 1..) = value.parse() {
                    self.config.socket_port = port;
                }
            }
            "target" | "chip" => {
                self.config.probe_chip = value.into();
                if key == "target" {
                    ui.set_chip(value.into());
                }
            }
            "display" => {
                self.config.display_mode = if value == "HEX+ASCII" { "MIXED" } else { value }.into()
            }
            "send-mode" => self.config.send_mode = value.into(),
            "interval" => {
                if let Some(ms) = parse_interval(value) {
                    self.config.auto_send_interval = ms;
                } else {
                    self.report_error("自动发送间隔无效");
                }
            }
            _ => return,
        }
        self.changed();
        if matches!(key, "mode" | "device" | "baud") {
            self.sync_devices(ui);
        }
        if !matches!(key, "host" | "port" | "chip") {
            self.sync_controls(ui);
            self.status_bar(ui);
        }
    }

    fn preset(&mut self, ui: &MainWindow, key: &str, index: usize, value: &str) {
        let count = self.extended.items.len();
        let Some(item) = self.extended.items.get_mut(index) else {
            return;
        };
        match key {
            "data" => item.data = value.into(),
            "note" => item.comment = value.into(),
            "hex" => item.is_hex = !item.is_hex,
            "order" => {
                if let Ok(order) = value.parse::<u32>() {
                    item.sort_order = order.min(9999);
                }
            }
            "delay" => {
                if let Some(ms) = parse_interval(value) {
                    item.delay = ms;
                } else {
                    self.report_error("扩展发送延时无效");
                }
            }
            "delete" => {
                self.extended.items.remove(index);
            }
            "up" if index > 0 => self.extended.items.swap(index, index - 1),
            "down" if index + 1 < count => self.extended.items.swap(index, index + 1),
            "send" => {
                let item = item.clone();
                self.send(&item.data, item.is_hex, !item.is_hex, false);
                return;
            }
            _ => return,
        }
        self.changed();
        if !matches!(key, "data" | "note") {
            self.sync_presets(ui);
        }
    }

    fn apply(&mut self, ui: &MainWindow) -> Result<(), String> {
        let p = ui.get_draft();
        let mut c = self.config.clone();
        c.databits = p.bits.parse().map_err(|_| "数据位无效")?;
        c.stopbits = p.stops.parse().map_err(|_| "停止位无效")?;
        c.parity = match p.parity.as_str() {
            "奇校验" => "Odd",
            "偶校验" => "Even",
            _ => "None",
        }
        .into();
        c.flowcontrol = match p.flow.as_str() {
            "XON/XOFF" => "Software",
            "RTS/CTS" => "Hardware",
            _ => "None",
        }
        .into();
        c.frame_timeout = p
            .timeout
            .parse()
            .ok()
            .filter(|v| (1..=5000).contains(v))
            .ok_or("帧超时必须在 1 到 5000 之间")?;
        c.probe_speed = p
            .speed
            .parse()
            .ok()
            .filter(|v| (10..=50000).contains(v))
            .ok_or("SWD 速度必须在 10 到 50000 之间")?;
        c.display_ansi = p.ansi;
        c.auto_scroll = p.scroll;
        c.support_probes = p.probes;
        c.show_generic_jtag_adapters = p.generic;
        c.jlink_sdk_path = p.sdk.trim().to_owned();
        c.probe_chip = p.chip.trim().to_owned();
        self.tasks.send(Task::Apply(
            c,
            self.connected && self.config.transport_mode == "serial",
        ));
        Ok(())
    }

    fn action(&mut self, ui: &MainWindow, key: &str) {
        match key {
            "refresh" => self.refresh_devices(&self.wake.clone()),
            "connect" => {
                if self.config.transport_mode == "socket"
                    && !self.connected
                    && self.connecting.is_none()
                    && !matches!(ui.get_port().parse::<u16>(), Ok(1..))
                {
                    self.report_error("端口应为 1 到 65535");
                    return;
                }
                self.connect();
                self.sync_devices(ui);
            }
            "reset" => self.config.probe_reset ^= true,
            "expand" => self.config.preset_panel_visible ^= true,
            "ratio" => {
                self.config.extended_panel_ratio = ui.get_side_ratio();
                self.config.send_panel_ratio = ui.get_send_ratio();
            }
            "follow" => self.config.auto_scroll ^= true,
            "ansi" => self.config.display_ansi ^= true,
            "clear" => {
                self.receive.clear();
                self.receive_view.clear();
                self.counter_baseline = self.events.clear_display();
                self.sent = 0;
                self.received = 0;
            }
            "select-all" => self.receive_view.select_all(&mut self.receive),
            "copy" | "copy-all" => {
                if let Err(err) = self.receive_view.copy(&mut self.receive, key == "copy-all") {
                    self.report_error(err);
                }
            }
            "crlf" => self.crlf ^= true,
            "send" => self.send(
                &ui.get_outgoing(),
                self.config.send_mode == "HEX",
                false,
                self.crlf,
            ),
            "auto" => {
                self.auto_send = !self.auto_send && self.connected;
                self.next_auto = Instant::now();
            }
            "add" => {
                self.extended.items.push(ExtendedSendItem {
                    id: chrono::Local::now().timestamp_micros() as u64,
                    delay: self.extended.settings.default_delay,
                    ..Default::default()
                });
                self.sync_presets(ui);
            }
            "import" => self.tasks.send(Task::Import),
            "export" => self.tasks.send(Task::Export(self.extended.clone())),
            "multi" => self.extended.settings.multi_send ^= true,
            "loop" => self.extended.settings.loop_send ^= true,
            "batch" => self.start_batch(),
            "apply-baud" => self.choose(ui, "baud", ui.get_baud_input().trim()),
            "settings" => {
                let c = &self.config;
                ui.set_draft(Preferences {
                    bits: c.databits.to_string().into(),
                    stops: c.stopbits.to_string().into(),
                    parity: option_label(&c.parity).into(),
                    flow: option_label(&c.flowcontrol).into(),
                    timeout: c.frame_timeout.to_string().into(),
                    ansi: c.display_ansi,
                    scroll: c.auto_scroll,
                    probes: c.support_probes,
                    generic: c.show_generic_jtag_adapters,
                    sdk: c.jlink_sdk_path.clone().into(),
                    chip: c.probe_chip.clone().into(),
                    speed: c.probe_speed.to_string().into(),
                });
                ui.set_baud_error("".into());
                ui.set_modal("settings".into());
                self.tasks.send(Task::CheckSdk(c.jlink_sdk_path.clone()));
            }
            "folder" | "library" => self.tasks.send(Task::PickSdk(key == "folder")),
            "locate" => {
                let mut draft = ui.get_draft();
                draft.sdk = "".into();
                ui.set_draft(draft);
                self.tasks.send(Task::CheckSdk(String::new()));
            }
            "targets" | "config" => {
                let mut dir = self.directory.clone();
                if key == "targets" {
                    dir.push("probe_rs_targets");
                }
                if let Err(err) = std::fs::create_dir_all(&dir).and_then(|_| open_directory(&dir)) {
                    self.report_error(err.to_string());
                }
            }
            "apply" => {
                if let Err(err) = self.apply(ui) {
                    ui.set_baud_error(err.into());
                }
            }
            "about" => ui.set_modal("about".into()),
            "dismiss" => ui.set_modal(
                if ui.get_modal() == "legal" {
                    "about"
                } else {
                    ""
                }
                .into(),
            ),
            "license" | "notice" | "third" => {
                ui.set_legal(
                    match key {
                        "license" => include_str!("../../LICENSE"),
                        "notice" => include_str!("../../NOTICE"),
                        _ => include_str!("../../THIRD_PARTY_NOTICES.md"),
                    }
                    .into(),
                );
                ui.set_modal("legal".into());
            }
            "github" | "gitee" => {
                let _ = webbrowser::open(if key == "github" {
                    "https://github.com/ZIKEER/Z_COM"
                } else {
                    "https://gitee.com/zzk11111111/Z_COM"
                });
            }
            "update" | "check" => self.update_command(key == "check"),
            "plot" => self.open_chart(),
            _ => return,
        }
        if matches!(key, "select-all" | "clear" | "follow" | "ansi") {
            self.draw_receive(ui, true);
        }
        if matches!(
            key,
            "reset" | "expand" | "ratio" | "follow" | "ansi" | "add" | "multi" | "loop"
        ) {
            self.changed();
        }
        self.sync_controls(ui);
        self.status_bar(ui);
        self.sync_update(ui);
        schedule();
    }
    fn update_command(&mut self, check: bool) {
        if check && !self.update_busy {
            self.update_busy = true;
            let sender = self.update_sender.clone();
            let context = self.wake.clone();
            std::thread::spawn(move || {
                let _ = sender.send(UpdateEvent::Checked(crate::update::check(env!(
                    "CARGO_PKG_VERSION"
                ))));
                context.notify();
            });
        } else if self.update_busy {
            self.update_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        } else if let Some(path) = &self.update_path {
            let confirmed = rfd::MessageDialog::new()
                .set_title("安装更新")
                .set_description("安装已校验的更新并重启 Z_COM？")
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                == rfd::MessageDialogResult::Yes;
            if confirmed {
                let result = if cfg!(debug_assertions) {
                    Err("开发模式不允许替换程序".into())
                } else {
                    self.instance
                        .as_ref()
                        .ok_or_else(|| "实例状态不可用".into())
                        .and_then(|instance| {
                            crate::ensure_instance_lock_is_exclusive(&instance.lock_path)
                        })
                        .and_then(|_| {
                            crate::update_apply::launch(
                                self.update_candidate.as_ref().unwrap(),
                                path,
                            )
                        })
                };
                match result {
                    Ok(()) => {
                        self.transport
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .disconnect();
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => self.report_error(error),
                }
            }
        } else if self.update_candidate.is_some() {
            self.update_busy = true;
            self.update_cancel
                .store(false, std::sync::atomic::Ordering::Relaxed);
            let candidate = self.update_candidate.clone().unwrap();
            let sender = self.update_sender.clone();
            let cancel = self.update_cancel.clone();
            let context = self.wake.clone();
            std::thread::spawn(move || {
                let progress = |percent, source: &str| {
                    let _ = sender.send(UpdateEvent::Progress(percent, source.into()));
                    context.notify();
                };
                let result = crate::update_download::download(&progress, &candidate, &cancel)
                    .map(|(_, path)| path);
                let _ = sender.send(UpdateEvent::Downloaded(result));
                context.notify();
            });
        }
    }
    fn status_bar(&self, ui: &MainWindow) {
        let target = match self.config.transport_mode.as_str() {
            "probe" => "调试探针 RTT".to_owned(),
            "socket" => format!(
                "{} {}",
                self.config.socket_protocol,
                if self.config.socket_role == "Server" {
                    "服务端"
                } else {
                    "客户端"
                }
            ),
            _ if self.config.port.is_empty() => "未选择串口".to_owned(),
            _ => self.config.port.clone(),
        };
        let (scan_label, scan_failed) = if self.scan_results.is_some() {
            let label = if self.scan_again {
                "正在刷新 · 已排队".into()
            } else {
                "正在刷新设备…".into()
            };
            (label, false)
        } else {
            match self.config.transport_mode.as_str() {
                "probe" if !self.config.support_probes => ("探针扫描已关闭".into(), false),
                "probe" => {
                    let jlink_failed = self.scan_feedback[Source::JLink as usize].failed();
                    let probe_rs_failed = self.scan_feedback[Source::ProbeRs as usize].failed();
                    let suffix = match (jlink_failed, probe_rs_failed) {
                        (true, true) => " · 扫描失败",
                        (true, false) => " · J-Link 扫描失败",
                        (false, true) => " · probe-rs 扫描失败",
                        (false, false) => "",
                    };
                    let count = self.devices[Source::JLink as usize..]
                        .iter()
                        .map(Vec::len)
                        .sum::<usize>();
                    (
                        format!("探针 {count} 个{suffix}"),
                        jlink_failed || probe_rs_failed,
                    )
                }
                "socket" if self.scan_feedback[Source::Environment as usize].failed() => {
                    ("刷新有错误".into(), true)
                }
                "socket" => ("刷新完成".into(), false),
                _ if self.scan_feedback[Source::Serial as usize].failed() => {
                    ("串口扫描失败".into(), true)
                }
                _ => (
                    format!("串口 {} 个", self.devices[Source::Serial as usize].len()),
                    false,
                ),
            }
        };
        ui.set_scan(scan_label.into());
        ui.set_scan_failed(scan_failed);
        ui.set_status(format!("{}  {}", self.status, target).into());
        ui.set_counts(
            format!(
                "发送 {} B  接收 {} B",
                group_digits(self.sent),
                group_digits(self.received)
            )
            .into(),
        );
        ui.set_countdown(self.countdown_text().unwrap_or_default().into());
        ui.set_connected(self.connected);
        ui.set_connecting(self.connecting.is_some());
        ui.set_running(!self.batch.is_empty());
        ui.set_auto_send(self.auto_send);
    }
    fn new(wake: Wake) -> Result<Self, String> {
        let instance = Some(crate::allocate_instance()?);
        let root = instance
            .as_ref()
            .map(|value| value.data_root.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let directory = root.join("config");
        crate::panic_hook::set_log_directory(root.join("logs"));
        let config = storage::load_config(&directory);
        let extended = storage::load_extended(&directory);
        let logger = Arc::new(Mutex::new(Some(
            Logger::new(&root).map_err(|error| format!("无法创建通信日志: {error}"))?,
        )));
        let events = crate::ui::events::Inbox::default();
        let sender = events.clone();
        let context = wake.clone();
        let sink = EventSink::new(directory.clone(), move |event| {
            if let Ok(mut logger) = logger.lock() {
                if let Some(logger) = logger.as_mut() {
                    if event.kind == "data" {
                        logger.log_data(&event.direction, &event.bytes);
                    } else {
                        logger.log_event(&event.message);
                    }
                }
            }
            sender.push(event);
            context.notify();
        });
        let transport = Arc::new(Mutex::new(TransportManager::default()));
        let tasks = Tasks::new(wake.clone(), transport.clone());
        let (update_sender, update_events) = crossbeam_channel::unbounded();
        let mut app = Self {
            wake: wake.clone(),
            chart: None,
            redraw: true,
            preview_mode: false,
            preview_dialog: "",
            tasks,
            scan_results: None,
            scan_again: false,
            scan_feedback: Default::default(),
            targets: Vec::new(),
            addresses: vec!["0.0.0.0".into(), "127.0.0.1".into()],
            sdk_status: String::new(),
            counter_baseline: Default::default(),
            update_info: None,
            update_candidate: None,
            update_path: None,
            update_events,
            update_sender,
            update_busy: false,
            update_status: "可手动检查 GitHub / Gitee 新版本".into(),
            update_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            plot: crate::ui::plot::NativePlot::default(),
            config,
            extended,
            directory,
            instance,
            transport,
            events,
            sink,
            devices: Default::default(),
            receive: Default::default(),
            receive_view: Default::default(),
            connected: false,
            connecting: None,
            sent: 0,
            received: 0,
            status: "未连接".into(),
            crlf: false,
            auto_send: false,
            next_auto: Instant::now(),
            dirty: None,
            batch: Vec::new(),
            batch_index: 0,
            batch_due: Instant::now(),
        };
        app.refresh_devices(&wake);
        let startup_error = crate::update_apply::take_startup_error();
        if !startup_error.is_empty() {
            app.report_error(startup_error);
        }
        app.plot.rules_path = app.directory.join("plot-rules.json");
        let legacy =
            std::fs::read_to_string(app.directory.join("plot-template.txt")).unwrap_or_default();
        app.plot.saved_rules = std::fs::read_to_string(&app.plot.rules_path)
            .ok()
            .and_then(|content| serde_json::from_str(&content).ok())
            .unwrap_or_else(|| crate::ui::plot::legacy_rules(&legacy));
        app.plot.template = crate::ui::plot::active_template(&app.plot.saved_rules);
        let _ = app.plot.compile(None);
        if let Some(root) = app.directory.parent() {
            app.plot.log_directory = root.join("logs");
        }
        app.plot.view = app.config.plot_view.clone();
        app.plot.scales = app.config.plot_scales.clone();
        if cfg!(debug_assertions) {
            if let Some(preview) = std::env::args()
                .find_map(|argument| argument.strip_prefix("--preview=").map(str::to_owned))
            {
                app.preview_mode = true;
                match preview.as_str() {
                    "about" => app.preview_dialog = "about",
                    "update" => {
                        app.preview_dialog = "about";
                        app.update_busy = true;
                        let sender = app.update_sender.clone();
                        let context = wake.clone();
                        std::thread::spawn(move || {
                            let _ = sender.send(UpdateEvent::Checked(crate::update::check(env!(
                                "CARGO_PKG_VERSION"
                            ))));
                            context.notify();
                        });
                    }
                    "settings" => app.preview_dialog = "settings",
                    "legal" => app.preview_dialog = "license",
                    "baud" => app.preview_dialog = "baud",
                    "plot" | "rules" => app.plot.preview(preview == "rules"),
                    "extended" => {
                        app.config.preset_panel_visible = true;
                        app.extended.items = vec![
                            ExtendedSendItem {
                                id: 1,
                                data: "01 03 00 00 00 01".into(),
                                comment: "读取寄存器".into(),
                                is_hex: true,
                                ..Default::default()
                            },
                            ExtendedSendItem {
                                id: 2,
                                data: "temp=25\\r\\n".into(),
                                comment: "发送文本".into(),
                                ..Default::default()
                            },
                        ];
                    }
                    "serial" | "socket" | "probe" => app.config.transport_mode = preview,
                    _ => {}
                }
            }
        }
        Ok(app)
    }

    fn refresh_devices(&mut self, ctx: &Wake) {
        if self.scan_results.is_some() {
            self.scan_again = true;
            return;
        }
        self.scan_feedback = Default::default();
        self.scan_results = Some(device_scan::start(ctx, &self.config, &self.directory));
        ctx.notify();
    }

    fn poll_device_scan(&mut self, ctx: &Wake) {
        use crossbeam_channel::TryRecvError;

        while let Some(results) = &self.scan_results {
            match results.try_recv() {
                Ok((source, result)) => {
                    let feedback = match result {
                        Ok(ScanData::Devices(devices)) => {
                            let count = devices.len();
                            if matches!(source, Source::Serial)
                                && self.config.port.is_empty()
                                && let Some(first) = devices.first()
                            {
                                self.config.port = first.id.clone();
                                self.dirty = Some(Instant::now());
                            }
                            self.devices[source as usize] = devices;
                            Ok(format!("找到 {count} 个设备"))
                        }
                        Ok(ScanData::Environment { targets, addresses }) => {
                            let mut errors = Vec::new();
                            match targets {
                                Ok(targets) => self.targets = targets,
                                Err(error) => errors.push(error),
                            }
                            match addresses {
                                Ok(addresses) => self.addresses = addresses,
                                Err(error) => errors.push(error),
                            }
                            if errors.is_empty() {
                                Ok("已更新".into())
                            } else {
                                Err(errors.join("\n"))
                            }
                        }
                        Err(error) => Err(error),
                    };
                    self.scan_feedback[source as usize].set(source, feedback);
                }
                Err(TryRecvError::Empty) => {
                    schedule();
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    self.scan_results = None;
                    if std::mem::take(&mut self.scan_again) {
                        self.refresh_devices(ctx);
                    }
                    break;
                }
            }
        }
    }

    fn scan_details(&self) -> String {
        self.scan_feedback
            .iter()
            .map(ScanFeedback::details)
            .filter(|details| !details.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn connect(&mut self) {
        if self.connected || self.connecting.is_some() {
            self.transport
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .disconnect();
            self.connecting = None;
            return;
        }
        let baud = match self.config.baudrate.parse::<u32>() {
            Ok(baud) if (1..=10_000_000).contains(&baud) => baud,
            _ => {
                self.report_error("波特率必须为 1 - 10000000");
                return;
            }
        };
        let request = ConnectRequest {
            transport: self.config.transport_mode.clone(),
            device_id: if self.config.transport_mode == "probe" {
                self.config.selected_probe.clone()
            } else {
                self.config.port.clone()
            },
            baud_rate: baud,
            data_bits: self.config.databits,
            stop_bits: self.config.stopbits,
            parity: self.config.parity.clone(),
            flow_control: self.config.flowcontrol.clone(),
            frame_timeout: self.config.frame_timeout,
            socket_host: self.config.socket_host.clone(),
            socket_port: self.config.socket_port,
            socket_protocol: self.config.socket_protocol.clone(),
            socket_role: self.config.socket_role.clone(),
            probe_chip: self.config.probe_chip.clone(),
            probe_speed: self.config.probe_speed,
            probe_reset: self.config.probe_reset,
            jlink_sdk_path: self.config.jlink_sdk_path.clone(),
        };
        match self
            .transport
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .connect(self.sink.clone(), request)
        {
            Ok(()) => {
                if self.config.transport_mode == "serial" {
                    self.config
                        .baudrate_history
                        .retain(|value| value != &self.config.baudrate);
                    self.config
                        .baudrate_history
                        .insert(0, self.config.baudrate.clone());
                    self.config.baudrate_history.truncate(12);
                }
                if self.config.transport_mode == "probe" && !self.config.probe_chip.is_empty() {
                    self.config
                        .probe_chip_history
                        .retain(|value| value != &self.config.probe_chip);
                    self.config
                        .probe_chip_history
                        .insert(0, self.config.probe_chip.clone());
                    self.config.probe_chip_history.truncate(30);
                }
                self.dirty = Some(Instant::now());
                self.connecting = Some(Instant::now());
                self.status = "连接中".into();
            }
            Err(error) => self.report_error(error),
        }
    }

    fn send(&mut self, data: &str, hex: bool, escapes: bool, crlf: bool) {
        if !self.connected {
            self.report_error("请先建立连接");
            return;
        }
        match encode(data, hex, escapes, crlf).and_then(|bytes| {
            self.transport
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .send(bytes)
        }) {
            Ok(()) => {}
            Err(error) => {
                self.report_error(error);
                self.auto_send = false;
                self.batch.clear();
            }
        }
    }

    fn report_error(&self, message: impl Into<String>) {
        crate::transport::emit(&self.sink, "error", "system", Vec::new(), message);
    }

    fn append(&mut self, lines: Vec<crate::ui::terminal::Line>) {
        for line in lines {
            if let Err(error) = self.receive.push(line) {
                self.receive
                    .show_cache_error(format!("写入接收缓存失败：{error}"));
                break;
            }
        }
    }

    fn handle_events(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(8);
        while Instant::now() < deadline {
            let Some(timed) = self.events.pop() else {
                break;
            };
            let event = timed.event;
            match event.kind.as_str() {
                "connected" => {
                    self.connected = true;
                    self.connecting = None;
                    self.status = event.message.clone();
                }
                "disconnected" => {
                    self.connected = false;
                    self.connecting = None;
                    self.auto_send = false;
                    self.batch.clear();
                    self.status = "已断开".into();
                }
                _ => {}
            }
            let stamp = timed.timestamp;
            if event.kind == "data" {
                if event.direction == "received" {
                    self.plot.consume(&event.bytes, timed.at);
                }
                self.append(crate::ui::terminal::data_lines(
                    &stamp,
                    event.direction == "received",
                    &event.bytes,
                    &self.config.display_mode,
                    self.config.display_ansi,
                ));
            } else if timed.display && !event.message.is_empty() {
                self.append(vec![crate::ui::terminal::event_line(
                    &stamp,
                    &event.kind,
                    &event.message,
                )]);
            }
        }
        let counters = self.events.counters();
        self.sent = counters.sent.saturating_sub(self.counter_baseline.sent);
        self.received = counters
            .received
            .saturating_sub(self.counter_baseline.received);
        if let Some(error) = self.events.take_error() {
            let timestamp = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
            self.append(vec![crate::ui::terminal::event_line(
                &timestamp, "error", &error,
            )]);
        }
    }

    fn persist(&mut self) {
        if self.preview_mode {
            self.dirty = None;
            return;
        }
        self.tasks.send(Task::Save(
            self.directory.clone(),
            self.config.clone(),
            self.extended.clone(),
        ));
        self.dirty = None;
    }

    fn start_batch(&mut self) {
        if !self.batch.is_empty() {
            self.batch.clear();
            return;
        }
        if !self.connected {
            self.report_error("请先建立连接");
            return;
        }
        let mut items: Vec<_> = self
            .extended
            .items
            .iter()
            .filter(|item| item.sort_order > 0)
            .cloned()
            .collect();
        items.sort_by_key(|item| item.sort_order);
        if items.is_empty() {
            self.report_error("没有序号大于 0 的扩展发送条目");
            return;
        }
        if items
            .windows(2)
            .any(|items| items[0].sort_order == items[1].sort_order)
        {
            self.report_error("发送序号重复");
            return;
        }
        if !self.extended.settings.multi_send {
            items.truncate(1);
        }
        self.batch = items;
        self.batch_index = 0;
        self.batch_due = Instant::now();
    }

    fn countdown_text(&self) -> Option<String> {
        if self.auto_send && self.connected {
            let remaining = remaining_interval(self.next_auto);
            return Some(format!("自动发送 · 下次 {}", format_interval(remaining)));
        }
        if !self.batch.is_empty() {
            let next = self
                .batch
                .get(self.batch_index)
                .map_or(0, |item| item.sort_order);
            let remaining = remaining_interval(self.batch_due);
            return Some(format!(
                "扩展发送 · 第 {next} 条 剩余 {}",
                format_interval(remaining)
            ));
        }
        None
    }

    fn tick(&mut self, ui: &MainWindow) {
        self.wake.begin_tick();
        let force = std::mem::take(&mut self.redraw);
        self.handle_events();
        let (width, height) = (ui.get_win_w().round() as u32, ui.get_win_h().round() as u32);
        if width >= 760
            && height >= 560
            && (width, height) != (self.config.window_width, self.config.window_height)
        {
            self.config.window_width = width;
            self.config.window_height = height;
            self.changed();
        }
        if self.scan_results.is_some() {
            let wake = self.wake.clone();
            self.poll_device_scan(&wake);
            if self.scan_results.is_none() {
                self.sync_devices(ui);
            }
        }
        while let Ok(result) = self.tasks.results.try_recv() {
            match result {
                TaskResult::Saved(result) | TaskResult::Exported(result) => {
                    if let Err(error) = result {
                        self.report_error(error);
                    }
                }
                TaskResult::Applied(result) => match result {
                    Ok(config) => {
                        let rescan = self.config.support_probes != config.support_probes
                            || self.config.show_generic_jtag_adapters
                                != config.show_generic_jtag_adapters
                            || self.config.jlink_sdk_path != config.jlink_sdk_path;
                        self.config = config;
                        if ui.get_modal() == "settings" {
                            ui.set_modal("".into());
                        }
                        ui.set_chip(self.config.probe_chip.clone().into());
                        self.sync_controls(ui);
                        self.sync_devices(ui);
                        self.draw_receive(ui, true);
                        if rescan {
                            self.refresh_devices(&self.wake.clone());
                        }
                        self.persist();
                    }
                    Err(error) => {
                        ui.set_baud_error(error.clone().into());
                        ui.set_baud(self.config.baudrate.clone().into());
                        self.report_error(error);
                    }
                },
                TaskResult::Sdk(result) => self.sdk_status = result.unwrap_or_else(|error| error),
                TaskResult::Imported(result) => match result {
                    Ok(Some(extended)) => {
                        self.extended = extended;
                        self.sync_presets(ui);
                        self.sync_controls(ui);
                        self.persist();
                    }
                    Ok(None) => {}
                    Err(error) => self.report_error(error),
                },
                TaskResult::SdkPicked(path) => {
                    if let Some(path) = path {
                        let mut draft = ui.get_draft();
                        draft.sdk = path.clone().into();
                        ui.set_draft(draft);
                        self.tasks.send(Task::CheckSdk(path));
                    }
                }
            }
        }
        while let Ok(event) = self.update_events.try_recv() {
            match event {
                UpdateEvent::Checked(result) => {
                    self.update_busy = false;
                    match result {
                        Ok((info, candidate)) => {
                            self.update_status = if info.available {
                                "发现新版本".into()
                            } else if info.latest_confirmed {
                                "当前已是最新版本".into()
                            } else {
                                "部分更新源检查失败".into()
                            };
                            self.update_info = Some(info);
                            self.update_candidate = candidate;
                            self.update_path = None;
                        }
                        Err(error) => self.update_status = error,
                    }
                }
                UpdateEvent::Progress(percent, source) => {
                    self.update_status = format!("{source} 下载 {percent}%")
                }
                UpdateEvent::Downloaded(result) => {
                    self.update_busy = false;
                    match result {
                        Ok(path) => {
                            self.update_path = Some(path);
                            self.update_status = "下载完成，SHA-256 校验通过".into();
                        }
                        Err(error) => self.update_status = error,
                    }
                }
            }
        }
        if self
            .connecting
            .is_some_and(|start| start.elapsed() > Duration::from_secs(12))
        {
            self.transport
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .disconnect();
            self.connecting = None;
            let error = if self.config.transport_mode == "probe" {
                "连接超时：调试探针无响应，可能正被其他程序（其他 Z_COM 实例、Keil、J-Link Commander 等）占用。串口等其他连接不受影响"
            } else {
                "连接超时"
            };
            self.report_error(error);
        }
        if self.auto_send && self.connected && Instant::now() >= self.next_auto {
            self.send(
                &ui.get_outgoing(),
                self.config.send_mode == "HEX",
                false,
                self.crlf,
            );
            self.next_auto =
                Instant::now() + Duration::from_millis(self.config.auto_send_interval.into());
        }
        if !self.batch.is_empty() && Instant::now() >= self.batch_due {
            let item = self.batch[self.batch_index].clone();
            self.send(&item.data, item.is_hex, !item.is_hex, false);
            if !self.batch.is_empty() {
                self.batch_index += 1;
                self.batch_due = Instant::now() + Duration::from_millis(item.delay.into());
                if self.batch_index >= self.batch.len() {
                    if self.extended.settings.loop_send {
                        self.batch_index = 0;
                    } else {
                        self.batch.clear();
                    }
                }
            }
        }
        if self
            .dirty
            .is_some_and(|dirty| dirty.elapsed() >= Duration::from_millis(400))
        {
            self.persist();
        }
        if !self.events.is_empty() {
            schedule();
        }
        for due in [
            self.auto_send.then_some(self.next_auto),
            (!self.batch.is_empty()).then_some(self.batch_due),
        ]
        .into_iter()
        .flatten()
        {
            schedule_after(
                due.saturating_duration_since(Instant::now())
                    .clamp(Duration::from_millis(1), Duration::from_millis(100)),
            );
        }
        if let Some(start) = self.connecting {
            schedule_after(
                Duration::from_secs(12)
                    .saturating_sub(start.elapsed())
                    .max(Duration::from_millis(1)),
            );
        }
        if let Some(dirty) = self.dirty {
            schedule_after(
                Duration::from_millis(400)
                    .saturating_sub(dirty.elapsed())
                    .max(Duration::from_millis(1)),
            );
        }
        self.status_bar(ui);
        self.draw_receive(ui, force);
        self.sync_update(ui);
        if let Some(chart) = self.chart.as_ref() {
            self.plot.render(chart, false);
        }
    }
    fn on_exit(&mut self) {
        if let Some(chart) = self.chart.take() {
            let _ = chart.hide();
        }
        self.transport
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .disconnect();
        if self.preview_mode {
            return;
        }
        let _ = storage::save_config(&self.directory, &self.config);
        let _ = storage::save_extended(&self.directory, &self.extended);
        let _ = std::fs::write(
            self.directory.join("plot-template.txt"),
            &self.plot.template,
        );
        if let Ok(content) = serde_json::to_string_pretty(&self.plot.saved_rules) {
            let _ = std::fs::write(&self.plot.rules_path, content);
        }
    }
}

fn remaining_interval(due: Instant) -> u32 {
    let millis = due.saturating_duration_since(Instant::now()).as_millis();
    ((millis / 100) * 100).min(u128::from(u32::MAX)) as u32
}

const INTERVAL_UNITS: [(u64, &str); 4] = [
    (86_400_000, "d"),
    (3_600_000, "h"),
    (60_000, "m"),
    (1000, "s"),
];

/// 紧凑时长：`0`、`500ms`、`1.5s`、`1m30s`、`2h`、`1d3h20m`
fn format_interval(milliseconds: u32) -> String {
    let mut rest = u64::from(milliseconds);
    if rest == 0 {
        return "0".into();
    }
    if rest < 1000 {
        return format!("{rest}ms");
    }
    let mut output = String::new();
    for (size, unit) in INTERVAL_UNITS {
        let count = rest / size;
        rest %= size;
        if unit == "s" {
            if count > 0 || rest > 0 {
                output.push_str(&count.to_string());
                if rest > 0 {
                    output.push_str(format!(".{rest:03}").trim_end_matches('0'));
                }
                output.push('s');
            }
        } else if count > 0 {
            output.push_str(&format!("{count}{unit}"));
        }
    }
    output
}

fn describe_interval(milliseconds: u32) -> String {
    let mut rest = u64::from(milliseconds);
    let mut parts = Vec::new();
    for (size, unit) in [
        (86_400_000, "天"),
        (3_600_000, "小时"),
        (60_000, "分"),
        (1000, "秒"),
        (1, "毫秒"),
    ] {
        let count = rest / size;
        rest %= size;
        if count > 0 {
            parts.push(format!("{count} {unit}"));
        }
    }
    if parts.is_empty() {
        "立即".into()
    } else {
        parts.join(" ")
    }
}

/// 解析纯毫秒数或 `1d2h3m4.5s`、`500ms`、`2小时30分` 等时长；超出 u32 毫秒时返回 None
fn parse_interval(text: &str) -> Option<u32> {
    let text: String = text
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',')
        .collect();
    if text.is_empty() {
        return None;
    }
    let limit = f64::from(u32::MAX);
    if let Ok(milliseconds) = text.parse::<f64>() {
        return (0.0..=limit)
            .contains(&milliseconds)
            .then(|| milliseconds.round() as u32);
    }
    // 长单位在前，避免“分钟”被“分”、“ms”被“m”提前匹配
    const UNITS: [(&str, f64); 12] = [
        ("毫秒", 1.0),
        ("ms", 1.0),
        ("小时", 3_600_000.0),
        ("分钟", 60_000.0),
        ("天", 86_400_000.0),
        ("时", 3_600_000.0),
        ("分", 60_000.0),
        ("秒", 1000.0),
        ("d", 86_400_000.0),
        ("h", 3_600_000.0),
        ("m", 60_000.0),
        ("s", 1000.0),
    ];
    let mut total = 0.0;
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let number: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let (unit, factor) = UNITS.iter().find(|(unit, _)| rest.starts_with(unit))?;
        total += number * factor;
        rest = &rest[unit.len()..];
    }
    (total <= limit).then(|| total.round() as u32)
}

/// 原版常用波特率列表
const DEFAULT_BAUDRATES: &[&str] = &[
    "110", "300", "600", "1200", "2400", "4800", "9600", "14400", "19200", "38400", "56000",
    "57600", "115200", "128000", "230400", "256000", "460800", "500000", "512000", "600000",
    "750000", "921600", "1000000", "1500000", "2000000", "3000000", "4000000",
];

fn group_digits(value: u64) -> String {
    let digits = value.to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            output.push(',');
        }
        output.push(character);
    }
    output
}

fn option_label(value: &str) -> &str {
    match value {
        "None" => "无",
        "Odd" => "奇校验",
        "Even" => "偶校验",
        "Software" => "XON/XOFF",
        "Hardware" => "RTS/CTS",
        "Client" => "客户端",
        "Server" => "服务端",
        _ => value,
    }
}

fn open_directory(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer").arg(path).spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
    }
    Ok(())
}

fn encode(value: &str, hex: bool, escapes: bool, crlf: bool) -> Result<Vec<u8>, String> {
    let mut bytes = if hex {
        let normalized = value.trim();
        if !regex::Regex::new(r"(?i)^(?:0x)?[0-9a-f]+(?:[\s,]+(?:0x)?[0-9a-f]+)*$")
            .unwrap()
            .is_match(normalized)
        {
            return Err("HEX 数据格式无效".into());
        }
        let compact = normalized
            .replace("0x", "")
            .replace("0X", "")
            .chars()
            .filter(|value| !value.is_whitespace() && *value != ',')
            .collect::<String>();
        if compact.len() % 2 != 0 {
            return Err("HEX 数据必须由完整字节组成".into());
        }
        compact
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    } else if escapes {
        let mut output = String::new();
        let mut chars = value.chars();
        while let Some(character) = chars.next() {
            if character != '\\' {
                output.push(character);
                continue;
            }
            output.push(match chars.next().ok_or("转义字符不完整")? {
                'r' => '\r',
                'n' => '\n',
                't' => '\t',
                '0' => '\0',
                '\\' => '\\',
                'x' => {
                    let pair: String = chars.by_ref().take(2).collect();
                    if pair.len() != 2 {
                        return Err("\\x 转义必须包含两个十六进制字符".into());
                    }
                    char::from(u8::from_str_radix(&pair, 16).map_err(|_| "无效的十六进制转义")?)
                }
                other => return Err(format!("不支持的转义 \\{other}")),
            });
        }
        output.into_bytes()
    } else {
        value.as_bytes().to_vec()
    };
    if bytes.is_empty() {
        return Err("发送数据不能为空".into());
    }
    if crlf {
        bytes.extend_from_slice(b"\r\n");
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{describe_interval, encode, format_interval, parse_interval};
    #[test]
    fn interval_formats_and_parses_round_trip() {
        assert_eq!(format_interval(0), "0");
        assert_eq!(format_interval(500), "500ms");
        assert_eq!(format_interval(1500), "1.5s");
        assert_eq!(format_interval(90_000), "1m30s");
        assert_eq!(format_interval(97_200_000), "1d3h");
        assert_eq!(format_interval(u32::MAX), "49d17h2m47.295s");
        for value in [0, 1, 999, 1500, 90_000, 97_200_000, u32::MAX] {
            assert_eq!(parse_interval(&format_interval(value)), Some(value));
        }
        assert_eq!(parse_interval("1000"), Some(1000));
        assert_eq!(parse_interval("1.5h"), Some(5_400_000));
        assert_eq!(parse_interval("2小时30分"), Some(9_000_000));
        assert_eq!(parse_interval("10 m 5 s"), Some(605_000));
        assert_eq!(parse_interval("50d"), None);
        assert_eq!(parse_interval("abc"), None);
        assert_eq!(describe_interval(3_723_004), "1 小时 2 分 3 秒 4 毫秒");
    }

    #[test]
    fn validates_hex_and_escape_sequences() {
        assert_eq!(encode("0x01, 0203", true, false, false).unwrap(), [1, 2, 3]);
        assert!(encode("01 GG", true, false, false).is_err());
        assert!(encode("123", true, false, false).is_err());
        assert_eq!(encode(r"A\r\n\x41", false, true, false).unwrap(), b"A\r\nA");
        assert!(encode(r"\q", false, true, false).is_err());
        assert_eq!(encode("A", false, false, true).unwrap(), b"A\r\n");
    }
}
