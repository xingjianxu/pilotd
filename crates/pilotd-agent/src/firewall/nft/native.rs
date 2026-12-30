// libnftables public C API, https://man.archlinux.org/man/libnftables.3.en
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::ptr::NonNull;

use super::Reply;
use serde_json::Value;

enum Context {}

const OUTPUT_FLAGS: c_uint = (1 << 3) | (1 << 4); // HANDLE, JSON
const INPUT_NO_DNS: c_uint = 1;

macro_rules! bindings {
    ($($name:ident: $signature:ty,)*) => {
        pub(super) struct Api {
            // Keep the library mapped until the worker exits.
            _handle: Library,
            $($name: $signature,)*
        }

        impl Api {
            pub(super) fn load() -> Option<Self> {
                // The second path is the system profile location used on NixOS.
                let handle = [c"libnftables.so.1", c"/run/current-system/sw/lib/libnftables.so.1"]
                    .into_iter()
                    .find_map(|name| unsafe {
                        NonNull::new(libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL))
                    })
                    .map(Library)?;
                $(
                    // SAFETY: these signatures match the public C header.
                    let $name = unsafe {
                        let p = libc::dlsym(
                            handle.0.as_ptr(),
                            concat!(stringify!($name), "\0").as_ptr().cast(),
                        );
                        std::mem::transmute::<*mut c_void, Option<$signature>>(p)?
                    };
                )*
                Some(Self { _handle: handle, $($name,)* })
            }
        }
    };
}

struct Library(NonNull<c_void>);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe { libc::dlclose(self.0.as_ptr()) };
    }
}

bindings! {
    nft_ctx_new: unsafe extern "C" fn(c_uint) -> *mut Context,
    nft_ctx_free: unsafe extern "C" fn(*mut Context),
    nft_ctx_output_set_flags: unsafe extern "C" fn(*mut Context, c_uint),
    nft_ctx_input_set_flags: unsafe extern "C" fn(*mut Context, c_uint) -> c_uint,
    nft_ctx_set_dry_run: unsafe extern "C" fn(*mut Context, bool),
    nft_ctx_clear_include_paths: unsafe extern "C" fn(*mut Context),
    nft_ctx_buffer_output: unsafe extern "C" fn(*mut Context) -> c_int,
    nft_ctx_buffer_error: unsafe extern "C" fn(*mut Context) -> c_int,
    nft_ctx_get_output_buffer: unsafe extern "C" fn(*mut Context) -> *const c_char,
    nft_ctx_get_error_buffer: unsafe extern "C" fn(*mut Context) -> *const c_char,
    nft_run_cmd_from_buffer: unsafe extern "C" fn(*mut Context, *const c_char) -> c_int,
}

struct ContextGuard<'a>(&'a Api, NonNull<Context>);
impl Drop for ContextGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.nft_ctx_free)(self.1.as_ptr()) };
    }
}

impl Api {
    pub(super) fn run(&self, input: &str, dry_run: bool, output_limit: usize) -> Reply {
        let input = CString::new(input).map_err(|_| "failed")?;
        // Each operation starts with a fresh cache. libnftables uses process-wide
        // globals, so the worker serves only one operation at a time.
        unsafe {
            let context = ContextGuard(self, NonNull::new((self.nft_ctx_new)(0)).ok_or("failed")?);
            let ptr = context.1.as_ptr();
            (self.nft_ctx_output_set_flags)(ptr, OUTPUT_FLAGS);
            (self.nft_ctx_input_set_flags)(ptr, INPUT_NO_DNS);
            (self.nft_ctx_set_dry_run)(ptr, dry_run);
            (self.nft_ctx_clear_include_paths)(ptr);
            if (self.nft_ctx_buffer_output)(ptr) != 0 || (self.nft_ctx_buffer_error)(ptr) != 0 {
                return Err("failed");
            }
            if (self.nft_run_cmd_from_buffer)(ptr, input.as_ptr()) != 0 {
                let error = (self.nft_ctx_get_error_buffer)(ptr);
                if !error.is_null() {
                    return Err(error_code(CStr::from_ptr(error).to_bytes()));
                }
                return Err("failed");
            }
            let output = (self.nft_ctx_get_output_buffer)(ptr);
            let output = if output.is_null() {
                &[]
            } else {
                CStr::from_ptr(output).to_bytes()
            };
            if output.len() > output_limit {
                return Err("too_large");
            }
            if output.is_empty() {
                return Ok(Value::Null);
            }
            serde_json::from_slice(output).map_err(|_| "unsupported")
        }
    }
}

fn error_code(bytes: &[u8]) -> &'static str {
    // The worker sets LC_ALL=C. Never return library diagnostics because they
    // may contain portions of the ruleset or the submitted configuration.
    let message = String::from_utf8_lossy(bytes);
    if message.contains("Operation not permitted") || message.contains("Permission denied") {
        "permission_denied"
    } else if message.contains("No such file or directory") {
        "not_found"
    } else if message.contains("Operation not supported")
        || message.contains("Protocol not supported")
    {
        "unsupported"
    } else {
        "failed"
    }
}
