#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod gif_encoding;
mod output;
mod recording;
mod ui;

use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

fn main() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if let Err(error) = ui::run() {
        ui::error_message(std::ptr::null_mut(), &format!("无法启动选区截图\n{error}"));
    }
}
