//! Adapters: sip-core ports implemented as calls into Java objects.
//!
//! Every adapter owns a `GlobalRef` to the Java object and the method ids
//! resolved once in `new` (JNI Specification chapter 4, "Accessing Fields
//! and Methods"). A call fetches the `JNIEnv` of the current thread; the
//! sip thread entered Rust through a `native` method, so it is attached.
//! When the env or the Java method fails, the adapter reports the neutral
//! value of its port (no network, no media, empty text) and the exception
//! is already cleared by `jni-lite`.

use jni_lite::raw::{JMethodId, JObject, JValue};
use jni_lite::{Env, GlobalRef};
use sip_core::ports::{Listener, LogSink, MediaPort, Rng, Transport};

/// Event kinds passed to `SipEvents.onEvent(int kind, int code)`.
pub const EV_REGISTER: i32 = 0;
pub const EV_INVITE: i32 = 1;
pub const EV_BYE: i32 = 2;
pub const EV_REMOTE_BYE: i32 = 3;
pub const EV_CANCEL: i32 = 4;
pub const EV_REFER: i32 = 5;
pub const EV_NOTIFY: i32 = 6;

/// Pins `obj` and resolves its methods: `(name, descriptor)` -> ids, in order.
fn bind<const N: usize>(
    env: &Env,
    obj: JObject,
    methods: [(&str, &str); N],
) -> Option<(GlobalRef, [JMethodId; N])> {
    if obj.is_null() {
        return None;
    }
    let class = env.object_class(obj)?;
    let mut ids = [core::ptr::null_mut(); N];
    for (slot, (name, sig)) in ids.iter_mut().zip(methods) {
        *slot = env.method_id(class.obj(), name, sig)?;
    }
    Some((env.new_global(obj)?, ids))
}

// ------------------------------------------------------------- Transport

/// `Transport` over a Java object (`SipTransport`, RFC 3261 section 18).
pub struct JavaTransport {
    r: GlobalRef,
    open: JMethodId,
    local_ip: JMethodId,
    error: JMethodId,
    send: JMethodId,
    close: JMethodId,
}

impl JavaTransport {
    pub fn new(env: &Env, obj: JObject) -> Option<Self> {
        let (r, [open, local_ip, error, send, close]) = bind(
            env,
            obj,
            [
                ("open", "()I"),
                ("localIp", "(Ljava/lang/String;I)Ljava/lang/String;"),
                ("error", "()Ljava/lang/String;"),
                ("send", "([BLjava/lang/String;I)V"),
                ("close", "()V"),
            ],
        )?;
        Some(JavaTransport {
            r,
            open,
            local_ip,
            error,
            send,
            close,
        })
    }
}

impl Transport for JavaTransport {
    fn open(&mut self) -> i32 {
        let call = || self.r.env()?.call_int(self.r.obj(), self.open, &[]);
        call().unwrap_or(-1)
    }

    fn local_ip(&mut self, host: &str, port: u16) -> Option<String> {
        let env = self.r.env()?;
        let h = env.new_string(host)?;
        let args = [JValue::obj(h.obj()), JValue::int(port as i32)];
        let s = env.call_object(self.r.obj(), self.local_ip, &args)?;
        env.string(s.obj())
    }

    fn error(&mut self) -> String {
        let call = || {
            let env = self.r.env()?;
            let s = env.call_object(self.r.obj(), self.error, &[])?;
            env.string(s.obj())
        };
        call().unwrap_or_default()
    }

    fn send(&mut self, data: &[u8], host: &str, port: u16) {
        let call = || {
            let env = self.r.env()?;
            let (d, h) = (env.new_bytes(data)?, env.new_string(host)?);
            let args = [
                JValue::obj(d.obj()),
                JValue::obj(h.obj()),
                JValue::int(port as i32),
            ];
            env.call_void(self.r.obj(), self.send, &args).then_some(())
        };
        let _ = call();
    }

    fn close(&mut self) {
        if let Some(env) = self.r.env() {
            env.call_void(self.r.obj(), self.close, &[]);
        }
    }
}

// ----------------------------------------------------------------- Media

/// `MediaPort` over a Java object shaped like `ru.minisip.media.Media`.
pub struct JavaMedia {
    r: GlobalRef,
    open: JMethodId,
    start: JMethodId,
    stop: JMethodId,
}

impl JavaMedia {
    pub fn new(env: &Env, obj: JObject) -> Option<Self> {
        let (r, [open, start, stop]) = bind(
            env,
            obj,
            [
                ("open", "()I"),
                ("start", "(Ljava/lang/String;II)Z"),
                ("stop", "()V"),
            ],
        )?;
        Some(JavaMedia {
            r,
            open,
            start,
            stop,
        })
    }
}

impl MediaPort for JavaMedia {
    fn open(&mut self) -> i32 {
        let call = || self.r.env()?.call_int(self.r.obj(), self.open, &[]);
        call().unwrap_or(-1)
    }

    fn start(&mut self, ip: &str, port: u16, payload_type: u8) -> bool {
        let call = || {
            let env = self.r.env()?;
            let h = env.new_string(ip)?;
            let args = [
                JValue::obj(h.obj()),
                JValue::int(port as i32),
                JValue::int(payload_type as i32),
            ];
            env.call_bool(self.r.obj(), self.start, &args)
        };
        call().unwrap_or(false)
    }

    fn stop(&mut self) {
        if let Some(env) = self.r.env() {
            env.call_void(self.r.obj(), self.stop, &[]);
        }
    }
}

// ------------------------------------------------------------------- Rng

/// `Rng` over `java.security.SecureRandom.nextLong()`.
pub struct JavaRng {
    r: GlobalRef,
    next: JMethodId,
}

impl JavaRng {
    pub fn new(env: &Env, obj: JObject) -> Option<Self> {
        let (r, [next]) = bind(env, obj, [("nextLong", "()J")])?;
        Some(JavaRng { r, next })
    }
}

impl Rng for JavaRng {
    fn random_u64(&mut self) -> u64 {
        // RFC 3261 section 8.1.1.7 / 19.3 need unpredictable tags and
        // branches. A silent weak fallback would hide a broken entropy
        // source, so a failure panics; the entry point turns the panic into
        // a dead handle (fail closed).
        let v = self
            .r
            .env()
            .and_then(|e| e.call_long(self.r.obj(), self.next, &[]));
        v.expect("Rng.nextLong failed") as u64
    }
}

// --------------------------------------------------------------- LogSink

/// `LogSink` over `ru.minisip.log.LogSink.log(String)`.
pub struct JavaSink {
    r: GlobalRef,
    log: JMethodId,
}

impl JavaSink {
    pub fn new(env: &Env, obj: JObject) -> Option<Self> {
        let (r, [log]) = bind(env, obj, [("log", "(Ljava/lang/String;)V")])?;
        Some(JavaSink { r, log })
    }
}

impl LogSink for JavaSink {
    fn log(&mut self, line: &str) {
        if let Some(env) = self.r.env() {
            if let Some(s) = env.new_string(line) {
                env.call_void(self.r.obj(), self.log, &[JValue::obj(s.obj())]);
            }
        }
    }
}

// -------------------------------------------------------------- Listener

/// `Listener` over `SipEvents.onEvent(int kind, int code)`; one method keeps
/// the Java interface and the lookup cost minimal.
pub struct JavaListener {
    r: GlobalRef,
    on_event: JMethodId,
}

impl JavaListener {
    pub fn new(env: &Env, obj: JObject) -> Option<Self> {
        let (r, [on_event]) = bind(env, obj, [("onEvent", "(II)V")])?;
        Some(JavaListener { r, on_event })
    }

    fn emit(&self, kind: i32, code: i32) {
        if let Some(env) = self.r.env() {
            env.call_void(
                self.r.obj(),
                self.on_event,
                &[JValue::int(kind), JValue::int(code)],
            );
        }
    }
}

impl Listener for JavaListener {
    fn on_register(&mut self, code: i32) {
        self.emit(EV_REGISTER, code)
    }
    fn on_invite(&mut self, code: i32) {
        self.emit(EV_INVITE, code)
    }
    fn on_bye(&mut self, code: i32) {
        self.emit(EV_BYE, code)
    }
    fn on_remote_bye(&mut self, code: i32) {
        self.emit(EV_REMOTE_BYE, code)
    }
    fn on_cancel(&mut self, code: i32) {
        self.emit(EV_CANCEL, code)
    }
    fn on_refer(&mut self, code: i32) {
        self.emit(EV_REFER, code)
    }
    fn on_notify(&mut self, code: i32) {
        self.emit(EV_NOTIFY, code)
    }
}
