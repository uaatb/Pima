//! Compile GPUI 0.3's D3D11 HLSL shaders without the Windows SDK.
//!
//! `gpui_renderer_d3d11` normally calls `fxc.exe` from a Windows SDK install.
//! This little build helper instead calls `D3DCompile` in the system's
//! `d3dcompiler_47.dll`, writing the `.cso` files expected by
//! `GPUI_SHADERS_DIR`. It is only needed when rebuilding this project from
//! source; the generated shaders are checked into `shaders/`.
//!
//! Build & run:
//!   rustc tools/compile_shaders.rs -o compile_shaders.exe
//!   compile_shaders.exe C:\path\to\gpui_renderer_d3d11-0.3.0\src\shaders.hlsl shaders

use std::ffi::{CStr, CString, c_void};
use std::fs;
use std::path::{Path, PathBuf};

#[repr(C)]
struct BlobVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut Blob) -> u32,
    get_buffer_pointer: unsafe extern "system" fn(*mut Blob) -> *const u8,
    get_buffer_size: unsafe extern "system" fn(*mut Blob) -> usize,
}

#[repr(C)]
struct Blob {
    vtbl: *const BlobVtbl,
}

#[repr(C)]
struct ShaderMacro {
    name: *const u8,
    definition: *const u8,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

type D3DCompileFn = unsafe extern "system" fn(
    src_data: *const u8,
    src_data_size: usize,
    source_name: *const u8,
    defines: *const ShaderMacro,
    include: *mut c_void,
    entrypoint: *const u8,
    target: *const u8,
    flags1: u32,
    flags2: u32,
    code: *mut *mut Blob,
    error_msgs: *mut *mut Blob,
) -> i32;

const SHADER_MODULES: [&str; 8] = [
    "quad",
    "opaque_quad",
    "shadow",
    "path_tile",
    "underline",
    "monochrome_sprite",
    "subpixel_sprite",
    "polychrome_sprite",
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: compile_shaders <shaders.hlsl> <output-dir>");
        std::process::exit(2);
    }
    let source_path = PathBuf::from(&args[1]);
    let out_dir = PathBuf::from(&args[2]);
    fs::create_dir_all(&out_dir).expect("create output directory");

    let source = fs::read(&source_path).expect("read shaders.hlsl");
    let dll_name: Vec<u16> = "d3dcompiler_47.dll\0".encode_utf16().collect();
    let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    assert!(!module.is_null(), "d3dcompiler_47.dll is not available");
    let symbol = CString::new("D3DCompile").unwrap();
    let proc = unsafe { GetProcAddress(module, symbol.as_ptr().cast()) };
    assert!(!proc.is_null(), "D3DCompile export not found");
    let compile: D3DCompileFn = unsafe { std::mem::transmute(proc) };

    // D3DCOMPILE_OPTIMIZATION_LEVEL3 keeps the checked-in shaders small.
    let flags: u32 = 1 << 15;
    let source_name = CString::new(source_path.display().to_string()).unwrap();
    let mut compiled = 0usize;

    for module_name in SHADER_MODULES {
        for (entry_suffix, target_suffix) in [("vertex", "vs"), ("fragment", "ps")] {
            let entry = CString::new(format!("{module_name}_{entry_suffix}")).unwrap();
            let target = CString::new(format!("{target_suffix}_4_1")).unwrap();
            let mut code: *mut Blob = std::ptr::null_mut();
            let mut errors: *mut Blob = std::ptr::null_mut();
            let hr = unsafe {
                compile(
                    source.as_ptr(),
                    source.len(),
                    source_name.as_ptr().cast(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    entry.as_ptr().cast(),
                    target.as_ptr().cast(),
                    flags,
                    0,
                    &mut code,
                    &mut errors,
                )
            };
            if hr < 0 || code.is_null() {
                let message = blob_text(errors);
                eprintln!(
                    "failed to compile {} ({}): hr=0x{:08x}\n{}",
                    entry.to_string_lossy(),
                    target.to_string_lossy(),
                    hr as u32,
                    message
                );
                if !errors.is_null() {
                    unsafe { ((*(*errors).vtbl).release)(errors) };
                }
                std::process::exit(1);
            }
            let bytes = blob_bytes(code);
            let name = format!("{module_name}_{target_suffix}.cso");
            write_file(&out_dir.join(name), &bytes);
            compiled += 1;
            unsafe { ((*(*code).vtbl).release)(code) };
            if !errors.is_null() {
                unsafe { ((*(*errors).vtbl).release)(errors) };
            }
        }
    }
    println!("compiled {compiled} shader objects into {}", out_dir.display());
}

fn blob_bytes(blob: *mut Blob) -> Vec<u8> {
    unsafe {
        let size = ((*(*blob).vtbl).get_buffer_size)(blob);
        let data = ((*(*blob).vtbl).get_buffer_pointer)(blob);
        std::slice::from_raw_parts(data, size).to_vec()
    }
}

fn blob_text(blob: *mut Blob) -> String {
    if blob.is_null() {
        return String::new();
    }
    unsafe {
        let size = ((*(*blob).vtbl).get_buffer_size)(blob);
        let data = ((*(*blob).vtbl).get_buffer_pointer)(blob);
        let slice = std::slice::from_raw_parts(data, size);
        CStr::from_bytes_until_nul(slice)
            .map(|s| s.to_string_lossy().trim().to_string())
            .unwrap_or_else(|_| String::from_utf8_lossy(slice).trim().to_string())
    }
}

fn write_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}
