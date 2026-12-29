use crate::capture::{Rect, color};
use windows_sys::Win32::Graphics::Gdi::*;

pub(super) const ACCENT: u32 = color(103, 225, 250);
pub(super) const OUTLINE: u32 = color(8, 15, 25);
pub(super) const PANEL: u32 = color(21, 28, 39);
pub(super) const TEXT: u32 = color(241, 248, 255);

pub(super) fn scale(dpi: u32, pixels: i32) -> i32 {
    (pixels * dpi.max(96) as i32 + 48) / 96
}

pub(super) fn outline_thickness(dpi: u32, rect: Rect) -> (i32, i32) {
    let stroke = scale(dpi, 3).min((rect.width().min(rect.height()) / 2).max(1));
    (stroke, scale(dpi, 1))
}

pub(super) fn fill(dc: HDC, rect: Rect, shade: u32) {
    unsafe {
        SetDCBrushColor(dc, shade);
        FillRect(dc, &rect.into(), GetStockObject(DC_BRUSH));
    }
}
