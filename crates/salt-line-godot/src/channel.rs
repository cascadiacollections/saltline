//! Which channel this build is running as: debug, TestFlight, or store.
//!
//! Shake-to-report defaults on in Debug and TestFlight, and off in a store
//! release, until the player toggles SHAKE TO REPORT. Debug is
//! `OS.is_debug_build()`, read by the adapter. TestFlight is the iOS
//! `sandboxReceipt` name, asked through the Objective-C runtime the same
//! way `perf` reads thermal state: no plugin, no extra permission.

/// Whether this process is an iOS TestFlight (or sandbox) install.
/// Always false off iOS.
pub fn testflight() -> bool {
    #[cfg(target_os = "ios")]
    {
        apple::sandbox_receipt()
    }
    #[cfg(not(target_os = "ios"))]
    {
        false
    }
}

/// Shake-to-report's default before the player chooses: on for debug and
/// TestFlight, off for a store release.
pub fn shake_default_on(debug_build: bool) -> bool {
    debug_build || testflight()
}

#[cfg(target_os = "ios")]
mod apple {
    //! `[[[NSBundle mainBundle] appStoreReceiptURL] lastPathComponent]`
    //! through the Objective-C runtime. TestFlight and sandbox installs
    //! name that file `sandboxReceipt`; the App Store names it `receipt`.

    use std::ffi::{c_char, c_void, CStr};

    type Id = *mut c_void;
    type Sel = *mut c_void;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    #[link(name = "Foundation", kind = "framework")]
    extern "C" {}

    pub fn sandbox_receipt() -> bool {
        // SAFETY: transmute to `+[NSBundle mainBundle]` (id, SEL) -> id.
        let send_id: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: transmute to `-[NSString UTF8String]` (id, SEL) -> const char *.
        let send_cstr: unsafe extern "C" fn(Id, Sel) -> *const c_char =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };

        // SAFETY: NUL-terminated class name; nil if the class is missing.
        let class = unsafe { objc_getClass(c"NSBundle".as_ptr()) };
        if class.is_null() {
            return false;
        }
        // SAFETY: interned selector, never freed.
        let main_bundle = unsafe { sel_registerName(c"mainBundle".as_ptr()) };
        // SAFETY: NSBundle class method with this signature; shared instance.
        let bundle = unsafe { send_id(class, main_bundle) };
        if bundle.is_null() {
            return false;
        }
        // SAFETY: interned selector.
        let receipt_url = unsafe { sel_registerName(c"appStoreReceiptURL".as_ptr()) };
        // SAFETY: NSBundle instance method; NSURL or nil. Autoreleased.
        let url = unsafe { send_id(bundle, receipt_url) };
        if url.is_null() {
            return false;
        }
        // SAFETY: interned selector.
        let last = unsafe { sel_registerName(c"lastPathComponent".as_ptr()) };
        // SAFETY: NSURL instance method; NSString or nil. Autoreleased.
        let name = unsafe { send_id(url, last) };
        if name.is_null() {
            return false;
        }
        // SAFETY: interned selector.
        let utf8 = unsafe { sel_registerName(c"UTF8String".as_ptr()) };
        // SAFETY: NSString instance method; pointer valid until the pool drains.
        let ptr = unsafe { send_cstr(name, utf8) };
        if ptr.is_null() {
            return false;
        }
        // SAFETY: UTF8String returns a NUL-terminated C string owned by the
        // NSString, which is still alive.
        let bytes = unsafe { CStr::from_ptr(ptr) };
        bytes.to_bytes() == b"sandboxReceipt"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_release_defaults_shake_off() {
        // Tests run on the host, which is not TestFlight.
        assert!(!testflight());
        assert!(!shake_default_on(false));
        assert!(shake_default_on(true));
    }
}
