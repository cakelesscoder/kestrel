//! Which graphics driver draws this session.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

#[link(name = "wayland-client")]
unsafe extern "C" {
    fn wl_display_connect(name: *const c_char) -> *mut c_void;
    fn wl_display_disconnect(display: *mut c_void);
}

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetPlatformDisplay(platform: c_uint, native: *mut c_void, attribs: *const isize) -> *mut c_void;
    fn eglInitialize(display: *mut c_void, major: *mut c_int, minor: *mut c_int) -> c_uint;
    fn eglQueryString(display: *mut c_void, name: c_int) -> *const c_char;
    fn eglTerminate(display: *mut c_void) -> c_uint;
}

const EGL_PLATFORM_WAYLAND: c_uint = 0x31D8;
const EGL_VENDOR: c_int = 0x3053;

/// The EGL vendor for the compositor's display ("Mesa Project", "NVIDIA"), picked the way GTK
/// and WebKit pick it. None without Wayland or if EGL doesn't start.
fn wayland_egl_vendor() -> Option<String> {
    unsafe {
        let wl = wl_display_connect(std::ptr::null());
        if wl.is_null() {
            return None;
        }
        let mut vendor = None;
        let egl = eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND, wl, std::ptr::null());
        if !egl.is_null() {
            if eglInitialize(egl, std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                let v = eglQueryString(egl, EGL_VENDOR);
                if !v.is_null() {
                    vendor = Some(CStr::from_ptr(v).to_string_lossy().into_owned());
                }
            }
            eglTerminate(egl);
        }
        wl_display_disconnect(wl);
        vendor
    }
}

fn is_nvidia(vendor: Option<&str>) -> bool {
    // Unknown (X11, or EGL wouldn't start) with the driver loaded: assume NVIDIA, the safe side.
    vendor.is_none_or(|v| v.to_ascii_uppercase().contains("NVIDIA"))
}

/// Whether NVIDIA's proprietary driver draws this session. Costs nothing without the driver.
pub fn nvidia_draws_session() -> bool {
    std::path::Path::new("/proc/driver/nvidia/version").exists() && is_nvidia(wayland_egl_vendor().as_deref())
}

#[cfg(test)]
mod tests {
    use super::is_nvidia;

    #[test]
    fn vendors() {
        assert!(is_nvidia(Some("NVIDIA")));
        assert!(!is_nvidia(Some("Mesa Project")));
        assert!(is_nvidia(None));
    }
}
