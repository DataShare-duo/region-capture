use super::appearance::{ACCENT, OUTLINE, TEXT, fill, scale};
use super::{WM_RECORDING_DONE, register_window, show_on_top, window_state};
use crate::capture::{Rect, color, monitor_work_area};
use std::cell::Cell;
use std::io;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::{core::PCWSTR, w};

const CLASS: PCWSTR = w!("RegionCapture.RecordingFinish");
const LABEL: PCWSTR = w!("完成");
const BUTTON: u32 = color(18, 28, 40);
const HOVERED: u32 = color(24, 43, 55);
const PRESSED: u32 = color(13, 23, 35);
const RIM: u32 = color(57, 80, 99);
const RIM_HOVERED: u32 = color(74, 120, 135);
const BADGE: u32 = color(24, 63, 77);

pub(super) fn register() -> io::Result<()> {
    register_window(CLASS, Some(procedure), IDC_HAND)
}

pub(super) struct FinishButton {
    hwnd: HWND,
    bounds: Rect,
    _state: Box<ButtonState>,
}

impl FinishButton {
    pub fn open(owner: HWND, rect: Rect, dpi: u32, frame: i32) -> Option<Self> {
        let work = monitor_work_area(POINT {
            x: rect.right - 1,
            y: rect.bottom - 1,
        });
        let width = scale(dpi, 82).min(work.width());
        let height = scale(dpi, 30).min(work.height());
        let gap = frame + scale(dpi, 6);
        let right_aligned = (rect.right - width).clamp(work.left, work.right - width);
        let inset_x = (rect.right - gap - width).clamp(work.left, work.right - width);
        let inset_y = (rect.bottom - gap - height).clamp(work.top, work.bottom - height);
        [
            Rect::sized(right_aligned, rect.bottom + gap, width, height),
            Rect::sized(inset_x, inset_y, width, height),
            Rect::sized(right_aligned, rect.top - gap - height, width, height),
            Rect::sized(rect.right + gap, inset_y, width, height),
            Rect::sized(rect.left - gap - width, inset_y, width, height),
        ]
        .into_iter()
        .filter(|position| work.intersection(*position) == Some(*position))
        .find_map(|position| {
            Self::open_at(owner, position, dpi, rect.intersection(position).is_some())
        })
    }

    fn open_at(owner: HWND, position: Rect, dpi: u32, exclude_from_capture: bool) -> Option<Self> {
        let state = Box::new(ButtonState {
            owner,
            dpi,
            hovered: Cell::new(false),
            pressed: Cell::new(false),
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                CLASS,
                LABEL,
                WS_POPUP,
                position.left,
                position.top,
                position.width(),
                position.height(),
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                (&*state as *const ButtonState).cast(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let button = Self {
            hwnd,
            bounds: position,
            _state: state,
        };
        unsafe {
            if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0
                || (exclude_from_capture
                    && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0)
            {
                return None;
            }
            let diameter = position.width().min(position.height());
            let rounded = CreateRoundRectRgn(
                0,
                0,
                position.width(),
                position.height(),
                diameter,
                diameter,
            );
            if !rounded.is_null() && SetWindowRgn(hwnd, rounded, 0) == 0 {
                DeleteObject(rounded);
            }
        }
        show_on_top(hwnd).then_some(button)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }
}

impl Drop for FinishButton {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

struct ButtonState {
    owner: HWND,
    dpi: u32,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
}

impl ButtonState {
    fn hover(&self, hwnd: HWND) {
        if !self.hovered.replace(true) {
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                TrackMouseEvent(&mut tracking);
                InvalidateRect(hwnd, null(), 0);
            }
        }
    }

    fn paint(&self, hwnd: HWND) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut paint);
            if dc.is_null() {
                return;
            }
            let mut bounds = RECT::default();
            GetClientRect(hwnd, &mut bounds);
            fill(dc, bounds.into(), OUTLINE);
            let background = if self.pressed.get() {
                PRESSED
            } else if self.hovered.get() {
                HOVERED
            } else {
                BUTTON
            };
            let old_pen = SelectObject(dc, GetStockObject(DC_PEN));
            let old_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
            SetDCPenColor(dc, if self.hovered.get() { RIM_HOVERED } else { RIM });
            SetDCBrushColor(dc, background);
            let diameter = bounds.right.min(bounds.bottom);
            RoundRect(dc, 0, 0, bounds.right, bounds.bottom, diameter, diameter);
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);

            let font = CreateFontW(
                -scale(self.dpi, 13),
                0,
                0,
                0,
                FW_MEDIUM as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                DEFAULT_PITCH as u32,
                w!("Microsoft YaHei UI"),
            );
            let old_font = if font.is_null() {
                null_mut()
            } else {
                SelectObject(dc, font)
            };
            SetTextColor(dc, TEXT);
            SetBkMode(dc, TRANSPARENT as i32);

            let mut label = RECT::default();
            DrawTextW(dc, LABEL, -1, &mut label, DT_CALCRECT | DT_SINGLELINE);
            let badge = scale(self.dpi, 16);
            let gap = scale(self.dpi, 6);
            let left = ((bounds.right - badge - gap - label.right) / 2).max(0);
            draw_check(
                dc,
                self.dpi,
                Rect::sized(left, (bounds.bottom - badge) / 2, badge, badge),
            );
            bounds.left = left + badge + gap;
            DrawTextW(
                dc,
                LABEL,
                -1,
                &mut bounds,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if !old_font.is_null() {
                SelectObject(dc, old_font);
            }
            if !font.is_null() {
                DeleteObject(font);
            }
            EndPaint(hwnd, &paint);
        }
    }
}

fn draw_check(dc: HDC, dpi: u32, badge: Rect) {
    unsafe {
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let old_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        SetDCBrushColor(dc, BADGE);
        Ellipse(dc, badge.left, badge.top, badge.right, badge.bottom);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);

        let brush = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: ACCENT,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            (PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_ROUND) as u32,
            scale(dpi, 2) as u32,
            &brush,
            0,
            null(),
        );
        if !pen.is_null() {
            let x = badge.left + badge.width() / 2;
            let y = badge.top + badge.height() / 2;
            let points = [
                POINT {
                    x: x - scale(dpi, 4),
                    y,
                },
                POINT {
                    x: x - scale(dpi, 1),
                    y: y + scale(dpi, 3),
                },
                POINT {
                    x: x + scale(dpi, 4),
                    y: y - scale(dpi, 3),
                },
            ];
            let old_pen = SelectObject(dc, pen);
            Polyline(dc, points.as_ptr(), points.len() as i32);
            SelectObject(dc, old_pen);
            DeleteObject(pen);
        }
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = unsafe { window_state::<ButtonState>(hwnd, message, lparam).as_ref() };
    let Some(state) = state else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    match message {
        WM_ERASEBKGND => return 1,
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_MOUSEMOVE => state.hover(hwnd),
        WM_MOUSELEAVE => {
            state.hovered.set(false);
            state.pressed.set(false);
            unsafe { InvalidateRect(hwnd, null(), 0) };
        }
        WM_LBUTTONDOWN => {
            state.hover(hwnd);
            state.pressed.set(true);
            unsafe { InvalidateRect(hwnd, null(), 0) };
        }
        WM_LBUTTONUP => {
            if state.pressed.replace(false) {
                unsafe { PostMessageW(state.owner, WM_RECORDING_DONE, hwnd as usize, 0) };
            }
        }
        WM_PAINT => state.paint(hwnd),
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    0
}
