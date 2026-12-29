use crate::capture::{Pixels, rgb};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::thread;
use std::time::Duration;
use tempfile::{Builder, NamedTempFile};
use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::Controls::Dialogs::*;

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Png,
    Gif,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Gif => "gif",
        }
    }
}

pub(crate) fn choose_path(owner: HWND, format: Format) -> io::Result<Option<PathBuf>> {
    let now = unsafe {
        let mut time = zeroed();
        GetLocalTime(&mut time);
        time
    };
    let name = format!(
        "Region-{:04}{:02}{:02}-{:02}{:02}{:02}.{}",
        now.wYear,
        now.wMonth,
        now.wDay,
        now.wHour,
        now.wMinute,
        now.wSecond,
        format.extension()
    );
    let mut path = vec![0u16; 32_768];
    let name = wide(&name);
    path[..name.len()].copy_from_slice(&name);

    let (title, filter) = match format {
        Format::Png => ("保存 PNG 截图", "PNG 图片 (*.png)\0*.png\0"),
        Format::Gif => ("保存 GIF 录制", "GIF 动图 (*.gif)\0*.gif\0"),
    };
    let title = wide(title);
    let filter = wide(filter);
    let extension = wide(format.extension());
    let mut dialog: OPENFILENAMEW = unsafe { zeroed() };
    dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = owner;
    dialog.lpstrTitle = title.as_ptr();
    dialog.lpstrFilter = filter.as_ptr();
    dialog.nFilterIndex = 1;
    dialog.lpstrFile = path.as_mut_ptr();
    dialog.nMaxFile = path.len() as u32;
    dialog.lpstrDefExt = extension.as_ptr();
    dialog.Flags =
        OFN_EXPLORER | OFN_ENABLESIZING | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT;
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("保存窗口错误 0x{code:x}")))
        };
    }
    let len = path
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(path.len());
    Ok(Some(PathBuf::from(OsString::from_wide(&path[..len]))))
}

fn save_file(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut stage = Builder::new()
        .prefix(".region-capture-")
        .tempfile_in(directory)?;
    write(stage.as_file_mut())?;
    stage.as_file_mut().flush()?;
    stage.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn save_png(path: &Path, pixels: &Pixels) -> io::Result<()> {
    save_file(path, |file| {
        let mut encoder = png::Encoder::new(file, pixels.width as u32, pixels.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer
            .write_image_data(&rgb(&pixels.bgra))
            .map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)
    })
}

pub(crate) fn save_gif(path: &Path, recording: &mut NamedTempFile) -> io::Result<()> {
    let source = recording.as_file_mut();
    source.seek(SeekFrom::Start(0))?;
    save_file(path, |file| io::copy(source, file).map(|_| ()))
}

fn dib(pixels: &Pixels) -> Vec<u8> {
    const HEADER: usize = 40;
    let width = pixels.width as usize;
    let height = pixels.height as usize;
    let row = (width * 3).next_multiple_of(4);
    let mut bytes = vec![0; HEADER + row * height];
    bytes[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
    bytes[4..8].copy_from_slice(&pixels.width.to_le_bytes());
    bytes[8..12].copy_from_slice(&pixels.height.to_le_bytes());
    bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
    bytes[14..16].copy_from_slice(&24u16.to_le_bytes());
    for (source, target) in pixels
        .bgra
        .chunks_exact(width * 4)
        .rev()
        .zip(bytes[HEADER..].chunks_exact_mut(row))
    {
        for (bgra, bgr) in source.chunks_exact(4).zip(target.chunks_exact_mut(3)) {
            bgr.copy_from_slice(&bgra[..3]);
        }
    }
    bytes
}

pub(crate) fn copy_bitmap(owner: HWND, pixels: &Pixels) -> io::Result<()> {
    const CF_DIB: u32 = 8;
    let bytes = dib(pixels);
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if memory.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mapped = GlobalLock(memory);
        if mapped.is_null() {
            let error = io::Error::last_os_error();
            GlobalFree(memory);
            return Err(error);
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast(), bytes.len());
        GlobalUnlock(memory);
        for attempt in 0..6 {
            if OpenClipboard(owner) != 0 {
                let result = if EmptyClipboard() == 0 || SetClipboardData(CF_DIB, memory).is_null()
                {
                    let error = io::Error::last_os_error();
                    GlobalFree(memory);
                    Err(error)
                } else {
                    // A successful SetClipboardData transfers ownership to Windows.
                    Ok(())
                };
                CloseClipboard();
                return result;
            }
            if attempt < 5 {
                thread::sleep(Duration::from_millis(15));
            }
        }
        let error = io::Error::last_os_error();
        GlobalFree(memory);
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_rows_are_bottom_up_and_padded() {
        let image = Pixels {
            width: 1,
            height: 2,
            bgra: vec![1, 2, 3, 255, 4, 5, 6, 255],
        };
        let bytes = dib(&image);
        assert_eq!(&bytes[12..16], &[1, 0, 24, 0]);
        assert_eq!(&bytes[40..], &[4, 5, 6, 0, 1, 2, 3, 0]);
    }
}
