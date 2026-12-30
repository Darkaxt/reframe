//! Windows Imaging Component for PNG, JPEG and GIF, whose codecs are part of Windows (WebP's is not).
//! windows-sys has no COM interfaces, so the few methods used are called by their slot in the Windows SDK's
//! wincodec.h (10.0.26100).
use super::Bitmap;
use crate::files::{active, io_error};
use std::{
    ffi::c_void,
    fs::File,
    io::{Cursor, Seek},
    marker::PhantomData,
    os::windows::io::AsRawHandle,
    ptr::null,
    ptr::null_mut,
    ptr::NonNull,
    sync::atomic::AtomicBool,
};
use windows_sys::core::{GUID, HRESULT};

const FACTORY: GUID = GUID::from_u128(0xcacaf262_9370_4615_a13b_9f5539da4c0a);
const IID_FACTORY: GUID = GUID::from_u128(0xec5ec8a9_c395_4314_9c77_54d7a935ff70);
const MICROSOFT: GUID = GUID::from_u128(0x257a30fd_06b6_462b_aea4_63f70b86e533);
const PNG: GUID = GUID::from_u128(0x1b7cfaf4_713f_473c_bbcd_6137425faeaf);
const JPEG: GUID = GUID::from_u128(0x19e4a5aa_5662_4fc5_a0c0_1758028e1057);
const GIF: GUID = GUID::from_u128(0x1f8a5601_7d4d_4cbd_9c82_1bc8d4eeb9a5);
const BGRA: GUID = GUID::from_u128(0x6fddc324_4e03_4bfe_b185_3d77768dc90f);

const CLSCTX_INPROC_SERVER: u32 = 1;
const COINIT_MULTITHREADED: u32 = 0;
const ENCODER_NO_CACHE: u32 = 2;

type This = *mut c_void;
type Action = unsafe extern "system" fn(This) -> HRESULT;
type Create = unsafe extern "system" fn(This, *mut This) -> HRESULT;
type CreateEncoder = unsafe extern "system" fn(This, *const GUID, *const GUID, *mut This) -> HRESULT;
type OpenHandle = unsafe extern "system" fn(This, usize, *const GUID, u32, *mut This) -> HRESULT;
type ReadGuid = unsafe extern "system" fn(This, *mut GUID) -> HRESULT;
type ReadCount = unsafe extern "system" fn(This, *mut u32) -> HRESULT;
type GetFrame = unsafe extern "system" fn(This, u32, *mut This) -> HRESULT;
type GetSize = unsafe extern "system" fn(This, *mut u32, *mut u32) -> HRESULT;
type Convert = unsafe extern "system" fn(This, This, *const GUID, u32, This, f64, u32) -> HRESULT;
type CopyPixels = unsafe extern "system" fn(This, *const Rect, u32, u32, *mut u8) -> HRESULT;
type UseMemory = unsafe extern "system" fn(This, *mut u8, u32) -> HRESULT;
type UseStream = unsafe extern "system" fn(This, This, u32) -> HRESULT;
type NewFrame = unsafe extern "system" fn(This, *mut This, *mut This) -> HRESULT;
type UseOptions = unsafe extern "system" fn(This, This) -> HRESULT;
type SetSize = unsafe extern "system" fn(This, u32, u32) -> HRESULT;
type WritePixels = unsafe extern "system" fn(This, u32, u32, u32, *const u8) -> HRESULT;

#[repr(C)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *const c_void, model: u32) -> HRESULT;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const GUID,
        outer: This,
        context: u32,
        interface: *const GUID,
        out: *mut This,
    ) -> HRESULT;
}

fn check(result: HRESULT, action: &str) -> Result<(), String> {
    if result < 0 {
        return Err(format!("Image codec could not {action} (0x{:08X})", result as u32));
    }
    Ok(())
}

/// One owned COM reference.
struct Com(NonNull<c_void>);
impl Com {
    fn new(result: HRESULT, object: This, action: &str) -> Result<Self, String> {
        check(result, action)?;
        NonNull::new(object)
            .map(Self)
            .ok_or_else(|| format!("Image codec could not {action}"))
    }
    fn this(&self) -> This {
        self.0.as_ptr()
    }
    /// SAFETY: `slot` must exist in this object's interface and `F` be its exact signature.
    unsafe fn method<F: Copy>(&self, slot: usize) -> F {
        let table = *self.this().cast::<*const *const c_void>();
        std::mem::transmute_copy(&*table.add(slot))
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: IUnknown::Release on the reference this value owns.
        unsafe { self.method::<Action>(2)(self.this()) };
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() }
    }
}

/// Bound to its thread by the raw pointer. Fields drop in order: the factory before the apartment.
pub(super) struct Codec {
    factory: Com,
    _apartment: Apartment,
}

/// First frame, converted to BGRA on demand. Borrows the file, whose handle the decoder keeps using.
pub(super) struct Frame<'a> {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) count: u32,
    pixels: Com,
    _source: PhantomData<(&'a File, &'a Codec)>,
}

impl Codec {
    pub(super) fn new() -> Result<Self, String> {
        // SAFETY: plain activation of a system class; out pointers are live locals.
        unsafe {
            check(CoInitializeEx(null(), COINIT_MULTITHREADED), "start")?;
            let apartment = Apartment;
            let mut factory = null_mut();
            let result = CoCreateInstance(&FACTORY, null_mut(), CLSCTX_INPROC_SERVER, &IID_FACTORY, &mut factory);
            Ok(Self {
                factory: Com::new(result, factory, "start")?,
                _apartment: apartment,
            })
        }
    }

    /// Reads headers only; no pixels are decoded until `Frame::read`.
    pub(super) fn open<'a>(&'a self, mut file: &'a File, mime: &str) -> Result<Frame<'a>, String> {
        let expected = match mime {
            "image/png" => PNG,
            "image/jpeg" => JPEG,
            "image/gif" => GIF,
            _ => return Err(format!("Windows is not used to decode {mime}")),
        };
        file.rewind().map_err(io_error)?;
        // SAFETY: IWICImagingFactory, IWICBitmapDecoder, IWICBitmapSource and IWICFormatConverter slots.
        // The result borrows the file, so its handle outlives the decoder.
        unsafe {
            let factory = &self.factory;
            let mut decoder = null_mut();
            let result = factory.method::<OpenHandle>(5)(
                factory.this(),
                file.as_raw_handle() as usize,
                &MICROSOFT,
                0,
                &mut decoder,
            );
            let decoder = Com::new(result, decoder, "open the image")?;
            let mut container = GUID::from_u128(0);
            check(
                decoder.method::<ReadGuid>(5)(decoder.this(), &mut container),
                "identify the image",
            )?;
            if !same(&container, &expected) {
                return Err(format!("Image content is not {mime}"));
            }
            let mut count = 0;
            check(
                decoder.method::<ReadCount>(12)(decoder.this(), &mut count),
                "count frames",
            )?;
            let mut frame = null_mut();
            let result = decoder.method::<GetFrame>(13)(decoder.this(), 0, &mut frame);
            let frame = Com::new(result, frame, "read the first frame")?;
            let (mut width, mut height) = (0, 0);
            check(
                frame.method::<GetSize>(3)(frame.this(), &mut width, &mut height),
                "read the dimensions",
            )?;
            let mut pixels = null_mut();
            let result = factory.method::<Create>(10)(factory.this(), &mut pixels);
            let pixels = Com::new(result, pixels, "convert colours")?;
            // The converter holds its own reference to the frame, and the frame to the decoder.
            check(
                pixels.method::<Convert>(8)(pixels.this(), frame.this(), &BGRA, 0, null_mut(), 0.0, 0),
                "convert colours",
            )?;
            Ok(Frame {
                width,
                height,
                count,
                pixels,
                _source: PhantomData,
            })
        }
    }

    /// None when the PNG does not fit in `limit` bytes.
    pub(super) fn png(&self, bitmap: &Bitmap, limit: usize, cancel: &AtomicBool) -> Result<Option<Vec<u8>>, String> {
        let size = u32::try_from(limit).map_err(|_| "Image budget is too large")?;
        let mut data = vec![0; limit];
        // SAFETY: the encoder, frame and stream writing into `data` are all released inside.
        let written = unsafe { self.write_png(bitmap, data.as_mut_ptr(), size, cancel)? };
        // The stream has no length of its own; a complete file ends at its IEND chunk.
        let end = written
            .then(|| super::png_end(Cursor::new(&data), limit as u64))
            .flatten();
        Ok(end.map(|end| {
            data.truncate(end as usize);
            data
        }))
    }

    /// SAFETY: `buffer` must be valid for writes of `size` bytes throughout the call.
    unsafe fn write_png(
        &self,
        bitmap: &Bitmap,
        buffer: *mut u8,
        size: u32,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        const ACTION: &str = "prepare a PNG";
        let factory = &self.factory;
        let mut stream = null_mut();
        let result = factory.method::<Create>(14)(factory.this(), &mut stream);
        let stream = Com::new(result, stream, ACTION)?;
        check(stream.method::<UseMemory>(16)(stream.this(), buffer, size), ACTION)?;
        let mut encoder = null_mut();
        let result = factory.method::<CreateEncoder>(8)(factory.this(), &PNG, &MICROSOFT, &mut encoder);
        let encoder = Com::new(result, encoder, ACTION)?;
        // From here a failure means the fixed buffer is full: the caller then tries JPEG.
        if encoder.method::<UseStream>(3)(encoder.this(), stream.this(), ENCODER_NO_CACHE) < 0 {
            return Ok(false);
        }
        let mut frame = null_mut();
        let result = encoder.method::<NewFrame>(10)(encoder.this(), &mut frame, null_mut());
        let frame = Com::new(result, frame, ACTION)?;
        let mut format = BGRA;
        if frame.method::<UseOptions>(3)(frame.this(), null_mut()) < 0
            || frame.method::<SetSize>(4)(frame.this(), bitmap.width, bitmap.height) < 0
            || frame.method::<ReadGuid>(6)(frame.this(), &mut format) < 0
        {
            return Ok(false);
        }
        if !same(&format, &BGRA) {
            return Err("Image codec does not write BGRA PNG".into());
        }
        let stride = bitmap.width as usize * 4;
        for strip in bitmap.data.chunks(stride * 64) {
            active(cancel)?;
            let lines = (strip.len() / stride) as u32;
            let length = strip.len() as u32;
            if frame.method::<WritePixels>(10)(frame.this(), lines, stride as u32, length, strip.as_ptr()) < 0 {
                return Ok(false);
            }
        }
        Ok(frame.method::<Action>(12)(frame.this()) >= 0 && encoder.method::<Action>(11)(encoder.this()) >= 0)
    }
}

impl Frame<'_> {
    pub(super) fn read(&self, y: u32, rows: u32, pixels: &mut [u8]) -> Result<(), String> {
        let stride = self.width as usize * 4;
        let end = y.checked_add(rows).filter(|end| *end <= self.height);
        if end.is_none() || pixels.len() != stride * rows as usize {
            return Err("Invalid image strip".into());
        }
        let area = Rect {
            x: 0,
            y: y as i32,
            width: self.width as i32,
            height: rows as i32,
        };
        // SAFETY: IWICBitmapSource::CopyPixels; the area is inside the frame and `pixels` holds exactly it.
        let result = unsafe {
            self.pixels.method::<CopyPixels>(7)(
                self.pixels.this(),
                &area,
                stride as u32,
                pixels.len() as u32,
                pixels.as_mut_ptr(),
            )
        };
        check(result, "decode the image")
    }
}

fn same(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}
