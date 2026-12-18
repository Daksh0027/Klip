use anyhow::{Context, Result, ensure};
use image::{ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits, RgbaImage};
use std::{
    io::Cursor,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
};
use windows_future::AsyncStatus;

#[cfg(test)]
mod tests;

pub const MAX_RAW: usize = 40 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 10_000_000;
pub struct Snapshot {
    pub bytes: Vec<u8>,
    pub png: bool,
    pub source: Option<String>,
}

pub struct Prepared {
    pub hash: [u8; 32],
    pub png: Vec<u8>,
    pub thumbnail: Vec<u8>,
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn bmp_file(dib: &[u8]) -> Result<Vec<u8>> {
    ensure!(dib.len() >= 40, "Truncated DIB");
    let header = u32_at(dib, 0) as usize;
    ensure!(
        matches!(header, 40 | 52 | 56 | 108 | 124) && header <= dib.len(),
        "Unsupported DIB header"
    );
    let w = u32_at(dib, 4) as i32;
    let h = u32_at(dib, 8) as i32;
    ensure!(
        w > 0 && h != 0 && u64::from(w as u32) * u64::from(h.unsigned_abs()) <= MAX_PIXELS,
        "DIB too large"
    );
    let bpp = u16::from_le_bytes([dib[14], dib[15]]);
    let compression = u32_at(dib, 16);
    ensure!(
        dib[12..14] == [1, 0] && matches!((bpp, compression), (24, 0) | (32, 0) | (32, 3)),
        "Unsupported DIB pixel format"
    );
    let colors = u32_at(dib, 32);
    ensure!(colors == 0, "Unexpected DIB palette");
    if header == 124 {
        ensure!(
            u32_at(dib, 112) == 0 && u32_at(dib, 116) == 0,
            "Unsupported embedded DIB profile"
        );
    }
    let offset = header
        + if header == 40 && compression == 3 {
            12
        } else {
            0
        };
    let stride = (w as usize * bpp as usize).div_ceil(32) * 4;
    ensure!(
        offset + stride * h.unsigned_abs() as usize <= dib.len(),
        "Truncated DIB pixels"
    );
    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend(b"BM");
    bmp.extend(((14 + dib.len()) as u32).to_le_bytes());
    bmp.extend([0; 4]);
    bmp.extend(((14 + offset) as u32).to_le_bytes());
    bmp.extend(dib);
    Ok(bmp)
}

pub fn decode(bytes: &[u8], png: bool) -> Result<RgbaImage> {
    let bmp;
    let (data, format) = if png {
        (bytes, ImageFormat::Png)
    } else {
        bmp = bmp_file(bytes)?;
        (bmp.as_slice(), ImageFormat::Bmp)
    };
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(10_000);
    limits.max_image_height = Some(10_000);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    ensure!(
        u64::from(w) * u64::from(h) <= MAX_PIXELS,
        "Screenshot too large"
    );
    Ok(image::DynamicImage::from_decoder(decoder)?.into_rgba8())
}

pub fn encode(pixels: &RgbaImage) -> Result<Prepared> {
    let mut hash = blake3::Hasher::new();
    hash.update(&pixels.width().to_le_bytes());
    hash.update(&pixels.height().to_le_bytes());
    hash.update(pixels.as_raw());
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(
        pixels.as_raw(),
        pixels.width(),
        pixels.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    let scale = 24.0 / f64::from(pixels.width().max(pixels.height()));
    let thumb = image::imageops::thumbnail(
        pixels,
        (f64::from(pixels.width()) * scale).round().max(1.0) as u32,
        (f64::from(pixels.height()) * scale).round().max(1.0) as u32,
    );
    let mut padded = RgbaImage::from_pixel(24, 24, image::Rgba([240, 244, 245, 255]));
    let (x, y) = ((24 - thumb.width()) / 2, (24 - thumb.height()) / 2);
    image::imageops::overlay(&mut padded, &thumb, i64::from(x), i64::from(y));
    Ok(Prepared {
        hash: *hash.finalize().as_bytes(),
        png,
        thumbnail: bgra(padded),
    })
}

pub fn bgra(pixels: RgbaImage) -> Vec<u8> {
    let mut bytes = pixels.into_raw();
    for p in bytes.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    bytes
}

pub fn dib(pixels: &RgbaImage) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(40 + pixels.as_raw().len());
    bytes.extend(40u32.to_le_bytes());
    bytes.extend((pixels.width() as i32).to_le_bytes());
    bytes.extend((-(pixels.height() as i32)).to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(32u16.to_le_bytes());
    bytes.extend([0; 24]);
    for p in pixels.pixels() {
        bytes.extend([p[2], p[1], p[0], 0]);
    }
    bytes
}

pub struct Apartment;
impl Apartment {
    pub fn initialize() -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

pub struct Recognizer(OcrEngine);
impl Recognizer {
    pub fn new() -> Result<Self> {
        Ok(Self(
            OcrEngine::TryCreateFromUserProfileLanguages()
                .context("Windows OCR requires an installed recognizer language")?,
        ))
    }
    pub fn text(&self, pixels: RgbaImage) -> Result<String> {
        let longest = OcrEngine::MaxImageDimension()?.min(2048);
        ensure!(longest > 0, "Invalid OCR dimension");
        let pixels = if pixels.width().max(pixels.height()) > longest {
            image::DynamicImage::ImageRgba8(pixels)
                .resize(longest, longest, image::imageops::FilterType::Triangle)
                .into_rgba8()
        } else {
            pixels
        };
        let (width, height) = pixels.dimensions();
        let mut bgra = pixels.into_raw();
        for p in bgra.chunks_exact_mut(4) {
            let a = u16::from(p[3]);
            for channel in &mut p[..3] {
                *channel = ((u16::from(*channel) * a + 255 * (255 - a)) / 255) as u8;
            }
            p.swap(0, 2);
            p[3] = 255;
        }
        let writer = DataWriter::new()?;
        writer.WriteBytes(&bgra)?;
        let buffer = writer.DetachBuffer()?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
        )?;
        let operation = self.0.RecognizeAsync(&bitmap)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while operation.Status()? == AsyncStatus::Started {
            if Instant::now() >= deadline {
                let _ = operation.Cancel();
                anyhow::bail!("OCR timed out");
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(operation
            .GetResults()?
            .Text()?
            .to_string_lossy()
            .replace('\0', ""))
    }
}
