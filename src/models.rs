use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub transport_mode: String,
    pub port: String,
    pub baudrate: String,
    pub baudrate_history: Vec<String>,
    pub databits: u8,
    pub stopbits: f32,
    pub parity: String,
    pub flowcontrol: String,
    pub frame_timeout: u64,
    pub display_mode: String,
    pub send_mode: String,
    pub send_crlf: bool,
    pub auto_scroll: bool,
    /// 自动发送间隔（毫秒），0 – u32::MAX
    pub auto_send_interval: u32,
    pub display_ansi: bool,
    #[serde(alias = "support_jlink")]
    pub support_probes: bool,
    pub show_generic_jtag_adapters: bool,
    pub jlink_sdk_path: String,
    #[serde(alias = "rtt_chip")]
    pub probe_chip: String,
    #[serde(alias = "rtt_speed")]
    pub probe_speed: u32,
    #[serde(alias = "rtt_reset")]
    pub probe_reset: bool,
    #[serde(alias = "rtt_chip_history")]
    pub probe_chip_history: Vec<String>,
    pub preset_panel_visible: bool,
    pub send_panel_ratio: f32,
    pub extended_panel_ratio: f32,
    pub socket_host: String,
    pub socket_port: u16,
    pub socket_protocol: String,
    pub socket_role: String,
    pub selected_probe: String,
    pub window_width: u32,
    pub window_height: u32,
    /// 曲线窗口显示方式：plot / table / both
    pub plot_view: String,
    /// 各字段仅用于曲线绘制的显示倍率，原始数据不变。
    pub plot_scales: BTreeMap<String, f64>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            transport_mode: "serial".into(),
            port: String::new(),
            baudrate: "115200".into(),
            baudrate_history: Vec::new(),
            databits: 8,
            stopbits: 1.0,
            parity: "None".into(),
            flowcontrol: "None".into(),
            frame_timeout: 50,
            display_mode: "ASCII".into(),
            send_mode: "ASCII".into(),
            send_crlf: false,
            auto_scroll: true,
            auto_send_interval: 1000,
            display_ansi: false,
            support_probes: true,
            show_generic_jtag_adapters: false,
            jlink_sdk_path: String::new(),
            probe_chip: String::new(),
            probe_speed: 4000,
            probe_reset: false,
            probe_chip_history: Vec::new(),
            preset_panel_visible: false,
            send_panel_ratio: 0.2,
            extended_panel_ratio: 0.37,
            socket_host: "127.0.0.1".into(),
            socket_port: 8080,
            socket_protocol: "TCP".into(),
            socket_role: "Client".into(),
            selected_probe: String::new(),
            window_width: 1080,
            window_height: 760,
            plot_view: "both".into(),
            plot_scales: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtendedSendConfig {
    pub items: Vec<ExtendedSendItem>,
    pub settings: ExtendedSendSettings,
}

impl Default for ExtendedSendConfig {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            settings: ExtendedSendSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtendedSendItem {
    pub id: u64,
    pub data: String,
    pub is_hex: bool,
    pub comment: String,
    /// 发送本条后等待的时间（毫秒），0 – u32::MAX
    pub delay: u32,
    pub sort_order: u32,
}

impl Default for ExtendedSendItem {
    fn default() -> Self {
        Self {
            id: 0,
            data: String::new(),
            is_hex: false,
            comment: String::new(),
            delay: 1000,
            sort_order: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtendedSendSettings {
    pub loop_send: bool,
    pub multi_send: bool,
    pub default_delay: u32,
}

impl Default for ExtendedSendSettings {
    fn default() -> Self {
        Self {
            loop_send: false,
            multi_send: true,
            default_delay: 1000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceEntry {
    pub id: String,
    pub label: String,
    pub transport: String,
    pub probe_kind: Option<String>,
    pub serial_number: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectRequest {
    pub transport: String,
    pub device_id: String,
    pub baud_rate: u32,
    pub data_bits: u8,
    pub stop_bits: f32,
    pub parity: String,
    pub flow_control: String,
    pub frame_timeout: u64,
    pub socket_host: String,
    pub socket_port: u16,
    pub socket_protocol: String,
    pub socket_role: String,
    pub probe_chip: String,
    pub probe_speed: u32,
    pub probe_reset: bool,
    pub jlink_sdk_path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerialSettings {
    pub baud_rate: u32,
    pub data_bits: u8,
    pub stop_bits: f32,
    pub parity: String,
    pub flow_control: String,
    pub frame_timeout: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportEvent {
    pub kind: String,
    pub direction: String,
    pub bytes: Vec<u8>,
    pub message: String,
}
