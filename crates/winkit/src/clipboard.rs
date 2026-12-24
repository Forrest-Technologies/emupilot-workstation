//! Text and pictures on the Windows clipboard.

use std::hash::{DefaultHasher, Hash, Hasher};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::core::*;

use crate::image::{self, Image};

/// Guests and hosts exchange at most this much text.
const MAX_TEXT: usize = 32 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// With `\n` line endings.
    Text(String),
    /// A PNG file.
    Picture(Vec<u8>),
}

impl Content {
    /// Equal for equal contents. Two linked clipboards compare it so that they do not send the same thing
    /// back and forth forever.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        match self {
            Content::Text(text) => (0, text.as_bytes()).hash(&mut hasher),
            Content::Picture(png) => (1, png.as_slice()).hash(&mut hasher),
        }
        hasher.finish()
    }
}

struct Open;

impl Open {
    /// Another program may hold the clipboard for a moment.
    fn new(owner: HWND) -> Result<Self> {
        let mut last = Ok(());
        for _ in 0..10 {
            last = unsafe { OpenClipboard(Some(owner)) };
            if last.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        last.map(|_| Self)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn png_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// Password managers mark what they copy so that it is not shared or recorded.
fn is_private() -> bool {
    let excluded = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    unsafe { IsClipboardFormatAvailable(excluded) }.is_ok()
}

fn bytes_of(format: u32) -> Option<Vec<u8>> {
    unsafe {
        let handle = HGLOBAL(GetClipboardData(format).ok()?.0);
        let data = GlobalLock(handle) as *const u8;
        if data.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(data, GlobalSize(handle)).to_vec();
        let _ = GlobalUnlock(handle);
        Some(bytes)
    }
}

/// `None` when the clipboard holds nothing that can be shared.
pub fn read(owner: HWND) -> Option<Content> {
    if is_private() {
        return None;
    }
    let _open = Open::new(owner).ok()?;
    if let Some(bytes) = bytes_of(CF_UNICODETEXT.0 as u32) {
        let units: Vec<u16> =
            bytes.as_chunks().0.iter().map(|b| u16::from_le_bytes(*b)).take_while(|u| *u != 0).collect();
        let text = String::from_utf16_lossy(&units).replace("\r\n", "\n");
        return (!text.is_empty() && text.len() <= MAX_TEXT).then_some(Content::Text(text));
    }
    if let Some(bytes) = bytes_of(png_format()) {
        return Some(Content::Picture(bytes));
    }
    let bitmap = HBITMAP(unsafe { GetClipboardData(CF_BITMAP.0 as u32) }.ok()?.0);
    image::encode_png(&image::from_bitmap(bitmap, false).ok()?).ok().map(Content::Picture)
}

fn put(format: u32, bytes: &[u8]) -> Result<()> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let data = GlobalLock(memory) as *mut u8;
        if data.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        let _ = GlobalUnlock(memory);
        // The clipboard owns the memory from here on.
        SetClipboardData(format, Some(HANDLE(memory.0)))?;
        Ok(())
    }
}

pub fn write(owner: HWND, content: &Content) -> Result<()> {
    // Decoding happens first, so a damaged picture does not empty the clipboard.
    let picture = match content {
        Content::Picture(png) => Some(image::decode(png)?),
        Content::Text(_) => None,
    };
    let _open = Open::new(owner)?;
    unsafe { EmptyClipboard()? };
    match content {
        Content::Text(text) => {
            let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
            let units: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            put(CF_UNICODETEXT.0 as u32, &units)
        }
        Content::Picture(png) => {
            put(png_format(), png)?;
            put(CF_DIB.0 as u32, &device_independent(&picture.unwrap()))
        }
    }
}

/// The format every program understands: a header followed by rows from the bottom up.
fn device_independent(image: &Image) -> Vec<u8> {
    let header = [40u32, image.width, image.height, 1 | 32 << 16, 0, 0, 0, 0, 0, 0];
    let mut bytes: Vec<u8> = header.iter().flat_map(|v| v.to_le_bytes()).collect();
    for row in image.pixels.chunks_exact(image.width.max(1) as usize).rev() {
        bytes.extend(row.iter().flat_map(|p| p.to_le_bytes()));
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_pictures_with_equal_bytes_differ() {
        let text = Content::Text("abc".into());
        assert_eq!(text.fingerprint(), text.clone().fingerprint());
        assert_ne!(text.fingerprint(), Content::Picture(b"abc".to_vec()).fingerprint());
    }
}
