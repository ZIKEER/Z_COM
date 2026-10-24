//! egui 原生界面：主窗口、接收区、曲线窗口与后台任务。

pub(crate) mod app;
mod event_spool;
pub(crate) mod events;
pub(crate) mod plot;
pub(crate) mod receive;
mod receive_buffer;
pub(crate) mod tasks;
pub(crate) mod terminal;
