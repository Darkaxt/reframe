//! Pathweft v1.1.262 native/office/common/pathweft_office.h, Windows x64 ABI 1.
//! Called only in the short-lived worker. Never unload a library with donor threads.
use super::{core, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    ffi::{c_char, c_void, CStr},
    fs::File,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

type Handle = *mut c_void;
type Error = unsafe extern "C" fn() -> *const c_char;
type Info = unsafe extern "C" fn(Handle) -> *const c_char;
type Extract = unsafe extern "C" fn(Handle, u64, usize, usize) -> *const c_char;
type Render = unsafe extern "C" fn(Handle, u32, u32, u32) -> i32;
type FrameFn = unsafe extern "C" fn(Handle) -> *const Frame;
type Close = unsafe extern "C" fn(Handle);
#[repr(C)]
struct Frame {
    width: u32,
    height: u32,
    format: u32,
    length: usize,
    pixels: *const u8,
}
pub(super) enum View {
    Rgba(u16, u16, Vec<u8>),
    Sheet(Vec<u8>),
}
pub(super) struct Document {
    handle: Handle,
    error: Error,
    info: Info,
    extract: Extract,
    render: Render,
    frame: FrameFn,
    close: Close,
}

fn load(id: &str) -> Result<Handle> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("Missing executable folder")?.join("cores");
    let pins: Value = serde_json::from_str(include_str!("../../cores.json")).map_err(|e| e.to_string())?;
    let dll = format!("pathweft_{id}.dll");
    // Deny replacement/writes while hashing and mapping both dependencies.
    let mut guards = Vec::new();
    for name in ["VCRUNTIME140.dll", &dll] {
        let mut file = File::options()
            .read(true)
            .share_mode(1)
            .open(dir.join(name))
            .map_err(|_| format!("Missing or unavailable preview library {name}; restore the portable cores folder"))?;
        let mut digest = Sha256::new();
        std::io::copy(&mut file, &mut digest).map_err(|e| e.to_string())?;
        if pins["files"][name] != format!("{:x}", digest.finalize()) {
            return Err(format!("Unexpected preview library digest: {name}"));
        }
        guards.push(file);
    }
    let path: Vec<_> = dir.join(dll).as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: absolute, terminated path; no workspace or PATH search.
    let module = unsafe {
        LoadLibraryExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(format!("Cannot load {id}: {}", std::io::Error::last_os_error()));
    }
    Ok(module)
}
impl Document {
    pub(super) fn open(ext: &str, data: &[u8]) -> Result<Self> {
        let module = load(core(ext).ok_or("Unsupported preview format")?)?;
        // SAFETY: all signatures correspond to the pinned ABI; missing exports fail before open.
        unsafe {
            macro_rules! symbol {
                ($name:literal,$ty:ty) => {{
                    let ptr = GetProcAddress(module, concat!("pw_office_", $name, "\0").as_ptr())
                        .ok_or("Missing preview export")?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(ptr)
                }};
            }
            if symbol!("abi", unsafe extern "C" fn() -> u32)() != 1 {
                return Err("Unexpected preview ABI".into());
            }
            let error = symbol!("error", Error);
            let open = symbol!(
                "open",
                unsafe extern "C" fn(*const u8, usize, *const u8, usize) -> Handle
            );
            let mut doc = Self {
                handle: std::ptr::null_mut(),
                error,
                info: symbol!("info", Info),
                extract: symbol!("extract", Extract),
                render: symbol!("render", Render),
                frame: symbol!("frame", FrameFn),
                close: symbol!("close", Close),
            };
            doc.handle = open(data.as_ptr(), data.len(), ext.as_ptr(), ext.len());
            if doc.handle.is_null() {
                return Err(doc.failure());
            }
            Ok(doc)
        }
    }
    fn failure(&self) -> String {
        // SAFETY: the error string is thread-local and copied before another call.
        unsafe {
            CStr::from_ptr((self.error)())
                .to_string_lossy()
                .chars()
                .take(512)
                .collect()
        }
    }
    fn json(&self, ptr: *const c_char) -> Result<Value> {
        if ptr.is_null() {
            return Err(self.failure());
        }
        // SAFETY: info/extract own the terminated reply until close/next extraction.
        let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
        if bytes.len() > 1024 * 1024 {
            return Err("Preview metadata exceeds 1 MiB".into());
        }
        serde_json::from_slice(bytes).map_err(|e| e.to_string())
    }
    pub(super) fn info(&self) -> Result<Value> {
        self.json(unsafe { (self.info)(self.handle) })
    }
    pub(super) fn text(&mut self, unit: u64, offset: usize) -> Result<Value> {
        self.json(unsafe { (self.extract)(self.handle, unit, offset, 49152) })
    }
    pub(super) fn view(&mut self, part: u32, page: u32) -> Result<View> {
        // SAFETY: single document owner; copy frame before rendering again or closing.
        unsafe {
            if (self.render)(self.handle, part, page, 1280) != 0 {
                return Err(self.failure());
            }
            let f = (self.frame)(self.handle).as_ref().ok_or("Missing frame")?;
            if f.pixels.is_null() || f.length == 0 || f.length > super::MAX_INPUT {
                return Err("Invalid preview buffer".into());
            }
            let bytes = std::slice::from_raw_parts(f.pixels, f.length);
            match f.format {
                0 if f.width <= 4096 && f.height <= 4096 && f.width as usize * f.height as usize * 4 == bytes.len() => {
                    Ok(View::Rgba(f.width as u16, f.height as u16, bytes.to_vec()))
                }
                1 if bytes.starts_with(b"%PDF-") => Ok(View::Sheet(bytes.to_vec())),
                _ => Err("Unexpected preview dimensions or format".into()),
            }
        }
    }
}
impl Drop for Document {
    fn drop(&mut self) {
        // SAFETY: exclusive handle, including the ABI's null/no-op case.
        unsafe { (self.close)(self.handle) }
    }
}
