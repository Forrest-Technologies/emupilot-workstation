//! PNG conversion through the Windows Imaging Component.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::core::*;

/// Larger pictures are refused; the other side of a connection decides the size.
const MAX_PIXELS: u64 = 64 << 20;

/// Rows of `0xAARRGGBB` pixels with straight alpha.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

fn factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

pub fn encode_png(image: &Image) -> Result<Vec<u8>> {
    let bytes: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
    unsafe {
        let source = factory()?.CreateBitmapFromMemory(
            image.width,
            image.height,
            &GUID_WICPixelFormat32bppBGRA,
            image.width * 4,
            &bytes,
        )?;
        encode(&source.cast()?)
    }
}

fn encode(source: &IWICBitmapSource) -> Result<Vec<u8>> {
    unsafe {
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = factory()?.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or(E_FAIL)?;
        frame.Initialize(None)?;
        frame.WriteSource(source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;

        let mut size = STATSTG::default();
        stream.Stat(&mut size, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut bytes = vec![0u8; size.cbSize as usize];
        let mut read = 0;
        stream.Read(bytes.as_mut_ptr() as *mut _, bytes.len() as u32, Some(&mut read)).ok()?;
        bytes.truncate(read as usize);
        Ok(bytes)
    }
}

pub fn decode(bytes: &[u8]) -> Result<Image> {
    unsafe {
        let stream = SHCreateMemStream(Some(bytes)).ok_or(E_OUTOFMEMORY)?;
        let factory = factory()?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        read(&factory, &decoder.GetFrame(0)?.cast()?)
    }
}

fn read(factory: &IWICImagingFactory, source: &IWICBitmapSource) -> Result<Image> {
    unsafe {
        let (mut width, mut height) = (0, 0);
        source.GetSize(&mut width, &mut height)?;
        if width as u64 * height as u64 > MAX_PIXELS {
            return Err(E_OUTOFMEMORY.into());
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            source,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut bytes = vec![0u8; width as usize * height as usize * 4];
        converter.CopyPixels(std::ptr::null(), width * 4, &mut bytes)?;
        let pixels = bytes.as_chunks().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
        Ok(Image { width, height, pixels })
    }
}

/// `alpha` is for bitmaps with premultiplied transparency, as the shell makes them. In others, such as those
/// on the clipboard, that channel rarely means anything.
pub fn from_bitmap(bitmap: HBITMAP, alpha: bool) -> Result<Image> {
    unsafe {
        let factory = factory()?;
        let channel = if alpha { WICBitmapUsePremultipliedAlpha } else { WICBitmapIgnoreAlpha };
        let source = factory.CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), channel)?;
        read(&factory, &source.cast()?)
    }
}

pub fn from_icon(icon: HICON) -> Result<Image> {
    unsafe {
        let factory = factory()?;
        read(&factory, &factory.CreateBitmapFromHICON(icon)?.cast()?)
    }
}

/// An icon handle the caller destroys.
pub fn to_icon(image: &Image) -> Result<HICON> {
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    unsafe {
        let bytes: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
        let (w, h) = (image.width as i32, image.height as i32);
        let color = CreateBitmap(w, h, 1, 32, Some(bytes.as_ptr() as *const _));
        let mask = CreateBitmap(w, h, 1, 1, None);
        let icon =
            CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmColor: color, hbmMask: mask, ..Default::default() });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let pixels = (0..12u32).map(|i| 0xFF00_0000 | (i * 0x0B_0D11)).collect();
        let image = Image { width: 4, height: 3, pixels };
        let png = encode_png(&image).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(decode(&png).unwrap(), image);
        assert!(decode(b"not an image").is_err());
        let icon = to_icon(&image).unwrap();
        assert_eq!(from_icon(icon).unwrap().width, 4);
    }
}
