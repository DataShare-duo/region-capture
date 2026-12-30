use crate::capture::Rect;
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use std::io::{self, Write};

pub(crate) struct GifWriter<W: Write> {
    encoder: Encoder<W>,
    bounds: Rect,
    previous: Vec<u8>,
    rgba: Vec<u8>,
    pending: Option<(Frame<'static>, u64)>,
}

impl<W: Write> GifWriter<W> {
    pub fn new(writer: W, width: u16, height: u16) -> io::Result<Self> {
        let mut encoder = Encoder::new(writer, width, height, &[]).map_err(io::Error::other)?;
        encoder
            .set_repeat(Repeat::Infinite)
            .map_err(io::Error::other)?;
        Ok(Self {
            encoder,
            bounds: Rect::sized(0, 0, i32::from(width), i32::from(height)),
            previous: Vec::new(),
            rgba: Vec::new(),
            pending: None,
        })
    }

    pub fn sample(&mut self, bgra: &[u8], tick: u64) -> io::Result<()> {
        let first = self.previous.is_empty();
        let changed = if first {
            self.bounds
        } else if let Some(changed) = changed_bounds(&self.previous, bgra, self.bounds) {
            changed
        } else {
            return Ok(());
        };
        self.write_pending(tick)?;

        let stride = self.bounds.width() as usize * 4;
        let columns = changed.left as usize * 4..changed.right as usize * 4;
        let rows = changed.top as usize..changed.bottom as usize;
        self.rgba.clear();
        self.rgba.reserve(changed.width() as usize * rows.len() * 4);
        for y in rows {
            let offset = y * stride;
            for pixel in bgra[offset + columns.start..offset + columns.end].chunks_exact(4) {
                self.rgba
                    .extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
        }
        let mut frame = Frame::from_rgba_speed(
            changed.width() as u16,
            changed.height() as u16,
            &mut self.rgba,
            10,
        );
        frame.left = changed.left as u16;
        frame.top = changed.top as u16;
        frame.dispose = DisposalMethod::Keep;
        if !first {
            make_unchanged_transparent(&mut frame, bgra, &self.previous, stride, changed);
        }

        self.pending = Some((frame, if first { 0 } else { tick }));
        self.previous.clear();
        self.previous.extend_from_slice(bgra);
        Ok(())
    }

    pub fn finish(mut self, end: u64) -> io::Result<W> {
        self.write_pending(end)?;
        self.encoder.into_inner().map_err(io::Error::other)
    }

    fn write_pending(&mut self, end: u64) -> io::Result<()> {
        let Some((mut frame, since)) = self.pending.take() else {
            return Ok(());
        };
        let mut remaining = end.saturating_sub(since).max(1);
        while remaining > 0 {
            frame.delay = remaining.min(u64::from(u16::MAX)) as u16;
            self.encoder.write_frame(&frame).map_err(io::Error::other)?;
            remaining -= u64::from(frame.delay);
        }
        Ok(())
    }
}

fn changed_bounds(previous: &[u8], current: &[u8], bounds: Rect) -> Option<Rect> {
    let stride = bounds.width() as usize * 4;
    let mut changed = Rect {
        left: bounds.right,
        top: bounds.bottom,
        right: 0,
        bottom: 0,
    };
    for (y, (previous, current)) in previous
        .chunks_exact(stride)
        .zip(current.chunks_exact(stride))
        .enumerate()
    {
        if previous == current {
            continue;
        }
        let mut pixels = previous
            .chunks_exact(4)
            .zip(current.chunks_exact(4))
            .enumerate();
        if let Some((first, _)) = pixels.find(|(_, (before, after))| before[..3] != after[..3]) {
            let last = pixels
                .rfind(|(_, (before, after))| before[..3] != after[..3])
                .map_or(first, |(x, _)| x);
            changed.left = changed.left.min(first as i32);
            changed.right = changed.right.max(last as i32 + 1);
            changed.top = changed.top.min(y as i32);
            changed.bottom = y as i32 + 1;
        }
    }
    (changed.bottom > 0).then_some(changed)
}

fn make_unchanged_transparent(
    frame: &mut Frame<'_>,
    current: &[u8],
    previous: &[u8],
    stride: usize,
    changed: Rect,
) {
    let Some(palette) = frame.palette.as_mut().filter(|palette| palette.len() < 768) else {
        return;
    };
    let transparent = (palette.len() / 3) as u8;
    let width = frame.width as usize;
    let mut has_transparency = false;
    for (y, target) in frame.buffer.to_mut().chunks_exact_mut(width).enumerate() {
        let start = (changed.top as usize + y) * stride + changed.left as usize * 4;
        let range = start..start + width * 4;
        for ((before, after), index) in previous[range.clone()]
            .chunks_exact(4)
            .zip(current[range].chunks_exact(4))
            .zip(target)
        {
            if before[..3] == after[..3] {
                *index = transparent;
                has_transparency = true;
            }
        }
    }
    if has_transparency {
        palette.extend_from_slice(&[0, 0, 0]);
        frame.transparent = Some(transparent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn deltas_restore_previous_pixels_and_keep_elapsed_time() {
        let mut pixels = vec![0; 8 * 4 * 4];
        let mut gif = GifWriter::new(Vec::new(), 8, 4).unwrap();
        gif.sample(&pixels, 0).unwrap();
        pixels[(8 + 2) * 4 + 2] = 255;
        pixels[(8 + 5) * 4 + 1] = 255;
        gif.sample(&pixels, 11).unwrap();
        // An alpha-only change in the capture buffer is invisible in the GIF.
        pixels[3] = 255;
        gif.sample(&pixels, 20).unwrap();
        pixels[(8 + 2) * 4 + 2] = 0;
        gif.sample(&pixels, 36).unwrap();
        let bytes = gif.finish(4501).unwrap();

        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut decoder = options.read_info(Cursor::new(bytes)).unwrap();
        let first = decoder.read_next_frame().unwrap().unwrap();
        assert_eq!((first.width, first.height, first.delay), (8, 4, 11));
        let second = decoder.read_next_frame().unwrap().unwrap();
        assert_eq!(
            (
                second.left,
                second.top,
                second.width,
                second.height,
                second.delay
            ),
            (2, 1, 4, 1, 25)
        );
        assert_eq!(second.dispose, DisposalMethod::Keep);
        assert_eq!(&second.buffer[..4], &[255, 0, 0, 255]);
        assert_eq!(second.buffer[7], 0);
        assert_eq!(&second.buffer[12..], &[0, 255, 0, 255]);
        let third = decoder.read_next_frame().unwrap().unwrap();
        assert_eq!(
            (
                third.left,
                third.top,
                third.width,
                third.height,
                third.delay
            ),
            (2, 1, 1, 1, 4465)
        );
        assert_eq!(&*third.buffer, &[0, 0, 0, 255]);
        assert!(decoder.read_next_frame().unwrap().is_none());
    }
}
