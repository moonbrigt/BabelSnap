//! Small, private Objective-C / Core Foundation ownership and ABI boundary.
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::NonNull,
};

pub(super) type Id = *mut c_void;
pub(super) const NIL: Id = std::ptr::null_mut();
#[cfg(target_arch = "aarch64")]
pub(super) type Bool = bool;
#[cfg(not(target_arch = "aarch64"))]
pub(super) type Bool = i8;
#[cfg(target_arch = "aarch64")]
pub(super) const YES: Bool = true;
#[cfg(not(target_arch = "aarch64"))]
pub(super) const YES: Bool = 1;

#[link(name = "objc")]
unsafe extern "C" {
    pub(in crate::macos) fn objc_msgSend();
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
}
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: Id);
}
pub(super) fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
pub(super) fn sel(name: &CStr) -> Id {
    unsafe { sel_registerName(name.as_ptr()) }
}

// Each call site supplies the SDK method's fixed signature. Aggregate returns on
// Intel use a separate entry point (see Vision). Never call a variadic msgSend.
macro_rules! msg {
    ($receiver:expr, $name:expr $(, $arg:expr => $ty:ty)* ; $ret:ty) => {{
        let send = std::mem::transmute::<unsafe extern "C" fn(), unsafe extern "C" fn(Id, Id, $($ty), *)->$ret>($crate::macos::objc::objc_msgSend);
        send($receiver, $crate::macos::objc::sel($name), $($arg), *)
    }};
}
pub(super) use msg;

pub(super) struct Cf(NonNull<c_void>);
impl Cf {
    /// Takes a +1 reference returned by a Core Foundation Create/Copy function.
    pub(super) unsafe fn take(raw: Id) -> Option<Self> {
        NonNull::new(raw).map(Self)
    }
    pub(super) fn id(&self) -> Id {
        self.0.as_ptr()
    }
}
impl Drop for Cf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.id()) }
    }
}

pub(super) struct Owned(NonNull<c_void>);
impl Owned {
    /// Takes a +1 Objective-C reference (new, retain or successful init).
    pub(super) unsafe fn take(raw: Id) -> Option<Self> {
        NonNull::new(raw).map(Self)
    }
    pub(super) fn id(&self) -> Id {
        self.0.as_ptr()
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { msg!(self.id(), c"release"; ()) }
    }
}
pub(super) struct Pool(Id);
impl Pool {
    pub(super) fn new() -> Self {
        Self(unsafe { msg!(class(c"NSAutoreleasePool"), c"new"; Id) })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { msg!(self.0, c"drain"; ()) }
    }
}

pub(super) unsafe fn data(bytes: &[u8]) -> Id {
    unsafe {
        msg!(class(c"NSData"), c"dataWithBytes:length:", bytes.as_ptr() => *const u8, bytes.len() => usize; Id)
    }
}
pub(super) unsafe fn string(value: &str) -> Id {
    unsafe {
        let alloc = msg!(class(c"NSString"), c"alloc"; Id);
        let text = msg!(alloc, c"initWithBytes:length:encoding:", value.as_ptr() => *const u8, value.len() => usize, 4 => usize; Id);
        msg!(text, c"autorelease"; Id)
    }
}
/// Receiver must be nil or NSString and an autorelease pool must enclose this call.
pub(super) unsafe fn rust_string(value: Id) -> Option<String> {
    unsafe {
        let len = msg!(value, c"lengthOfBytesUsingEncoding:", 4 => usize; usize);
        if len > 1024 * 1024 {
            return None;
        }
        let bytes = msg!(value, c"UTF8String"; *const u8);
        if bytes.is_null() {
            return None;
        }
        std::str::from_utf8(std::slice::from_raw_parts(bytes, len))
            .ok()
            .map(str::to_owned)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Point {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Size {
    pub width: f64,
    pub height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Rect {
    pub origin: Point,
    pub size: Size,
}

// x86_64 returns a four-double CGRect indirectly; arm64 returns it in registers.
pub(super) unsafe fn rect_message(receiver: Id, name: &CStr) -> Rect {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        #[link(name = "objc")]
        unsafe extern "C" {
            fn objc_msgSend_stret(out: *mut Rect, receiver: Id, selector: Id);
        }
        let mut rect = Rect::default();
        objc_msgSend_stret(&mut rect, receiver, sel(name));
        rect
    }
    #[cfg(not(target_arch = "x86_64"))]
    unsafe {
        msg!(receiver, name; Rect)
    }
}
