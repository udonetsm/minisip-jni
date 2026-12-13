//! The opaque handle behind the `jlong` the Java side holds.
//!
//! The handle owns the whole engine (`SipCore` + `Registration`), so there
//! is no `static` anywhere. The core is not re-entrant (see `sip-core`
//! crate docs), and a Java listener could call a native method while a
//! native call is still running on the same thread. `busy` turns that
//! re-entry into a refused call instead of two live `&mut` to one value.
//! A panic marks the handle `dead`: the state machine may be half updated,
//! so it is never run again, only destroyed.

use std::cell::{Cell, RefCell, UnsafeCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use sip_core::ports::Listener;
use sip_core::SipCore;
use sip_registration::{Account, Action, Registration};

/// Everything a command can touch.
pub struct Inner {
    core: SipCore,
    reg: Rc<RefCell<Registration>>,
}

pub struct Handle {
    busy: Cell<bool>,
    dead: Cell<bool>,
    inner: UnsafeCell<Inner>,
}

impl Handle {
    pub fn new(core: SipCore, reg: Rc<RefCell<Registration>>) -> Box<Handle> {
        Box::new(Handle {
            busy: Cell::new(false),
            dead: Cell::new(false),
            inner: UnsafeCell::new(Inner { core, reg }),
        })
    }

    pub fn into_raw(self: Box<Self>) -> i64 {
        Box::into_raw(self) as usize as i64
    }

    /// # Safety
    /// `h` is 0 or a value from [`Handle::into_raw`] that is not destroyed yet.
    /// Only a shared reference is made; all mutation goes through `Cell`s.
    pub unsafe fn from_raw<'a>(h: i64) -> Option<&'a Handle> {
        // SAFETY: the caller guarantees `h` is 0 or points to a live `Handle`.
        unsafe { (h as usize as *const Handle).as_ref() }
    }

    /// Runs `f` with exclusive access. `None`: handle dead, call re-entered,
    /// or `f` panicked.
    pub fn run<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
        if self.dead.get() || self.busy.replace(true) {
            return None;
        }
        // SAFETY: `busy` was false and is now true, so no other `&mut Inner`
        // exists until it is reset below.
        let inner = unsafe { &mut *self.inner.get() };
        let r = catch_unwind(AssertUnwindSafe(|| f(inner)));
        self.busy.set(false);
        match r {
            Ok(v) => Some(v),
            Err(_) => {
                self.dead.set(true);
                None
            }
        }
    }

    /// Frees the handle. Refused (and leaked) while a call is running.
    ///
    /// # Safety
    /// Same as [`Handle::from_raw`]; `h` must not be used afterwards.
    pub unsafe fn destroy(h: i64) -> bool {
        let p = h as usize as *mut Handle;
        // SAFETY: the caller guarantees `h` is 0 or points to a live `Handle`.
        match unsafe { p.as_ref() } {
            Some(x) if !x.busy.get() => {
                // SAFETY: `p` comes from `Box::into_raw`, no call is running,
                // and the caller never uses `h` again.
                let b = unsafe { Box::from_raw(p) };
                catch_unwind(AssertUnwindSafe(move || drop(b))).is_ok()
            }
            _ => false,
        }
    }
}

impl Inner {
    /// RFC 3261 section 10.2: store the account and send REGISTER.
    pub fn connect(&mut self, now: u64, acc: Account) {
        let a = self.reg.borrow_mut().connect(acc);
        self.exec(now, a);
    }

    /// RFC 3261 section 10.2.2: remove the binding.
    pub fn disconnect(&mut self, now: u64) {
        let a = self.reg.borrow_mut().disconnect();
        self.exec(now, a);
    }

    /// Mode 0 `reregister`, 1 `force_reregister`, 2 `reregister_and_resume`.
    /// Used after a network change (RFC 3261 section 10.2.4 refresh).
    pub fn reregister(&mut self, now: u64, mode: i32) -> bool {
        let a = {
            let mut r = self.reg.borrow_mut();
            match mode {
                0 => r.reregister(),
                1 => r.force_reregister(),
                2 => r.reregister_and_resume(),
                _ => return false,
            }
        };
        self.exec(now, a);
        true
    }

    pub fn status(&self) -> String {
        self.reg.borrow().status().to_string()
    }

    pub fn core(&mut self) -> &mut SipCore {
        &mut self.core
    }

    /// Maps the registration decision onto the SIP stack. No `RefCell`
    /// borrow is held while the core runs: it may report 503 to the
    /// listener synchronously, and that listener borrows the registration.
    fn exec(&mut self, now: u64, a: Action) {
        match a {
            Action::None => {}
            Action::Register => {
                let acc = self.reg.borrow().account().cloned();
                if let Some(a) = acc {
                    self.core
                        .register(now, &a.host, a.port, &a.user, &a.password);
                }
            }
            Action::Unregister => self.core.unregister(now),
        }
    }
}

/// Listener that feeds REGISTER results into `Registration` and then
/// forwards every event to the next listener.
pub struct RegTee {
    pub reg: Rc<RefCell<Registration>>,
    pub next: Box<dyn Listener>,
}

impl Listener for RegTee {
    fn on_register(&mut self, code: i32) {
        self.reg.borrow_mut().apply_result(code);
        self.next.on_register(code);
    }
    fn on_invite(&mut self, code: i32) {
        self.next.on_invite(code)
    }
    fn on_bye(&mut self, code: i32) {
        self.next.on_bye(code)
    }
    fn on_remote_bye(&mut self, code: i32) {
        self.next.on_remote_bye(code)
    }
    fn on_cancel(&mut self, code: i32) {
        self.next.on_cancel(code)
    }
    fn on_refer(&mut self, code: i32) {
        self.next.on_refer(code)
    }
    fn on_notify(&mut self, code: i32) {
        self.next.on_notify(code)
    }
}

/// Listener used when Java passes none.
pub struct Silent;
impl Listener for Silent {}
