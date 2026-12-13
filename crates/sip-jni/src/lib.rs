//! JNI entry points for `ru.minisip.sip.SipNative`.
//!
//! Responsibility: translate JNI types to the plain interfaces of
//! `sip-core` / `sip-registration` and back. No protocol logic lives here.
//! All state is in the [`handle::Handle`] behind the `long` Java keeps;
//! there is no `static`, no `JNI_OnLoad`, no thread: the Java host calls
//! every function from one thread (the "sip" thread) and passes the
//! monotonic clock `now` in milliseconds with each call.
//!
//! Spec: JNI Specification chapter 2 (native method naming:
//! `Java_<mangled class>_<method>`, no `_` in the used names, so no
//! escaping is needed) and chapter 4. RFC references are in the crates
//! this one wraps.
//!
//! Return convention: commands return `jboolean`, `false` meaning the call
//! was refused (bad handle, bad argument, re-entry, dead handle).

mod bridge;
mod handle;

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::rc::Rc;

use jni_lite::raw::{JObject, RawEnv};
use jni_lite::Env;
use sip_core::ports::Listener;
use sip_core::SipCore;
use sip_registration::{Account, Registration};

use bridge::{JavaListener, JavaMedia, JavaRng, JavaSink, JavaTransport};
use handle::{Handle, Inner, RegTee, Silent};

type Jbool = u8;

fn ms(now: i64) -> Option<u64> {
    u64::try_from(now).ok()
}

fn port(p: i32) -> Option<u16> {
    u16::try_from(p).ok()
}

/// Runs `f` on the handle; `1` when it ran.
fn with(h: i64, f: impl FnOnce(&mut Inner)) -> Jbool {
    // SAFETY: the Java host owns `h` and does not use it after destroy.
    match unsafe { Handle::from_raw(h) } {
        Some(h) => h.run(f).is_some() as Jbool,
        None => 0,
    }
}

fn create(
    env: *mut RawEnv,
    transport: JObject,
    media: JObject,
    rng: JObject,
    sink: JObject,
    listener: JObject,
) -> Option<i64> {
    // SAFETY: `env` is the pointer the JVM passed to this native method.
    let env = unsafe { Env::from_raw(env) };
    let mut core = SipCore::new(
        Box::new(JavaTransport::new(&env, transport)?),
        Box::new(JavaMedia::new(&env, media)?),
        Box::new(JavaRng::new(&env, rng)?),
    );
    if !sink.is_null() {
        core.set_log_sink(Box::new(JavaSink::new(&env, sink)?));
    }
    let next: Box<dyn Listener> = if listener.is_null() {
        Box::new(Silent)
    } else {
        Box::new(JavaListener::new(&env, listener)?)
    };
    let reg = Rc::new(RefCell::new(Registration::new()));
    core.set_listener(Box::new(RegTee {
        reg: reg.clone(),
        next,
    }));
    Some(Handle::new(core, reg).into_raw())
}

/// Returns a handle, or 0 when an object lacks a required method.
#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeCreate(
    env: *mut RawEnv,
    _cls: JObject,
    transport: JObject,
    media: JObject,
    rng: JObject,
    sink: JObject,
    listener: JObject,
) -> i64 {
    catch_unwind(AssertUnwindSafe(|| {
        create(env, transport, media, rng, sink, listener)
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeDestroy(
    _e: *mut RawEnv,
    _c: JObject,
    h: i64,
) -> Jbool {
    // SAFETY: see `with`.
    unsafe { Handle::destroy(h) as Jbool }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeRegister(
    env: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
    host: JObject,
    p: i32,
    user: JObject,
    pass: JObject,
) -> Jbool {
    // SAFETY: see `create`.
    let env = unsafe { Env::from_raw(env) };
    let (Some(now), Some(p)) = (ms(now), port(p)) else {
        return 0;
    };
    let (Some(host), Some(user), Some(pass)) =
        (env.string(host), env.string(user), env.string(pass))
    else {
        return 0;
    };
    with(h, |i| {
        i.connect(
            now,
            Account {
                host,
                port: p,
                user,
                password: pass,
            },
        )
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeUnregister(
    _e: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
) -> Jbool {
    let Some(now) = ms(now) else { return 0 };
    with(h, |i| i.disconnect(now))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeReregister(
    _e: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
    mode: i32,
) -> Jbool {
    let Some(now) = ms(now) else { return 0 };
    if !(0..=2).contains(&mode) {
        return 0;
    }
    with(h, |i| {
        i.reregister(now, mode);
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeCall(
    env: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
    number: JObject,
) -> Jbool {
    // SAFETY: see `create`.
    let env = unsafe { Env::from_raw(env) };
    let (Some(now), Some(n)) = (ms(now), env.string(number)) else {
        return 0;
    };
    with(h, |i| i.core().call(now, &n))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeTransfer(
    env: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
    target: JObject,
) -> Jbool {
    // SAFETY: see `create`.
    let env = unsafe { Env::from_raw(env) };
    let (Some(now), Some(t)) = (ms(now), env.string(target)) else {
        return 0;
    };
    with(h, |i| i.core().transfer(now, &t))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeHangup(
    _e: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
) -> Jbool {
    let Some(now) = ms(now) else { return 0 };
    with(h, |i| i.core().hangup(now))
}

/// One received datagram (RFC 3261 section 18.1.2).
#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativePacket(
    env: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
    data: JObject,
    host: JObject,
    p: i32,
) -> Jbool {
    // SAFETY: see `create`.
    let env = unsafe { Env::from_raw(env) };
    let (Some(now), Some(p)) = (ms(now), port(p)) else {
        return 0;
    };
    let (Some(data), Some(host)) = (env.bytes(data), env.string(host)) else {
        return 0;
    };
    with(h, |i| i.core().on_packet(now, &data, &host, p))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativePoll(
    _e: *mut RawEnv,
    _c: JObject,
    h: i64,
    now: i64,
) -> Jbool {
    let Some(now) = ms(now) else { return 0 };
    with(h, |i| i.core().poll(now))
}

/// Next time `nativePoll` has work, in the caller's clock; `-1` for none or
/// a refused call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeNextDeadline(
    _e: *mut RawEnv,
    _c: JObject,
    h: i64,
) -> i64 {
    let mut out = -1;
    with(h, |i| {
        out = i
            .core()
            .next_deadline()
            .and_then(|d| i64::try_from(d).ok())
            .unwrap_or(-1);
    });
    out
}

/// Registration status line, or `null` for a refused call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_ru_minisip_sip_SipNative_nativeStatus(
    env: *mut RawEnv,
    _c: JObject,
    h: i64,
) -> JObject {
    // SAFETY: see `create`.
    let env = unsafe { Env::from_raw(env) };
    let mut s = None;
    with(h, |i| s = Some(i.status()));
    s.and_then(|s| env.new_string(&s))
        .map_or(ptr::null_mut(), |l| l.into_raw())
}
