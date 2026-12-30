use std::ffi::{c_int, c_void};

const FIELDS_BEFORE_0_3_50: usize = 40;

type GetTimeN = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> c_int;
type GetTime = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;

#[unsafe(no_mangle)]
unsafe extern "C" fn pw_stream_get_time_n(stream: *mut c_void, time: *mut c_void, size: usize) -> c_int {
    unsafe {
        let new = libc::dlsym(libc::RTLD_NEXT, c"pw_stream_get_time_n".as_ptr());
        if !new.is_null() {
            return std::mem::transmute::<*mut c_void, GetTimeN>(new)(stream, time, size);
        }
        let old = libc::dlsym(libc::RTLD_NEXT, c"pw_stream_get_time".as_ptr());
        if old.is_null() || size < FIELDS_BEFORE_0_3_50 {
            return -libc::ENOTSUP;
        }
        std::ptr::write_bytes(time.cast::<u8>(), 0, size);
        std::mem::transmute::<*mut c_void, GetTime>(old)(stream, time)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_real_function_is_used_when_the_library_has_it() {
        let ours = super::pw_stream_get_time_n as *const () as usize;
        let next = unsafe { libc::dlsym(libc::RTLD_NEXT, c"pw_stream_get_time_n".as_ptr()) } as usize;
        assert_ne!(ours, next);
    }
}
