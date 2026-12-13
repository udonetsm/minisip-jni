//! Raw JNI layout: opaque handles, `jvalue` and function-table slots.
//!
//! Slot numbers are the zero based positions of the members of
//! `struct JNINativeInterface_` / `struct JNIInvokeInterface_` in `jni.h`
//! (JNI Specification, chapter 4 "JNI Functions", chapter 5 "The Invocation
//! API"). The layout is part of the specification, so it is stable across
//! JVM and ART versions.

use core::ffi::c_void;

/// `jobject`, `jclass`, `jstring`, `jbyteArray`: opaque reference.
pub type JObject = *mut c_void;
/// `jmethodID`: opaque, valid while the class stays loaded.
pub type JMethodId = *mut c_void;

pub const JNI_OK: i32 = 0;
pub const JNI_VERSION_1_6: i32 = 0x0001_0006;

/// `JNIEnv`: pointer to the function table (JNI Specification, chapter 4).
#[repr(C)]
pub struct RawEnv {
    pub table: *const *const c_void,
}

/// `JavaVM`: pointer to the invocation table (JNI Specification, chapter 5).
#[repr(C)]
pub struct RawVm {
    pub table: *const *const c_void,
}

/// `jvalue`: one argument slot of the `Call<Type>MethodA` family. The `A`
/// variants take an array, so no C varargs are needed (varargs promotion
/// rules differ per ABI, an array does not).
#[repr(C)]
#[derive(Clone, Copy)]
pub union JValue {
    pub z: u8,
    pub b: i8,
    pub c: u16,
    pub s: i16,
    pub i: i32,
    pub j: i64,
    pub f: f32,
    pub d: f64,
    pub l: JObject,
}

impl JValue {
    // Every constructor zeroes all 8 bytes first, so narrow members leave no
    // garbage in the unused bits.
    pub fn int(v: i32) -> JValue {
        let mut r = JValue { j: 0 };
        r.i = v;
        r
    }
    pub fn long(v: i64) -> JValue {
        JValue { j: v }
    }
    pub fn boolean(v: bool) -> JValue {
        let mut r = JValue { j: 0 };
        r.z = v as u8;
        r
    }
    pub fn obj(v: JObject) -> JValue {
        JValue { l: v }
    }
}

/// `JNINativeInterface_` slots used by this crate.
pub mod env_slot {
    pub const FIND_CLASS: usize = 6;
    pub const EXCEPTION_CLEAR: usize = 17;
    pub const NEW_GLOBAL_REF: usize = 21;
    pub const DELETE_GLOBAL_REF: usize = 22;
    pub const DELETE_LOCAL_REF: usize = 23;
    pub const GET_OBJECT_CLASS: usize = 31;
    pub const GET_METHOD_ID: usize = 33;
    pub const CALL_OBJECT_METHOD_A: usize = 36;
    pub const CALL_BOOLEAN_METHOD_A: usize = 39;
    pub const CALL_INT_METHOD_A: usize = 51;
    pub const CALL_LONG_METHOD_A: usize = 54;
    pub const CALL_VOID_METHOD_A: usize = 63;
    pub const NEW_STRING: usize = 163;
    pub const GET_STRING_LENGTH: usize = 164;
    pub const GET_STRING_CHARS: usize = 165;
    pub const RELEASE_STRING_CHARS: usize = 166;
    pub const GET_ARRAY_LENGTH: usize = 171;
    pub const NEW_BYTE_ARRAY: usize = 176;
    pub const GET_BYTE_ARRAY_REGION: usize = 200;
    pub const SET_BYTE_ARRAY_REGION: usize = 208;
    pub const GET_JAVA_VM: usize = 219;
    pub const EXCEPTION_CHECK: usize = 228;
}

/// `JNIInvokeInterface_` slots used by this crate.
pub mod vm_slot {
    pub const GET_ENV: usize = 6;
}

/// Reads function-table slot `idx` as the function pointer type `F`.
///
/// # Safety
/// `table` must be a valid JNI table, `idx` must be within it, and `F` must be
/// the `extern "system" fn` type the specification gives for that slot.
pub unsafe fn slot<F: Copy>(table: *const *const c_void, idx: usize) -> F {
    const {
        assert!(core::mem::size_of::<F>() == core::mem::size_of::<*const c_void>());
    }
    // SAFETY: the caller guarantees `table`, `idx` and `F`.
    unsafe { table.add(idx).cast::<F>().read() }
}
