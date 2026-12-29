use super::appearance::{ACCENT, OUTLINE, fill, outline_thickness};
use super::recording_finish::FinishButton;
use super::{register_window, show_on_top, window_state};
use crate::capture::{Rect, desktop_bounds};
use std::io;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::{
    core::{BOOL, PCWSTR},
    w,
};

const CLASS: PCWSTR = w!("RegionCapture.RecordingBorder");

pub(super) fn register() -> io::Result<()> {
    register_window(CLASS, Some(procedure), IDC_ARROW)
}

pub(super) struct RecordingBorder {
    lines: Vec<BorderLine>,
    finish: Option<FinishButton>,
}

impl RecordingBorder {
    pub fn open(owner: HWND, rect: Rect, dpi: u32) -> Self {
        let (stroke, shadow) = outline_thickness(dpi, rect);
        let thickness = stroke + shadow;
        let displays = displays();
        let width = rect.width();
        let height = rect.height();
        let accent = Rect::sized(
            rect.left - stroke,
            rect.top - stroke,
            width + 2 * stroke,
            height + 2 * stroke,
        );
        let outside = [
            Rect::sized(
                rect.left - thickness,
                rect.top - thickness,
                width + 2 * thickness,
                thickness,
            ),
            Rect::sized(
                rect.left - thickness,
                rect.bottom,
                width + 2 * thickness,
                thickness,
            ),
            Rect::sized(rect.left - thickness, rect.top, thickness, height),
            Rect::sized(rect.right, rect.top, thickness, height),
        ];
        let inside = inset_edges(rect, thickness);
        let inside_accent = inset_edges(rect, stroke);
        let mut lines = Vec::with_capacity(outside.len());
        for (index, (outside, inside)) in outside.into_iter().zip(inside).enumerate() {
            let visible_width = displays
                .iter()
                .filter_map(|display| display.intersection(outside))
                .map(|visible| {
                    if index < 2 {
                        visible.height()
                    } else {
                        visible.width()
                    }
                })
                .max()
                .unwrap_or_default();
            // Start outside the crop when there is room. At a display edge the
            // line can sit inside only if DWM excludes it from the capture.
            let line = if visible_width < thickness
                && displays
                    .iter()
                    .any(|display| display.intersection(inside).is_some())
            {
                BorderLine::open(inside, inside_accent[index], true)
            } else {
                None
            };
            if let Some(line) = line.or_else(|| {
                (visible_width > 0)
                    .then(|| BorderLine::open(outside, accent, false))
                    .flatten()
            }) {
                lines.push(line);
            }
        }
        Self {
            lines,
            finish: FinishButton::open(owner, rect, dpi, thickness),
        }
    }

    pub fn finish_button_is(&self, hwnd: HWND) -> bool {
        self.finish
            .as_ref()
            .is_some_and(|button| button.hwnd() == hwnd)
    }

    pub fn finish_button_bounds(&self) -> Option<Rect> {
        self.finish.as_ref().map(FinishButton::bounds)
    }

    fn windows(&self) -> impl DoubleEndedIterator<Item = HWND> + '_ {
        self.lines
            .iter()
            .map(|line| line.hwnd)
            .chain(self.finish.iter().map(FinishButton::hwnd))
    }

    pub fn keep_on_top(&self) {
        let mut previous = null_mut();
        for hwnd in self.windows().rev() {
            if unsafe { GetWindow(hwnd, GW_HWNDPREV) } != previous {
                for hwnd in self.windows() {
                    show_on_top(hwnd);
                }
                return;
            }
            previous = hwnd;
        }
    }
}

fn inset_edges(rect: Rect, thickness: i32) -> [Rect; 4] {
    let width = rect.width();
    let height = rect.height();
    let x = thickness.min(width);
    let y = thickness.min(height);
    [
        Rect::sized(rect.left, rect.top, width, y),
        Rect::sized(rect.left, rect.bottom - y, width, y),
        Rect::sized(rect.left, rect.top, x, height),
        Rect::sized(rect.right - x, rect.top, x, height),
    ]
}

fn displays() -> Vec<Rect> {
    let mut displays = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor_proc),
            (&mut displays as *mut Vec<Rect>) as LPARAM,
        );
    }
    if displays.is_empty() {
        displays.push(desktop_bounds());
    }
    displays
}

unsafe extern "system" fn monitor_proc(
    _: HMONITOR,
    _: HDC,
    rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let displays = unsafe { &mut *(lparam as *mut Vec<Rect>) };
    displays.push(Rect::from(unsafe { *rect }));
    1
}

struct BorderLine {
    hwnd: HWND,
    _accent: Box<Rect>,
}

impl BorderLine {
    fn open(rect: Rect, accent: Rect, exclude_from_capture: bool) -> Option<Self> {
        let accent = Box::new(accent.intersection(rect)?.offset(-rect.left, -rect.top));
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                CLASS,
                w!("录制选区边框"),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                (&*accent as *const Rect).cast(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let line = Self {
            hwnd,
            _accent: accent,
        };
        unsafe {
            if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0
                || (exclude_from_capture
                    && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0)
            {
                return None;
            }
        }
        show_on_top(hwnd).then_some(line)
    }
}

impl Drop for BorderLine {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let accent = unsafe { window_state::<Rect>(hwnd, message, lparam).as_ref() };
    match message {
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_PAINT => {
            unsafe {
                let mut paint: PAINTSTRUCT = zeroed();
                let dc = BeginPaint(hwnd, &mut paint);
                if !dc.is_null() {
                    fill(dc, paint.rcPaint.into(), OUTLINE);
                    if let Some(accent) = accent {
                        fill(dc, *accent, ACCENT);
                    }
                    EndPaint(hwnd, &paint);
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}
