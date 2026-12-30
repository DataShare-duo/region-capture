mod appearance;
mod overlay;
mod pin;
mod recording_border;
mod recording_finish;

use crate::capture::{Pixels, Rect, desktop_bounds};
use crate::output::{self, Format, wide};
use crate::recording::{GifScale, Recording};
use overlay::Overlay;
use pin::Pin;
use recording_border::RecordingBorder;
use std::cell::RefCell;
use std::io;
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::{core::PCWSTR, w};

const TRAY_CLASS: PCWSTR = w!("RegionCapture.Tray");
const TITLE: PCWSTR = w!("选区截图");
const APP_ICON: PCWSTR = std::ptr::without_provenance(1);
const RECORDING_ICON: PCWSTR = std::ptr::without_provenance(2);
const WM_TRAY: u32 = WM_APP + 1;
const WM_SELECTION: u32 = WM_APP + 2;
const WM_PIN_CLOSED: u32 = WM_APP + 3;
const WM_RECORDING_DONE: u32 = WM_APP + 4;
const HOTKEY: i32 = 1;
const RECORDING_TIMER: usize = 1;
const MENU_CAPTURE: u32 = 100;
const MENU_CLEAR_PINS: u32 = 101;
const MENU_EXIT: u32 = 102;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
enum Action {
    Copy = 1,
    Png = 2,
    Gif = 3,
    Pin = 4,
    Cancel = 5,
    GifScale = 6,
}

impl Action {
    fn from_id(id: usize) -> Option<Self> {
        match id {
            1 => Some(Self::Copy),
            2 => Some(Self::Png),
            3 => Some(Self::Gif),
            4 => Some(Self::Pin),
            5 => Some(Self::Cancel),
            6 => Some(Self::GifScale),
            _ => None,
        }
    }
}

struct MutexHandle(HANDLE);

impl Drop for MutexHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(crate) fn run() -> io::Result<()> {
    let handle = unsafe { CreateMutexW(null(), 0, w!("Local\\RegionCapture-v1")) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _mutex = MutexHandle(handle);
    if already_running {
        return Ok(());
    }

    register_window(TRAY_CLASS, Some(tray_proc), IDC_ARROW)?;
    overlay::register()?;
    pin::register()?;
    recording_border::register()?;
    recording_finish::register()?;
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            TRAY_CLASS,
            TITLE,
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    if hwnd.is_null() {
        return Err(io::Error::last_os_error());
    }
    let hotkey = unsafe {
        RegisterHotKey(
            hwnd,
            HOTKEY,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            b'G' as u32,
        )
    } != 0;
    let app = App {
        hwnd,
        hotkey,
        taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        overlay: None,
        previous_focus: null_mut(),
        pins: Vec::new(),
        gif_scale: GifScale::default(),
        recording: None,
        recording_border: None,
        exiting: false,
    };
    if !app.tray_icon(NIM_ADD) {
        return Err(io::Error::other("Windows 未能创建托盘图标"));
    }
    APP.with(|slot| slot.replace(Some(app)));

    let result = loop {
        let mut message: MSG = unsafe { zeroed() };
        match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
            -1 => break Err(io::Error::last_os_error()),
            0 => break Ok(()),
            _ => unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    };
    APP.with(RefCell::take);
    result
}

struct App {
    hwnd: HWND,
    hotkey: bool,
    taskbar_created: u32,
    overlay: Option<Overlay>,
    previous_focus: HWND,
    pins: Vec<Pin>,
    gif_scale: GifScale,
    recording: Option<Recording>,
    recording_border: Option<RecordingBorder>,
    exiting: bool,
}

impl App {
    fn tray_icon(&self, command: u32) -> bool {
        let (icon, tip) = match self.recording.as_ref() {
            Some(recording) if recording.is_running() => (
                RECORDING_ICON,
                if self.hotkey {
                    "录制中 · Ctrl + Alt + G 停止"
                } else {
                    "录制中 · 点击托盘图标停止"
                },
            ),
            Some(_) => (RECORDING_ICON, "正在完成 GIF"),
            None if self.hotkey => (APP_ICON, "选区截图 · Ctrl + Alt + G"),
            None => (APP_ICON, "选区截图 · 热键被占用，点击此图标框选"),
        };
        let mut data: NOTIFYICONDATAW = unsafe { zeroed() };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.hwnd;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = unsafe { LoadIconW(GetModuleHandleW(null()), icon) };
        let tip = wide(tip);
        data.szTip[..tip.len()].copy_from_slice(&tip);
        (unsafe { Shell_NotifyIconW(command, &data) }) != 0
    }

    fn toggle_capture(&mut self) {
        if self.recording.is_some() {
            self.stop_recording();
        } else if self.overlay.is_none() {
            self.previous_focus = unsafe { GetForegroundWindow() };
            unsafe { DwmFlush() };
            match Overlay::open(self.hwnd, desktop_bounds(), self.gif_scale) {
                Ok(overlay) => self.overlay = Some(overlay),
                Err(error) => error_message(self.hwnd, &format!("无法读取桌面画面\n{error}")),
            }
        }
    }

    fn dismiss_overlay(&mut self) {
        if self.overlay.take().is_some() && !self.previous_focus.is_null() {
            unsafe { SetForegroundWindow(self.previous_focus) };
        }
        self.previous_focus = null_mut();
    }

    fn select(&mut self, action: Action) {
        if action == Action::Cancel {
            self.dismiss_overlay();
            return;
        }
        let Some(overlay) = self.overlay.as_ref() else {
            return;
        };
        let Some(rect) = overlay.selected_rect() else {
            return;
        };
        if action == Action::GifScale {
            match overlay.choose_gif_scale(rect) {
                Ok(Some(scale)) => self.gif_scale = scale,
                Ok(None) => {}
                Err(error) => {
                    error_message(self.hwnd, &format!("无法打开 GIF 分辨率选项\n{error}"))
                }
            }
            return;
        }
        let dpi = overlay.dpi();
        let pixels = if action == Action::Gif {
            None
        } else {
            overlay.crop()
        };
        self.dismiss_overlay();
        let result = match (action, pixels) {
            (Action::Copy, Some(pixels)) => output::copy_bitmap(self.hwnd, &pixels)
                .map_err(|error| format!("无法复制截图\n{error}")),
            (Action::Png, Some(pixels)) => {
                self.save(Format::Png, |path| output::save_png(path, &pixels));
                Ok(())
            }
            (Action::Pin, Some(pixels)) => self.open_pin(rect, pixels),
            (Action::Gif, _) => self.start_recording(rect, dpi),
            _ => Ok(()),
        };
        if let Err(error) = result {
            error_message(self.hwnd, &error);
        }
    }

    fn open_pin(&mut self, rect: Rect, pixels: Pixels) -> Result<(), String> {
        let pin =
            Pin::open(self.hwnd, rect, pixels).map_err(|error| format!("无法打开贴图\n{error}"))?;
        self.pins.push(pin);
        Ok(())
    }

    fn start_recording(&mut self, rect: Rect, dpi: u32) -> Result<(), String> {
        if unsafe { SetTimer(self.hwnd, RECORDING_TIMER, 75, None) } == 0 {
            return Err(format!("无法启动录制\n{}", io::Error::last_os_error()));
        }
        let border = RecordingBorder::open(self.hwnd, rect, dpi);
        unsafe { DwmFlush() };
        match Recording::start(rect, border.finish_button_bounds(), self.gif_scale) {
            Ok(recording) => {
                self.recording = Some(recording);
                self.recording_border = Some(border);
                self.tray_icon(NIM_MODIFY);
                Ok(())
            }
            Err(error) => {
                unsafe { KillTimer(self.hwnd, RECORDING_TIMER) };
                Err(format!("无法启动录制\n{error}"))
            }
        }
    }

    fn stop_recording(&mut self) {
        if let Some(recording) = &mut self.recording
            && recording.is_running()
        {
            recording.stop();
            self.recording_border.take();
            self.tray_icon(NIM_MODIFY);
        }
    }

    fn finish_recording(&mut self) {
        let Some(result) = self.recording.as_ref().and_then(Recording::poll) else {
            if let Some(border) = &self.recording_border {
                border.keep_on_top();
            }
            return;
        };
        self.recording_border.take();
        self.recording.take();
        unsafe { KillTimer(self.hwnd, RECORDING_TIMER) };
        self.tray_icon(NIM_MODIFY);
        match result {
            Ok(mut file) => self.save(Format::Gif, |path| output::save_gif(path, &mut file)),
            Err(error) => error_message(self.hwnd, &format!("无法完成录制\n{error}")),
        }
        if self.exiting {
            unsafe { PostQuitMessage(0) };
        }
    }

    fn save(&self, format: Format, mut write: impl FnMut(&Path) -> io::Result<()>) {
        loop {
            let error = match output::choose_path(self.hwnd, format) {
                Ok(Some(path)) => match write(&path) {
                    Ok(()) => return,
                    Err(error) => error,
                },
                Ok(None) => return,
                Err(error) => error,
            };
            let message = wide(&format!("保存失败，可以重试并选择保存位置\n{error}"));
            let choice = unsafe {
                MessageBoxW(
                    self.hwnd,
                    message.as_ptr(),
                    TITLE,
                    MB_ICONERROR | MB_RETRYCANCEL,
                )
            };
            if choice != IDRETRY {
                return;
            }
        }
    }

    fn tray_menu(&mut self) {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let (title, state) = match self.recording.as_ref() {
                Some(recording) if !recording.is_running() => (w!("正在完成 GIF…"), MF_GRAYED),
                Some(_) if self.hotkey => (w!("停止录制\tCtrl + Alt + G"), MF_STRING),
                Some(_) => (w!("停止录制"), MF_STRING),
                None if self.hotkey => (w!("框选\tCtrl + Alt + G"), MF_STRING),
                None => (w!("框选"), MF_STRING),
            };
            AppendMenuW(menu, state, MENU_CAPTURE as usize, title);
            if !self.pins.is_empty() {
                AppendMenuW(
                    menu,
                    MF_STRING,
                    MENU_CLEAR_PINS as usize,
                    w!("关闭全部贴图"),
                );
            }
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, MENU_EXIT as usize, w!("退出"));
            let foreground = GetForegroundWindow();
            SetForegroundWindow(self.hwnd);
            let mut mouse = POINT::default();
            GetCursorPos(&mut mouse);
            let option = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                mouse.x,
                mouse.y,
                0,
                self.hwnd,
                null(),
            ) as u32;
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            if !foreground.is_null() && foreground != self.hwnd {
                SetForegroundWindow(foreground);
            }
            match option {
                MENU_CAPTURE => self.toggle_capture(),
                MENU_CLEAR_PINS => self.pins.clear(),
                MENU_EXIT => self.exit(),
                _ => {}
            }
        }
    }

    fn exit(&mut self) {
        self.dismiss_overlay();
        self.exiting = true;
        if self.recording.is_some() {
            self.stop_recording();
        } else {
            unsafe { PostQuitMessage(0) };
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.overlay.take();
        self.recording_border.take();
        self.recording.take();
        self.pins.clear();
        self.tray_icon(NIM_DELETE);
        unsafe {
            KillTimer(self.hwnd, RECORDING_TIMER);
            if self.hotkey {
                UnregisterHotKey(self.hwnd, HOTKEY);
            }
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = APP.with(|slot| {
        // Native menus and dialogs pump messages before they return.
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return false;
        };
        let Some(app) = slot.as_mut() else {
            return false;
        };
        match message {
            WM_HOTKEY if wparam == HOTKEY as usize => app.toggle_capture(),
            WM_TRAY => match lparam as u32 {
                WM_LBUTTONUP => app.toggle_capture(),
                WM_RBUTTONUP | WM_CONTEXTMENU => app.tray_menu(),
                _ => {}
            },
            WM_SELECTION => {
                if let Some(action) = Action::from_id(wparam) {
                    app.select(action);
                }
            }
            WM_PIN_CLOSED => app.pins.retain(|pin| pin.handle() as usize != wparam),
            WM_RECORDING_DONE => {
                if app
                    .recording_border
                    .as_ref()
                    .is_some_and(|border| border.finish_button_is(wparam as HWND))
                {
                    app.stop_recording();
                }
            }
            WM_TIMER if wparam == RECORDING_TIMER => app.finish_recording(),
            WM_DISPLAYCHANGE => {
                app.dismiss_overlay();
                app.stop_recording();
            }
            WM_CLOSE => app.exit(),
            message if message != 0 && message == app.taskbar_created => {
                app.tray_icon(NIM_ADD);
            }
            _ => return false,
        }
        true
    });
    if handled {
        0
    } else {
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }
}

fn register_window(class_name: PCWSTR, procedure: WNDPROC, cursor: PCWSTR) -> io::Result<()> {
    let class = WNDCLASSW {
        hInstance: unsafe { GetModuleHandleW(null()) },
        hIcon: unsafe { LoadIconW(GetModuleHandleW(null()), APP_ICON) },
        hCursor: unsafe { LoadCursorW(null_mut(), cursor) },
        lpfnWndProc: procedure,
        lpszClassName: class_name,
        ..unsafe { zeroed() }
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn show_on_top(hwnd: HWND) -> bool {
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        ) != 0
    }
}

/// The caller owns the state until the associated HWND has been destroyed.
unsafe fn window_state<T>(hwnd: HWND, message: u32, lparam: LPARAM) -> *const T {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize) };
    }
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const T }
}

pub(crate) fn error_message(owner: HWND, message: &str) {
    let message = wide(message);
    unsafe { MessageBoxW(owner, message.as_ptr(), TITLE, MB_OK | MB_ICONERROR) };
}
