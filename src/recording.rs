use crate::capture::{Rect, Surface, rgb};
use gif::{DisposalMethod, Encoder, Frame, Repeat};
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
    pub fn start(rect: Rect, finish_button: Option<Rect>) -> io::Result<Self> {
        let width = u16::try_from(rect.width()).map_err(io::Error::other)?;
        let height = u16::try_from(rect.height()).map_err(io::Error::other)?;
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

struct Pending {
    bgra: Vec<u8>,
    since: u64,
}

fn ticks(elapsed: Duration) -> u64 {
    ((elapsed.as_micros() + 5_000) / 10_000) as u64
}

fn write_frame(
    encoder: &mut Encoder<impl Write>,
    width: u16,
    height: u16,
    pending: Pending,
    end: u64,
) -> io::Result<()> {
    let mut frame = Frame::from_rgb_speed(width, height, &rgb(&pending.bgra), 10);
    frame.dispose = DisposalMethod::Keep;
    let mut remaining = end.saturating_sub(pending.since).max(1);
    while remaining > 0 {
        frame.delay = remaining.min(u64::from(u16::MAX)) as u16;
        encoder.write_frame(&frame).map_err(io::Error::other)?;
        remaining -= u64::from(frame.delay);
    }
    Ok(())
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
    let mut file = Builder::new()
        .prefix("region-capture-")
        .suffix(".gif")
        .tempfile()?;
    let mut encoder = Encoder::new(BufWriter::new(file.as_file_mut()), width, height, &[])
        .map_err(io::Error::other)?;
    encoder
        .set_repeat(Repeat::Infinite)
        .map_err(io::Error::other)?;
    let started = Instant::now();
    let mut pending: Option<Pending> = None;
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
        let pixels = surface.pixels();
        if pending.as_ref().is_none_or(|frame| frame.bgra != pixels) {
            let sample_tick = ticks(sampled.duration_since(started));
            let since = if let Some(frame) = pending.take() {
                write_frame(&mut encoder, width, height, frame, sample_tick)?;
                sample_tick
            } else {
                0
            };
            pending = Some(Pending {
                bgra: pixels.to_vec(),
                since,
            });
        }
        match stopped.recv_timeout(FRAME_INTERVAL.saturating_sub(sampled.elapsed())) {
            Ok(stopped_at) => break ticks(stopped_at.saturating_duration_since(started)),
            Err(RecvTimeoutError::Disconnected) => break ticks(started.elapsed()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    };
    if let Some(frame) = pending {
        write_frame(&mut encoder, width, height, frame, end)?;
    }
    encoder.into_inner().map_err(io::Error::other)?.flush()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_keeps_elapsed_time_across_slow_frames() {
        let mut bytes = Vec::new();
        {
            let mut encoder = Encoder::new(&mut bytes, 1, 1, &[]).unwrap();
            let changes = [(0, 112, 0), (112, 361, 255), (361, 45_012, 0)];
            for (before, after, red) in changes {
                write_frame(
                    &mut encoder,
                    1,
                    1,
                    Pending {
                        bgra: vec![0, 0, red, 255],
                        since: ticks(Duration::from_millis(before)),
                    },
                    ticks(Duration::from_millis(after)),
                )
                .unwrap();
            }
        }
        let mut decoded = gif::DecodeOptions::new()
            .read_info(io::Cursor::new(bytes))
            .unwrap();
        let mut delays = Vec::new();
        while let Some(frame) = decoded.read_next_frame().unwrap() {
            delays.push(frame.delay);
        }
        assert_eq!(delays, [11, 25, 4_465]);
    }
}
