use crate::capture::{Rect, Surface};
use crate::gif_encoding::GifWriter;
use std::cell::RefCell;
use std::io::{self, BufWriter, Write};
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tempfile::{Builder, NamedTempFile};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const FRAME_INTERVAL: Duration = Duration::from_millis(100);
const RING_LIFETIME: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u16)]
pub(crate) enum GifScale {
    Original = 100,
    #[default]
    ThreeQuarters = 75,
    Half = 50,
    Quarter = 25,
}

impl GifScale {
    pub const OPTIONS: [Self; 4] = [
        Self::Original,
        Self::ThreeQuarters,
        Self::Half,
        Self::Quarter,
    ];

    pub fn percent(self) -> u16 {
        self as u16
    }

    pub fn dimensions(self, rect: Rect) -> (i32, i32) {
        let scaled =
            |pixels| ((i64::from(pixels) * i64::from(self.percent()) + 50) / 100).max(1) as i32;
        (scaled(rect.width()), scaled(rect.height()))
    }
}

struct Click {
    x: i32,
    y: i32,
    at: Instant,
}

struct MouseRoute {
    rect: Rect,
    finish_button: Option<Rect>,
    clicks: SyncSender<Click>,
}

thread_local! {
    static MOUSE_ROUTE: RefCell<Option<MouseRoute>> = const { RefCell::new(None) };
}

struct MouseHook(HHOOK);

impl MouseHook {
    fn install(
        rect: Rect,
        finish_button: Option<Rect>,
        clicks: SyncSender<Click>,
    ) -> io::Result<Self> {
        let hook = unsafe {
            SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(mouse_proc),
                GetModuleHandleW(null_mut()),
                0,
            )
        };
        if hook.is_null() {
            return Err(io::Error::last_os_error());
        }
        MOUSE_ROUTE.with(|route| {
            route.replace(Some(MouseRoute {
                rect,
                finish_button,
                clicks,
            }))
        });
        Ok(Self(hook))
    }
}

impl Drop for MouseHook {
    fn drop(&mut self) {
        MOUSE_ROUTE.with(|route| route.replace(None));
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(
            wparam as u32,
            WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN
        )
    {
        let point = unsafe { (*(lparam as *const MSLLHOOKSTRUCT)).pt };
        MOUSE_ROUTE.with(|route| {
            if let Ok(route) = route.try_borrow()
                && let Some(route) = route.as_ref()
                && route.rect.contains(point.x, point.y)
                && route
                    .finish_button
                    .is_none_or(|button| !button.contains(point.x, point.y))
            {
                let _ = route.clicks.try_send(Click {
                    x: point.x - route.rect.left,
                    y: point.y - route.rect.top,
                    at: Instant::now(),
                });
            }
        });
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

pub(crate) struct Recording {
    stop: Option<Sender<Instant>>,
    result: Receiver<io::Result<NamedTempFile>>,
    thread: Option<JoinHandle<()>>,
    hook: Option<MouseHook>,
}

impl Recording {
    pub fn start(rect: Rect, finish_button: Option<Rect>, scale: GifScale) -> io::Result<Self> {
        let (width, height) = scale.dimensions(rect);
        let width = u16::try_from(width).map_err(io::Error::other)?;
        let height = u16::try_from(height).map_err(io::Error::other)?;
        let (stop, stopped) = mpsc::channel();
        let (result, recorded) = mpsc::channel();
        let (send_click, clicks) = mpsc::sync_channel(128);
        let hook = MouseHook::install(rect, finish_button, send_click)?;
        let thread = thread::Builder::new()
            .name("gif-recording".into())
            .spawn(move || {
                let _ = result.send(record_gif(
                    rect,
                    width,
                    height,
                    stopped,
                    clicks,
                    finish_button,
                ));
            })?;
        Ok(Self {
            stop: Some(stop),
            result: recorded,
            thread: Some(thread),
            hook: Some(hook),
        })
    }

    pub fn is_running(&self) -> bool {
        self.stop.is_some()
    }

    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(Instant::now());
        }
        self.hook.take();
    }

    pub fn poll(&self) -> Option<io::Result<NamedTempFile>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(io::Error::other("录制线程异常结束"))),
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn ticks(elapsed: Duration) -> u64 {
    ((elapsed.as_micros() + 5_000) / 10_000) as u64
}

fn record_gif(
    rect: Rect,
    width: u16,
    height: u16,
    stopped: Receiver<Instant>,
    clicks: Receiver<Click>,
    finish_button: Option<Rect>,
) -> io::Result<NamedTempFile> {
    let mut surface = Surface::new(rect.width(), rect.height())?;
    let (output_width, output_height) = (i32::from(width), i32::from(height));
    let mut scaled = ((output_width, output_height) != (rect.width(), rect.height()))
        .then(|| Surface::new(output_width, output_height))
        .transpose()?;
    let mut file = Builder::new()
        .prefix("region-capture-")
        .suffix(".gif")
        .tempfile()?;
    let mut encoder = GifWriter::new(BufWriter::new(file.as_file_mut()), width, height)?;
    let started = Instant::now();
    let mut active_clicks = Vec::<Click>::new();
    let end = loop {
        let sampled = Instant::now();
        surface.grab(rect)?;
        active_clicks.extend(clicks.try_iter());
        active_clicks.retain(|click| sampled.saturating_duration_since(click.at) < RING_LIFETIME);
        for click in &active_clicks {
            surface.draw_click(click.x, click.y);
        }
        surface.draw_pointer(rect, finish_button);
        let pixels = if let Some(scaled) = &mut scaled {
            scaled.scale_from(&surface)?;
            scaled.pixels()
        } else {
            surface.pixels()
        };
        encoder.sample(pixels, ticks(sampled.duration_since(started)))?;
        match stopped.recv_timeout(FRAME_INTERVAL.saturating_sub(sampled.elapsed())) {
            Ok(stopped_at) => break ticks(stopped_at.saturating_duration_since(started)),
            Err(RecvTimeoutError::Disconnected) => break ticks(started.elapsed()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    };
    encoder.finish(end)?.flush()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolutions_round_odd_dimensions_without_empty_output() {
        let rect = Rect::sized(-100, 0, 819, 725);
        assert_eq!(GifScale::Original.dimensions(rect), (819, 725));
        assert_eq!(GifScale::ThreeQuarters.dimensions(rect), (614, 544));
        assert_eq!(GifScale::Half.dimensions(rect), (410, 363));
        assert_eq!(GifScale::Quarter.dimensions(rect), (205, 181));
        assert_eq!(
            GifScale::Quarter.dimensions(Rect::sized(0, 0, 1, 1)),
            (1, 1)
        );
    }
}
