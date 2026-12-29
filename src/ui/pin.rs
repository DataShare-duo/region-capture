use super::{WM_PIN_CLOSED, register_window, window_state};
use crate::capture::{Pixels, Rect, Surface};
use std::cell::Cell;
use std::io;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::{core::PCWSTR, w};

const CLASS: PCWSTR = w!("RegionCapture.Pin");

pub(super) fn register() -> io::Result<()> {
    register_window(CLASS, Some(procedure), IDC_SIZEALL)
}

pub(super) struct Pin {
    hwnd: HWND,
    _state: Box<PinContent>,
}

impl Pin {
    pub fn open(owner: HWND, rect: Rect, pixels: Pixels) -> io::Result<Self> {
        let mut surface = Surface::new(pixels.width, pixels.height)?;
        surface.pixels_mut().copy_from_slice(&pixels.bgra);
        let state = Box::new(PinContent {
            owner,
            surface,
            drag_offset: Cell::new(None),
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLASS,
                w!("截图贴图"),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                (&*state as *const PinContent).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        Ok(Self {
            hwnd,
            _state: state,
        })
    }

    pub fn handle(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        unsafe {
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
            DestroyWindow(self.hwnd);
        }
    }
}

struct PinContent {
    owner: HWND,
    surface: Surface,
    drag_offset: Cell<Option<POINT>>,
}

fn move_pin(hwnd: HWND, offset: POINT) {
    let mut cursor = POINT::default();
    unsafe {
        if GetCursorPos(&mut cursor) != 0 {
            SetWindowPos(
                hwnd,
                null_mut(),
                cursor.x - offset.x,
                cursor.y - offset.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = unsafe { window_state::<PinContent>(hwnd, message, lparam).as_ref() };
    let Some(pin) = state else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    match message {
        WM_ERASEBKGND => return 1,
        WM_LBUTTONDOWN => {
            pin.drag_offset.set(Some(POINT {
                x: lparam as i16 as i32,
                y: (lparam >> 16) as i16 as i32,
            }));
            unsafe { SetCapture(hwnd) };
        }
        WM_MOUSEMOVE => {
            if let Some(offset) = pin.drag_offset.get() {
                move_pin(hwnd, offset);
            }
        }
        WM_LBUTTONUP => {
            if let Some(offset) = pin.drag_offset.take() {
                move_pin(hwnd, offset);
                unsafe { ReleaseCapture() };
            }
        }
        WM_CAPTURECHANGED => pin.drag_offset.set(None),
        WM_RBUTTONUP | WM_CLOSE => unsafe {
            PostMessageW(pin.owner, WM_PIN_CLOSED, hwnd as usize, 0);
        },
        WM_PAINT => unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut paint);
            if !dc.is_null() {
                pin.surface.paint(dc, Rect::from(paint.rcPaint));
                EndPaint(hwnd, &paint);
            }
        },
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    0
}
