use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

pub(super) enum SdBus {}
pub(super) enum SdBusMessage {}
pub(super) enum SdBusSlot {}
pub(super) enum SdJournal {}

#[repr(C)]
#[derive(Default)]
pub(super) struct SdBusError {
    pub name: *const c_char,
    message: *const c_char,
    needs_free: c_int,
}

type Handler = unsafe extern "C" fn(*mut SdBusMessage, *mut c_void, *mut SdBusError) -> c_int;

macro_rules! libsystemd_api {
    ($($name:ident: $typ:ty,)*) => {
        pub(super) struct Api {
            $(pub $name: $typ,)*
        }

        impl Api {
            fn load() -> Option<Self> {
                // Keep the library mapped while function pointers are available to the process.
                // The second path is the system profile location used on NixOS.
                let handle = unsafe {
                    let h = libc::dlopen(c"libsystemd.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                    if h.is_null() {
                        libc::dlopen(
                            c"/run/current-system/sw/lib/libsystemd.so.0".as_ptr(),
                            libc::RTLD_NOW | libc::RTLD_LOCAL,
                        )
                    } else {
                        h
                    }
                };
                if handle.is_null() {
                    return None;
                }
                let api = Self {
                    $($name: {
                        let ptr = unsafe {
                            libc::dlsym(handle, concat!(stringify!($name), "\0").as_ptr().cast())
                        };
                        if ptr.is_null() {
                            unsafe { libc::dlclose(handle) };
                            return None;
                        }
                        // Each declaration below uses the signature in libsystemd's public headers.
                        unsafe { std::mem::transmute::<*mut c_void, $typ>(ptr) }
                    },)*
                };
                Some(api)
            }
        }
    };
}

libsystemd_api! {
    sd_bus_new: unsafe extern "C" fn(*mut *mut SdBus) -> c_int,
    sd_bus_close_unref: unsafe extern "C" fn(*mut SdBus) -> *mut SdBus,
    sd_bus_set_address: unsafe extern "C" fn(*mut SdBus, *const c_char) -> c_int,
    sd_bus_set_bus_client: unsafe extern "C" fn(*mut SdBus, c_int) -> c_int,
    sd_bus_set_allow_interactive_authorization: unsafe extern "C" fn(*mut SdBus, c_int) -> c_int,
    sd_bus_set_method_call_timeout: unsafe extern "C" fn(*mut SdBus, u64) -> c_int,
    sd_bus_start: unsafe extern "C" fn(*mut SdBus) -> c_int,
    sd_bus_call_method: unsafe extern "C" fn(*mut SdBus, *const c_char, *const c_char, *const c_char, *const c_char, *mut SdBusError, *mut *mut SdBusMessage, *const c_char, ...) -> c_int,
    sd_bus_error_free: unsafe extern "C" fn(*mut SdBusError),
    sd_bus_message_unref: unsafe extern "C" fn(*mut SdBusMessage) -> *mut SdBusMessage,
    sd_bus_message_get_sender: unsafe extern "C" fn(*mut SdBusMessage) -> *const c_char,
    sd_bus_message_skip: unsafe extern "C" fn(*mut SdBusMessage, *const c_char) -> c_int,
    sd_bus_message_read: unsafe extern "C" fn(*mut SdBusMessage, *const c_char, ...) -> c_int,
    sd_bus_message_enter_container: unsafe extern "C" fn(*mut SdBusMessage, c_char, *const c_char) -> c_int,
    sd_bus_message_exit_container: unsafe extern "C" fn(*mut SdBusMessage) -> c_int,
    sd_bus_add_match: unsafe extern "C" fn(*mut SdBus, *mut *mut SdBusSlot, *const c_char, Option<Handler>, *mut c_void) -> c_int,
    sd_bus_slot_unref: unsafe extern "C" fn(*mut SdBusSlot) -> *mut SdBusSlot,
    sd_bus_process: unsafe extern "C" fn(*mut SdBus, *mut *mut SdBusMessage) -> c_int,
    sd_bus_wait: unsafe extern "C" fn(*mut SdBus, u64) -> c_int,
    sd_journal_open: unsafe extern "C" fn(*mut *mut SdJournal, c_int) -> c_int,
    sd_journal_close: unsafe extern "C" fn(*mut SdJournal),
    sd_journal_has_runtime_files: unsafe extern "C" fn(*mut SdJournal) -> c_int,
    sd_journal_has_persistent_files: unsafe extern "C" fn(*mut SdJournal) -> c_int,
    sd_journal_set_data_threshold: unsafe extern "C" fn(*mut SdJournal, usize) -> c_int,
    sd_journal_add_match: unsafe extern "C" fn(*mut SdJournal, *const c_void, usize) -> c_int,
    sd_journal_add_disjunction: unsafe extern "C" fn(*mut SdJournal) -> c_int,
    sd_journal_seek_tail: unsafe extern "C" fn(*mut SdJournal) -> c_int,
    sd_journal_seek_cursor: unsafe extern "C" fn(*mut SdJournal, *const c_char) -> c_int,
    sd_journal_test_cursor: unsafe extern "C" fn(*mut SdJournal, *const c_char) -> c_int,
    sd_journal_next: unsafe extern "C" fn(*mut SdJournal) -> c_int,
    sd_journal_previous: unsafe extern "C" fn(*mut SdJournal) -> c_int,
    sd_journal_get_cursor: unsafe extern "C" fn(*mut SdJournal, *mut *mut c_char) -> c_int,
    sd_journal_get_realtime_usec: unsafe extern "C" fn(*mut SdJournal, *mut u64) -> c_int,
    sd_journal_get_data: unsafe extern "C" fn(*mut SdJournal, *const c_char, *mut *const c_void, *mut usize) -> c_int,
}

pub(super) fn api() -> super::Result<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref().ok_or("unsupported")
}
