use std::io;
use std::mem::{size_of, zeroed};
use std::ptr::{NonNull, null_mut};
use std::slice;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn sized(left: i32, top: i32, width: i32, height: i32) -> Self {
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    pub fn between(start: POINT, end: POINT) -> Self {
        Self {
            left: start.x.min(end.x),
            top: start.y.min(end.y),
            right: start.x.max(end.x),
            bottom: start.y.max(end.y),
        }
    }

    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub fn offset(self, x: i32, y: i32) -> Self {
        Self::sized(self.left + x, self.top + y, self.width(), self.height())
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        let rect = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (rect.width() > 0 && rect.height() > 0).then_some(rect)
    }
}

impl From<RECT> for Rect {
    fn from(rect: RECT) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }
}

impl From<Rect> for RECT {
    fn from(rect: Rect) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }
}

pub(crate) fn desktop_bounds() -> Rect {
    unsafe {
        Rect::sized(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

pub(crate) fn monitor_work_area(point: POINT) -> Rect {
    let mut info: MONITORINFO = unsafe { zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) } != 0
    {
        Rect::from(info.rcWork)
    } else {
        desktop_bounds()
    }
}

pub(crate) const fn color(red: u8, green: u8, blue: u8) -> u32 {
    red as u32 | ((green as u32) << 8) | ((blue as u32) << 16)
}

pub(crate) struct Pixels {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

pub(crate) fn rgb(bgra: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(bgra.len() / 4 * 3);
    for pixel in bgra.chunks_exact(4) {
        rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    rgb
}

pub(crate) struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: NonNull<u8>,
    width: i32,
    height: i32,
    len: usize,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> io::Result<Self> {
        let len = (width > 0 && height > 0)
            .then(|| (width as usize).checked_mul(height as usize))
            .flatten()
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|&len| len <= isize::MAX as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "画面尺寸无效"))?;

        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let Some(bits) = NonNull::new(bits.cast::<u8>()).filter(|_| !bitmap.is_null()) else {
                let error = io::Error::last_os_error();
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return Err(error);
            };
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() || previous as isize == -1 {
                let error = io::Error::last_os_error();
                DeleteObject(bitmap);
                DeleteDC(dc);
                return Err(error);
            }
            Ok(Self {
                dc,
                bitmap,
                previous,
                bits,
                width,
                height,
                len,
            })
        }
    }

    pub fn grab(&mut self, rect: Rect) -> io::Result<()> {
        debug_assert_eq!((rect.width(), rect.height()), (self.width, self.height));
        unsafe {
            let screen = GetDC(null_mut());
            if screen.is_null() {
                return Err(io::Error::last_os_error());
            }
            PatBlt(self.dc, 0, 0, self.width, self.height, BLACKNESS);
            let captured = BitBlt(
                self.dc,
                0,
                0,
                self.width,
                self.height,
                screen,
                rect.left,
                rect.top,
                SRCCOPY | CAPTUREBLT,
            );
            let error = (captured == 0).then(io::Error::last_os_error);
            ReleaseDC(null_mut(), screen);
            error.map_or(Ok(()), Err)
        }
    }

    pub fn scale_from(&mut self, source: &Self) -> io::Result<()> {
        unsafe {
            if SetStretchBltMode(self.dc, HALFTONE) == 0
                || SetBrushOrgEx(self.dc, 0, 0, null_mut()) == 0
                || StretchBlt(
                    self.dc,
                    0,
                    0,
                    self.width,
                    self.height,
                    source.dc,
                    0,
                    0,
                    source.width,
                    source.height,
                    SRCCOPY,
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn pixels(&self) -> &[u8] {
        unsafe {
            // GDI must finish drawing into the DIB before Rust reads its bytes.
            GdiFlush();
            slice::from_raw_parts(self.bits.as_ptr(), self.len)
        }
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe {
            GdiFlush();
            slice::from_raw_parts_mut(self.bits.as_ptr(), self.len)
        }
    }

    pub fn crop(&self, rect: Rect) -> Pixels {
        debug_assert_eq!(self.local_bounds().intersection(rect), Some(rect));
        let width = rect.width() as usize * 4;
        let pitch = self.width as usize * 4;
        let start = rect.left as usize * 4;
        let mut bgra = Vec::with_capacity(width * rect.height() as usize);
        let pixels = self.pixels();
        for row in rect.top as usize..rect.bottom as usize {
            let offset = row * pitch + start;
            bgra.extend_from_slice(&pixels[offset..offset + width]);
        }
        Pixels {
            width: rect.width(),
            height: rect.height(),
            bgra,
        }
    }

    pub fn local_bounds(&self) -> Rect {
        Rect::sized(0, 0, self.width, self.height)
    }

    pub fn paint(&self, target: HDC, dirty: Rect) {
        if let Some(rect) = self.local_bounds().intersection(dirty) {
            unsafe {
                BitBlt(
                    target,
                    rect.left,
                    rect.top,
                    rect.width(),
                    rect.height(),
                    self.dc,
                    rect.left,
                    rect.top,
                    SRCCOPY,
                );
            }
        }
    }

    pub fn draw_pointer(&mut self, screen_rect: Rect, finish_button: Option<Rect>) {
        unsafe {
            let mut cursor: CURSORINFO = zeroed();
            cursor.cbSize = size_of::<CURSORINFO>() as u32;
            if GetCursorInfo(&mut cursor) == 0
                || cursor.flags & CURSOR_SHOWING == 0
                || finish_button
                    .is_some_and(|rect| rect.contains(cursor.ptScreenPos.x, cursor.ptScreenPos.y))
            {
                return;
            }
            let mut icon: ICONINFO = zeroed();
            if GetIconInfo(cursor.hCursor, &mut icon) == 0 {
                return;
            }
            DrawIconEx(
                self.dc,
                cursor.ptScreenPos.x - icon.xHotspot as i32 - screen_rect.left,
                cursor.ptScreenPos.y - icon.yHotspot as i32 - screen_rect.top,
                cursor.hCursor,
                0,
                0,
                0,
                null_mut(),
                DI_NORMAL,
            );
            if !icon.hbmMask.is_null() {
                DeleteObject(icon.hbmMask);
            }
            if !icon.hbmColor.is_null() {
                DeleteObject(icon.hbmColor);
            }
        }
    }

    pub fn draw_click(&mut self, x: i32, y: i32) {
        unsafe {
            let old_brush = SelectObject(self.dc, GetStockObject(HOLLOW_BRUSH));
            for (width, stroke) in [(6, color(46, 35, 12)), (3, color(255, 206, 45))] {
                let pen = CreatePen(PS_SOLID, width, stroke);
                if !pen.is_null() {
                    let old_pen = SelectObject(self.dc, pen);
                    Ellipse(self.dc, x - 16, y - 16, x + 17, y + 17);
                    SelectObject(self.dc, old_pen);
                    DeleteObject(pen);
                }
            }
            SelectObject(self.dc, old_brush);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_monitor_drag_preserves_physical_coordinates() {
        let desktop = Rect::sized(-2048, -250, 4608, 1850);
        let selection = Rect::between(POINT { x: 45, y: 24 }, POINT { x: -65, y: -12 });
        let local = selection.offset(-desktop.left, -desktop.top);
        assert_eq!(local, Rect::sized(1983, 238, 110, 36));
        assert_eq!(local.offset(desktop.left, desktop.top), selection);
        assert!(selection.contains(-1, 0));
        assert!(!selection.contains(45, 0));
    }
}
