//! The Windows open and save dialogs (comdlg32).
//!
//! Each runs on its own thread, owned by the settings window: Windows disables the window
//! while the dialog is open, and the window keeps drawing.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

#[repr(C)]
struct OpenFileNameW {
    struct_size: u32,
    owner: isize,
    instance: isize,
    filter: *const u16,
    custom_filter: *mut u16,
    max_custom_filter: u32,
    filter_index: u32,
    file: *mut u16,
    max_file: u32,
    file_title: *mut u16,
    max_file_title: u32,
    initial_dir: *const u16,
    title: *const u16,
    flags: u32,
    file_offset: u16,
    file_extension: u16,
    default_ext: *const u16,
    custom_data: isize,
    hook: *const c_void,
    template_name: *const u16,
    reserved_ptr: *mut c_void,
    reserved: u32,
    flags_ex: u32,
}

#[link(name = "comdlg32")]
unsafe extern "system" {
    fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    fn GetSaveFileNameW(ofn: *mut OpenFileNameW) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetActiveWindow() -> isize;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *const c_void, coinit: u32) -> i32;
}

const OFN_OVERWRITEPROMPT: u32 = 0x2;
const OFN_HIDEREADONLY: u32 = 0x4;
const OFN_NOCHANGEDIR: u32 = 0x8;
const OFN_PATHMUSTEXIST: u32 = 0x800;
const OFN_FILEMUSTEXIST: u32 = 0x1000;
const OFN_EXPLORER: u32 = 0x80000;
const COINIT_APARTMENTTHREADED: u32 = 0x2;

pub enum Kind {
    /// Pick a PNG or JPEG image.
    OpenImage,
    /// Choose where to save a PNG, suggesting this file name.
    SavePng(String),
}

/// Opens the dialog for the window in front of this thread; the path chosen, or `None` when
/// cancelled, arrives on the receiver.
pub fn show(kind: Kind) -> Receiver<Option<PathBuf>> {
    let owner = unsafe { GetActiveWindow() };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run(&kind, owner));
    });
    rx
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run(kind: &Kind, owner: isize) -> Option<PathBuf> {
    // The Explorer-style dialog uses COM, which wants a single-threaded apartment.
    unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED) };
    // Filter pairs end with an empty string; `wide` adds the last NUL.
    let (filter, title, suggested, ext) = match kind {
        Kind::OpenImage => (
            "Images (*.png, *.jpg)\0*.png;*.jpg;*.jpeg\0All files\0*.*\0",
            "Show an image on the screen",
            String::new(),
            "",
        ),
        Kind::SavePng(name) => ("PNG image (*.png)\0*.png\0", "Save a picture of the dashboard", name.clone(), "png"),
    };
    let (filter, title, ext) = (wide(filter), wide(title), wide(ext));
    let mut file = vec![0u16; 1024];
    for (slot, c) in file.iter_mut().zip(suggested.encode_utf16().take(1000)) {
        *slot = c;
    }
    let mut ofn = OpenFileNameW {
        struct_size: size_of::<OpenFileNameW>() as u32,
        owner,
        instance: 0,
        filter: filter.as_ptr(),
        custom_filter: std::ptr::null_mut(),
        max_custom_filter: 0,
        filter_index: 1,
        file: file.as_mut_ptr(),
        max_file: file.len() as u32,
        file_title: std::ptr::null_mut(),
        max_file_title: 0,
        initial_dir: std::ptr::null(),
        title: title.as_ptr(),
        flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_HIDEREADONLY | OFN_PATHMUSTEXIST,
        file_offset: 0,
        file_extension: 0,
        default_ext: ext.as_ptr(),
        custom_data: 0,
        hook: std::ptr::null(),
        template_name: std::ptr::null(),
        reserved_ptr: std::ptr::null_mut(),
        reserved: 0,
        flags_ex: 0,
    };
    let ok = match kind {
        Kind::OpenImage => {
            ofn.flags |= OFN_FILEMUSTEXIST;
            unsafe { GetOpenFileNameW(&mut ofn) }
        }
        Kind::SavePng(_) => {
            ofn.flags |= OFN_OVERWRITEPROMPT;
            unsafe { GetSaveFileNameW(&mut ofn) }
        }
    };
    if ok == 0 {
        return None;
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(PathBuf::from(String::from_utf16_lossy(&file[..len])))
}

#[cfg(test)]
mod tests {
    #[test]
    fn struct_matches_the_windows_layout() {
        assert_eq!(size_of::<super::OpenFileNameW>(), 152);
    }
}
