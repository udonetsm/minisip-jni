//! Minimal dependency-free JNI binding.
//!
//! Responsibility: talk to a JVM (HotSpot or Android ART) through the
//! function tables of `jni.h`. The crate knows nothing about SIP or any
//! other protocol and keeps no `static` state: every value that must live
//! longer than one call ([`Vm`], [`GlobalRef`]) is owned by the caller.
//!
//! Spec: JNI Specification chapter 4 (functions) and chapter 5 (invocation).
//! There is no RFC for JNI, so comments cite those chapters instead.
//!
//! Error model: a pending Java exception is never left behind. Every call
//! that can throw checks `ExceptionCheck`, clears the exception and reports
//! `None`; calling JNI with an exception pending is undefined (chapter 2,
//! "Exceptions").

pub mod raw;

use core::ffi::{c_char, c_void};
use std::ffi::CString;

use raw::{env_slot as es, slot, vm_slot, JMethodId, JObject, JValue, RawEnv, RawVm};

pub use raw::{JNI_OK, JNI_VERSION_1_6};

// ------------------------------------------------------------------- Vm

/// `JavaVM*`. Valid for the lifetime of the process and usable from every
/// thread (JNI Specification chapter 5), so it may be copied into a handle
/// instead of a `static`.
#[derive(Clone, Copy)]
pub struct Vm(*mut RawVm);

unsafe impl Send for Vm {}
unsafe impl Sync for Vm {}

impl Vm {
    /// # Safety
    /// `p` must be a live `JavaVM*`.
    pub unsafe fn from_raw(p: *mut RawVm) -> Vm {
        Vm(p)
    }

    /// `JNIEnv` of the calling thread, `None` when the thread is not
    /// attached. A thread that Java entered through a `native` method is
    /// always attached, so this never needs `AttachCurrentThread` and the
    /// crate never has to detach (chapter 5, `GetEnv`).
    pub fn env(&self) -> Option<Env> {
        type F = unsafe extern "system" fn(*mut RawVm, *mut *mut c_void, i32) -> i32;
        let mut out: *mut c_void = core::ptr::null_mut();
        unsafe {
            let f: F = slot((*self.0).table, vm_slot::GET_ENV);
            if f(self.0, &mut out, JNI_VERSION_1_6) != JNI_OK || out.is_null() {
                return None;
            }
            Some(Env(out as *mut RawEnv))
        }
    }
}

// ------------------------------------------------------------------ Env

/// `JNIEnv*` of one thread. Raw pointer inside, so it is `!Send`: an env
/// must never leave the thread it was obtained on (chapter 4, "Interface
/// Function Table").
#[derive(Clone, Copy)]
pub struct Env(*mut RawEnv);

impl Env {
    /// # Safety
    /// `p` must be the `JNIEnv*` the JVM passed to the current native method.
    pub unsafe fn from_raw(p: *mut RawEnv) -> Env {
        Env(p)
    }

    fn table(&self) -> *const *const c_void {
        unsafe { (*self.0).table }
    }

    /// `GetJavaVM`: lets a handle remember the VM instead of a global.
    pub fn vm(&self) -> Option<Vm> {
        type F = unsafe extern "system" fn(*mut RawEnv, *mut *mut RawVm) -> i32;
        let mut out: *mut RawVm = core::ptr::null_mut();
        unsafe {
            let f: F = slot(self.table(), es::GET_JAVA_VM);
            if f(self.0, &mut out) != JNI_OK || out.is_null() {
                return None;
            }
            Some(Vm(out))
        }
    }

    /// `ExceptionCheck` + `ExceptionClear`; true when something was thrown.
    fn swallow(&self) -> bool {
        type C = unsafe extern "system" fn(*mut RawEnv) -> u8;
        type X = unsafe extern "system" fn(*mut RawEnv);
        unsafe {
            let check: C = slot(self.table(), es::EXCEPTION_CHECK);
            if check(self.0) == 0 {
                return false;
            }
            let clear: X = slot(self.table(), es::EXCEPTION_CLEAR);
            clear(self.0);
            true
        }
    }

    /// Wraps a fresh local reference; null becomes `None` (and a thrown
    /// exception, e.g. `OutOfMemoryError`, is cleared).
    fn local(&self, obj: JObject) -> Option<Local> {
        if self.swallow() || obj.is_null() {
            if !obj.is_null() {
                drop(Local { env: *self, obj });
            }
            return None;
        }
        Some(Local { env: *self, obj })
    }

    /// `FindClass`; `name` uses slashes, e.g. `"java/security/SecureRandom"`.
    pub fn find_class(&self, name: &str) -> Option<Local> {
        type F = unsafe extern "system" fn(*mut RawEnv, *const c_char) -> JObject;
        let c = CString::new(name).ok()?;
        unsafe {
            let f: F = slot(self.table(), es::FIND_CLASS);
            self.local(f(self.0, c.as_ptr()))
        }
    }

    /// `GetObjectClass`.
    pub fn object_class(&self, obj: JObject) -> Option<Local> {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject) -> JObject;
        unsafe {
            let f: F = slot(self.table(), es::GET_OBJECT_CLASS);
            self.local(f(self.0, obj))
        }
    }

    /// `GetMethodID`; `sig` is a JVM descriptor such as `"([BLjava/lang/String;I)V"`.
    /// The id stays valid while the class is loaded, which a [`GlobalRef`] to
    /// an instance guarantees.
    pub fn method_id(&self, class: JObject, name: &str, sig: &str) -> Option<JMethodId> {
        type F = unsafe extern "system" fn(
            *mut RawEnv,
            JObject,
            *const c_char,
            *const c_char,
        ) -> JMethodId;
        let (n, s) = (CString::new(name).ok()?, CString::new(sig).ok()?);
        unsafe {
            let f: F = slot(self.table(), es::GET_METHOD_ID);
            let id = f(self.0, class, n.as_ptr(), s.as_ptr());
            if self.swallow() || id.is_null() {
                return None;
            }
            Some(id)
        }
    }

    /// `NewGlobalRef`: the only reference kind that survives the native
    /// call and may be used from other threads (chapter 4, "References").
    pub fn new_global(&self, obj: JObject) -> Option<GlobalRef> {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject) -> JObject;
        let vm = self.vm()?;
        unsafe {
            let f: F = slot(self.table(), es::NEW_GLOBAL_REF);
            let g = f(self.0, obj);
            if g.is_null() {
                self.swallow();
                return None;
            }
            Some(GlobalRef { vm, obj: g })
        }
    }

    // ----------------------------------------------------------- strings

    /// `NewString` from UTF-8. Java strings are UTF-16, so the text is
    /// transcoded here; this avoids `NewStringUTF`, which expects *modified*
    /// UTF-8 and mishandles characters outside the BMP (chapter 3,
    /// "Modified UTF-8 Strings").
    pub fn new_string(&self, s: &str) -> Option<Local> {
        type F = unsafe extern "system" fn(*mut RawEnv, *const u16, i32) -> JObject;
        let u: Vec<u16> = s.encode_utf16().collect();
        let len = i32::try_from(u.len()).ok()?;
        unsafe {
            let f: F = slot(self.table(), es::NEW_STRING);
            self.local(f(self.0, u.as_ptr(), len))
        }
    }

    /// `GetStringChars` -> UTF-8. Unpaired surrogates become U+FFFD.
    pub fn string(&self, s: JObject) -> Option<String> {
        type L = unsafe extern "system" fn(*mut RawEnv, JObject) -> i32;
        type G = unsafe extern "system" fn(*mut RawEnv, JObject, *mut u8) -> *const u16;
        type R = unsafe extern "system" fn(*mut RawEnv, JObject, *const u16);
        if s.is_null() {
            return None;
        }
        unsafe {
            let len: L = slot(self.table(), es::GET_STRING_LENGTH);
            let get: G = slot(self.table(), es::GET_STRING_CHARS);
            let rel: R = slot(self.table(), es::RELEASE_STRING_CHARS);
            let n = usize::try_from(len(self.0, s)).ok()?;
            let p = get(self.0, s, core::ptr::null_mut());
            if p.is_null() {
                self.swallow();
                return None;
            }
            let out = String::from_utf16_lossy(core::slice::from_raw_parts(p, n));
            rel(self.0, s, p);
            Some(out)
        }
    }

    // ------------------------------------------------------- byte arrays

    /// `NewByteArray` + `SetByteArrayRegion`.
    pub fn new_bytes(&self, data: &[u8]) -> Option<Local> {
        type N = unsafe extern "system" fn(*mut RawEnv, i32) -> JObject;
        type S = unsafe extern "system" fn(*mut RawEnv, JObject, i32, i32, *const i8);
        let len = i32::try_from(data.len()).ok()?;
        unsafe {
            let new: N = slot(self.table(), es::NEW_BYTE_ARRAY);
            let set: S = slot(self.table(), es::SET_BYTE_ARRAY_REGION);
            let arr = self.local(new(self.0, len))?;
            set(self.0, arr.obj, 0, len, data.as_ptr() as *const i8);
            if self.swallow() {
                return None;
            }
            Some(arr)
        }
    }

    /// `GetArrayLength` + `GetByteArrayRegion`: copies, never pins, so the
    /// array may be garbage collected right after.
    pub fn bytes(&self, arr: JObject) -> Option<Vec<u8>> {
        type L = unsafe extern "system" fn(*mut RawEnv, JObject) -> i32;
        type G = unsafe extern "system" fn(*mut RawEnv, JObject, i32, i32, *mut i8);
        if arr.is_null() {
            return None;
        }
        unsafe {
            let len: L = slot(self.table(), es::GET_ARRAY_LENGTH);
            let get: G = slot(self.table(), es::GET_BYTE_ARRAY_REGION);
            let n = len(self.0, arr);
            let mut v = vec![0u8; usize::try_from(n).ok()?];
            get(self.0, arr, 0, n, v.as_mut_ptr() as *mut i8);
            if self.swallow() {
                return None;
            }
            Some(v)
        }
    }

    // ------------------------------------------------------------ calls

    /// `CallVoidMethodA`. `false` when the Java method threw.
    pub fn call_void(&self, obj: JObject, id: JMethodId, args: &[JValue]) -> bool {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject, JMethodId, *const JValue);
        unsafe {
            let f: F = slot(self.table(), es::CALL_VOID_METHOD_A);
            f(self.0, obj, id, args.as_ptr());
        }
        !self.swallow()
    }

    /// `CallIntMethodA`.
    pub fn call_int(&self, obj: JObject, id: JMethodId, args: &[JValue]) -> Option<i32> {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject, JMethodId, *const JValue) -> i32;
        unsafe {
            let f: F = slot(self.table(), es::CALL_INT_METHOD_A);
            let r = f(self.0, obj, id, args.as_ptr());
            if self.swallow() {
                None
            } else {
                Some(r)
            }
        }
    }

    /// `CallLongMethodA`.
    pub fn call_long(&self, obj: JObject, id: JMethodId, args: &[JValue]) -> Option<i64> {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject, JMethodId, *const JValue) -> i64;
        unsafe {
            let f: F = slot(self.table(), es::CALL_LONG_METHOD_A);
            let r = f(self.0, obj, id, args.as_ptr());
            if self.swallow() {
                None
            } else {
                Some(r)
            }
        }
    }

    /// `CallBooleanMethodA`.
    pub fn call_bool(&self, obj: JObject, id: JMethodId, args: &[JValue]) -> Option<bool> {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject, JMethodId, *const JValue) -> u8;
        unsafe {
            let f: F = slot(self.table(), es::CALL_BOOLEAN_METHOD_A);
            let r = f(self.0, obj, id, args.as_ptr());
            if self.swallow() {
                None
            } else {
                Some(r != 0)
            }
        }
    }

    /// `CallObjectMethodA`; `None` for a `null` result or an exception.
    pub fn call_object(&self, obj: JObject, id: JMethodId, args: &[JValue]) -> Option<Local> {
        type F =
            unsafe extern "system" fn(*mut RawEnv, JObject, JMethodId, *const JValue) -> JObject;
        unsafe {
            let f: F = slot(self.table(), es::CALL_OBJECT_METHOD_A);
            self.local(f(self.0, obj, id, args.as_ptr()))
        }
    }
}

// ---------------------------------------------------------------- Local

/// Local reference, deleted on drop. Local references are capped (16 by
/// default, chapter 4 "Local and Global References") and live until the
/// native method returns, so callbacks that run in a loop must not leak them.
pub struct Local {
    env: Env,
    obj: JObject,
}

impl Local {
    pub fn obj(&self) -> JObject {
        self.obj
    }

    /// Hands the reference over without deleting it, e.g. to return a
    /// `jstring` from a native method: the JVM then owns the local reference
    /// and frees it when the native frame returns (chapter 4, "Local and
    /// Global References").
    pub fn into_raw(self) -> JObject {
        let o = self.obj;
        core::mem::forget(self);
        o
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject);
        unsafe {
            let f: F = slot(self.env.table(), es::DELETE_LOCAL_REF);
            f(self.env.0, self.obj);
        }
    }
}

// ------------------------------------------------------------ GlobalRef

/// Global reference, deleted on drop. It keeps the Java object (and thus
/// its class and every `jmethodID`) alive and is valid on any thread.
pub struct GlobalRef {
    vm: Vm,
    obj: JObject,
}

unsafe impl Send for GlobalRef {}
unsafe impl Sync for GlobalRef {}

impl GlobalRef {
    pub fn obj(&self) -> JObject {
        self.obj
    }

    /// `Env` of the current thread, see [`Vm::env`].
    pub fn env(&self) -> Option<Env> {
        self.vm.env()
    }
}

impl Drop for GlobalRef {
    fn drop(&mut self) {
        type F = unsafe extern "system" fn(*mut RawEnv, JObject);
        // On a thread the VM does not know there is no valid env; leaking one
        // reference is safer than calling JNI without it.
        if let Some(env) = self.vm.env() {
            unsafe {
                let f: F = slot(env.table(), es::DELETE_GLOBAL_REF);
                f(env.0, self.obj);
            }
        }
    }
}
