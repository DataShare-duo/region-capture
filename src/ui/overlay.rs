use super::appearance::{ACCENT, OUTLINE, PANEL, TEXT, fill, outline_thickness, scale};
use super::{Action, TITLE, WM_SELECTION, register_window, window_state};
use crate::capture::{Pixels, Rect, Surface, color, monitor_work_area};
use crate::output::wide;
use crate::recording::GifScale;
use std::cell::Cell;
use std::io;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::MK_LBUTTON;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::{core::PCWSTR, w};

const CLASS: PCWSTR = w!("RegionCapture.Selection");
const BUTTONS: [(Action, i32); 5] = [
    (Action::Copy, 98),
    (Action::Png, 98),
    (Action::Gif, 98),
    (Action::GifScale, 106),
    (Action::Pin, 98),
];

#[derive(Clone, Copy)]
struct Toolbar {
    bounds: Rect,
    widths: [i32; BUTTONS.len()],
}

impl Toolbar {
    fn buttons(self) -> impl Iterator<Item = (Action, Rect)> {
        let mut left = self.bounds.left;
        BUTTONS
            .into_iter()
            .zip(self.widths)
            .map(move |((action, _), width)| {
                let button = Rect::sized(left, self.bounds.top, width, self.bounds.height());
                left += width;
                (action, button)
            })
    }
}

pub(super) fn register() -> io::Result<()> {
    register_window(CLASS, Some(procedure), IDC_CROSS)
}

pub(super) struct Overlay {
    hwnd: HWND,
    canvas: Box<Canvas>,
}

impl Overlay {
    pub fn open(owner: HWND, desktop: Rect, gif_scale: GifScale) -> io::Result<Self> {
        let mut snapshot = Surface::new(desktop.width(), desktop.height())?;
        snapshot.grab(desktop)?;
        let mut dimmed = Surface::new(desktop.width(), desktop.height())?;
        for (target, original) in dimmed
            .pixels_mut()
            .chunks_exact_mut(4)
            .zip(snapshot.pixels().chunks_exact(4))
        {
            target[0] = (u16::from(original[0]) * 104 / 256) as u8;
            target[1] = (u16::from(original[1]) * 104 / 256) as u8;
            target[2] = (u16::from(original[2]) * 104 / 256) as u8;
        }
        let canvas = Box::new(Canvas {
            owner,
            desktop,
            snapshot,
            dimmed,
            anchor: Cell::new(None),
            selection: Cell::new(None),
            pressed: Cell::new(None),
            hovered: Cell::new(None),
            gif_scale: Cell::new(gif_scale),
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLASS,
                TITLE,
                WS_POPUP,
                desktop.left,
                desktop.top,
                desktop.width(),
                desktop.height(),
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                (&*canvas as *const Canvas).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
        }
        Ok(Self { hwnd, canvas })
    }

    pub fn selected_rect(&self) -> Option<Rect> {
        self.canvas
            .selection
            .get()
            .map(|rect| rect.offset(self.canvas.desktop.left, self.canvas.desktop.top))
    }

    pub fn dpi(&self) -> u32 {
        unsafe { GetDpiForWindow(self.hwnd) }
    }

    pub fn crop(&self) -> Option<Pixels> {
        self.canvas
            .selection
            .get()
            .map(|rect| self.canvas.snapshot.crop(rect))
    }

    pub fn choose_gif_scale(&self, rect: Rect) -> io::Result<Option<GifScale>> {
        let Some((_, button)) = self.canvas.toolbar(self.hwnd).and_then(|toolbar| {
            toolbar
                .buttons()
                .find(|(action, _)| *action == Action::GifScale)
        }) else {
            return Ok(None);
        };
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return Err(io::Error::last_os_error());
        }
        let current = self.canvas.gif_scale.get();
        for scale in GifScale::OPTIONS {
            let (width, height) = scale.dimensions(rect);
            let original = if scale == GifScale::Original {
                "原始 "
            } else {
                ""
            };
            let title = wide(&format!(
                "{original}{}%   ·   {width} × {height}",
                scale.percent()
            ));
            let flags = if scale == current {
                MF_CHECKED
            } else {
                MF_STRING
            };
            if unsafe { AppendMenuW(menu, flags, scale.percent() as usize, title.as_ptr()) } == 0 {
                let error = io::Error::last_os_error();
                unsafe { DestroyMenu(menu) };
                return Err(error);
            }
        }
        let button = button.offset(self.canvas.desktop.left, self.canvas.desktop.top);
        let selected = unsafe {
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTALIGN | TPM_RIGHTBUTTON,
                button.right,
                button.bottom,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(menu);
            command
        };
        let selected = GifScale::OPTIONS
            .into_iter()
            .find(|scale| i32::from(scale.percent()) == selected);
        if let Some(scale) = selected {
            self.canvas.gif_scale.set(scale);
            invalidate(self.hwnd);
        }
        Ok(selected)
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
            DestroyWindow(self.hwnd);
        }
    }
}

struct Canvas {
    owner: HWND,
    desktop: Rect,
    snapshot: Surface,
    dimmed: Surface,
    anchor: Cell<Option<POINT>>,
    selection: Cell<Option<Rect>>,
    pressed: Cell<Option<Action>>,
    hovered: Cell<Option<Action>>,
    gif_scale: Cell<GifScale>,
}

impl Canvas {
    fn work_area(&self, point: POINT) -> Rect {
        let point = POINT {
            x: point.x + self.desktop.left,
            y: point.y + self.desktop.top,
        };
        monitor_work_area(point).offset(-self.desktop.left, -self.desktop.top)
    }

    fn toolbar(&self, hwnd: HWND) -> Option<Toolbar> {
        if self.anchor.get().is_some() {
            return None;
        }
        let rect = self.selection.get()?;
        let work = self.work_area(POINT {
            x: rect.right - 1,
            y: rect.bottom - 1,
        });
        let max_button_width = work.width() / BUTTONS.len() as i32;
        let widths = BUTTONS.map(|(_, dip)| scaled(hwnd, dip).min(max_button_width));
        let width: i32 = widths.iter().sum();
        let height = scaled(hwnd, 40).min(work.height());
        let gap = scaled(hwnd, 7);
        let x = (rect.right - width).clamp(work.left, work.right - width);
        let y = if rect.bottom + gap + height <= work.bottom {
            rect.bottom + gap
        } else {
            rect.top - gap - height
        };
        Some(Toolbar {
            bounds: Rect::sized(x, y.clamp(work.top, work.bottom - height), width, height),
            widths,
        })
    }

    fn size_label(&self, hwnd: HWND, rect: Rect, toolbar: Option<Rect>) -> Rect {
        let work = self.work_area(POINT {
            x: rect.left,
            y: rect.top,
        });
        let width = scaled(hwnd, 108).min(work.width());
        let height = scaled(hwnd, 25).min(work.height());
        let gap = scaled(hwnd, 6);
        let x = rect.left.clamp(work.left, work.right - width);
        let y = rect.top.clamp(work.top, work.bottom - height);
        [
            Rect::sized(x, rect.top - gap - height, width, height),
            Rect::sized(rect.right + gap, y, width, height),
            Rect::sized(x, rect.bottom + gap, width, height),
            Rect::sized(rect.left - gap - width, y, width, height),
        ]
        .into_iter()
        .find(|label| {
            work.intersection(*label) == Some(*label)
                && toolbar.is_none_or(|bar| bar.intersection(*label).is_none())
        })
        .unwrap_or_else(|| {
            Rect::sized(
                (x + gap).min(work.right - width),
                (y + gap).min(work.bottom - height),
                width,
                height,
            )
        })
    }

    fn action_at(&self, hwnd: HWND, point: POINT) -> Option<Action> {
        self.toolbar(hwnd)?
            .buttons()
            .find(|(_, button)| button.contains(point.x, point.y))
            .map(|(action, _)| action)
    }

    fn send(&self, action: Action) {
        unsafe { PostMessageW(self.owner, WM_SELECTION, action as usize, 0) };
    }

    fn update_selection(&self, anchor: POINT, cursor: POINT) {
        self.selection
            .set(Rect::between(anchor, cursor).intersection(self.snapshot.local_bounds()));
    }

    fn paint(&self, hwnd: HWND) {
        let mut paint: PAINTSTRUCT = unsafe { zeroed() };
        let dc = unsafe { BeginPaint(hwnd, &mut paint) };
        if dc.is_null() {
            return;
        }
        let dirty = Rect::from(paint.rcPaint);
        self.dimmed.paint(dc, dirty);
        let font = unsafe {
            CreateFontW(
                -scaled(hwnd, 15),
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                DEFAULT_PITCH as u32,
                w!("Microsoft YaHei UI"),
            )
        };
        let previous = if font.is_null() {
            null_mut()
        } else {
            unsafe { SelectObject(dc, font) }
        };
        let toolbar = self.toolbar(hwnd);
        if let Some(rect) = self.selection.get() {
            if let Some(visible) = dirty.intersection(rect) {
                self.snapshot.paint(dc, visible);
            }
            draw_outline(dc, hwnd, rect);
            let label = self.size_label(hwnd, rect, toolbar.map(|bar| bar.bounds));
            fill(dc, label, PANEL);
            text(dc, label, &format!("{} × {}", rect.width(), rect.height()));
        } else if self.anchor.get().is_none() {
            let mut cursor = POINT::default();
            unsafe { GetCursorPos(&mut cursor) };
            let work = self.work_area(POINT {
                x: cursor.x - self.desktop.left,
                y: cursor.y - self.desktop.top,
            });
            let width = scaled(hwnd, 250).min(work.width());
            let hint = Rect::sized(
                work.left + (work.width() - width) / 2,
                work.top + scaled(hwnd, 26),
                width,
                scaled(hwnd, 36),
            );
            fill(dc, hint, PANEL);
            text(dc, hint, "拖动鼠标框选   Esc 取消");
        }
        if let Some(bar) = toolbar {
            fill(dc, bar.bounds, PANEL);
            let gif_scale = format!("分辨率 {}% ▾", self.gif_scale.get().percent());
            for (action, bounds) in bar.buttons() {
                if self.hovered.get() == Some(action) {
                    fill(dc, bounds, color(47, 67, 87));
                } else if action == Action::Gif {
                    fill(dc, bounds, color(24, 73, 85));
                }
                let label = match action {
                    Action::Copy => "复制  C",
                    Action::Png => "存 PNG  S",
                    Action::Gif => "录 GIF  G",
                    Action::GifScale => &gif_scale,
                    Action::Pin => "贴图  P",
                    Action::Cancel => continue,
                };
                text(dc, bounds, label);
            }
        }
        unsafe {
            if !previous.is_null() {
                SelectObject(dc, previous);
            }
            if !font.is_null() {
                DeleteObject(font);
            }
            EndPaint(hwnd, &paint);
        }
    }
}

fn scaled(hwnd: HWND, pixels: i32) -> i32 {
    scale(unsafe { GetDpiForWindow(hwnd) }, pixels)
}

fn draw_outline(dc: HDC, hwnd: HWND, rect: Rect) {
    let (width, contrast) = outline_thickness(unsafe { GetDpiForWindow(hwnd) }, rect);
    let outside = Rect::sized(
        rect.left - contrast,
        rect.top - contrast,
        rect.width() + 2 * contrast,
        rect.height() + 2 * contrast,
    );
    border(dc, outside, width + contrast, OUTLINE);
    border(dc, rect, width, ACCENT);
}

fn border(dc: HDC, rect: Rect, width: i32, shade: u32) {
    let horizontal = width.min(rect.height());
    let vertical = width.min(rect.width());
    for side in [
        Rect::sized(rect.left, rect.top, rect.width(), horizontal),
        Rect::sized(
            rect.left,
            rect.bottom - horizontal,
            rect.width(),
            horizontal,
        ),
        Rect::sized(rect.left, rect.top, vertical, rect.height()),
        Rect::sized(rect.right - vertical, rect.top, vertical, rect.height()),
    ] {
        fill(dc, side, shade);
    }
}

fn text(dc: HDC, bounds: Rect, value: &str) {
    let value = wide(value);
    unsafe {
        SetTextColor(dc, TEXT);
        SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(
            dc,
            value.as_ptr(),
            -1,
            &mut bounds.into(),
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

fn point(lparam: LPARAM) -> POINT {
    POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    }
}

fn invalidate(hwnd: HWND) {
    unsafe { InvalidateRect(hwnd, null(), 0) };
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = unsafe { window_state::<Canvas>(hwnd, message, lparam).as_ref() };
    let Some(canvas) = state else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    match message {
        WM_ERASEBKGND => return 1,
        WM_PAINT => canvas.paint(hwnd),
        WM_LBUTTONDOWN => {
            let position = point(lparam);
            if let Some(action) = canvas.action_at(hwnd, position) {
                canvas.pressed.set(Some(action));
            } else {
                canvas.anchor.set(Some(position));
                canvas.selection.set(None);
                canvas.hovered.set(None);
                invalidate(hwnd);
            }
            unsafe { SetCapture(hwnd) };
        }
        WM_MOUSEMOVE => {
            let position = point(lparam);
            if let Some(anchor) = canvas.anchor.get() {
                if wparam & MK_LBUTTON as usize != 0 {
                    canvas.update_selection(anchor, position);
                    invalidate(hwnd);
                }
            } else {
                let hovered = canvas.action_at(hwnd, position);
                if canvas.hovered.replace(hovered) != hovered
                    && let Some(bar) = canvas.toolbar(hwnd)
                {
                    unsafe { InvalidateRect(hwnd, &bar.bounds.into(), 0) };
                }
            }
        }
        WM_LBUTTONUP => {
            let position = point(lparam);
            if let Some(action) = canvas.pressed.take() {
                if canvas.action_at(hwnd, position) == Some(action) {
                    canvas.send(action);
                }
            } else if let Some(anchor) = canvas.anchor.take() {
                canvas.update_selection(anchor, position);
                invalidate(hwnd);
            }
            unsafe { ReleaseCapture() };
        }
        WM_CAPTURECHANGED => {
            canvas.pressed.set(None);
            if canvas.anchor.take().is_some() {
                invalidate(hwnd);
            }
        }
        WM_SETCURSOR => {
            let mut cursor = POINT::default();
            unsafe {
                GetCursorPos(&mut cursor);
                ScreenToClient(hwnd, &mut cursor);
                let style = if canvas.action_at(hwnd, cursor).is_some() {
                    IDC_ARROW
                } else {
                    IDC_CROSS
                };
                SetCursor(LoadCursorW(null_mut(), style));
            }
            return 1;
        }
        WM_CLOSE => canvas.send(Action::Cancel),
        WM_KEYDOWN => {
            let action = match wparam as u16 {
                VK_ESCAPE => Some(Action::Cancel),
                VK_RETURN | 0x43 => Some(Action::Copy),
                0x53 => Some(Action::Png),
                0x47 => Some(Action::Gif),
                0x50 => Some(Action::Pin),
                _ => None,
            };
            if let Some(action) = action
                && (action == Action::Cancel
                    || (canvas.anchor.get().is_none() && canvas.selection.get().is_some()))
            {
                canvas.send(action);
            }
        }
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    0
}
