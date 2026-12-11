//! The OpenVPN 3 core, through the C ABI of `shim/ovpn_shim.h`.
//!
//! Everything `unsafe` about the core lives here. The rest of the agent sees a
//! [`Shim`] it owns on the session thread and a [`Remote`] it may use from any
//! other thread, which the session revokes before it frees the shim.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr;
use std::sync::Mutex;
use zeroize::Zeroizing;

#[repr(C)]
struct RawShim {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Callbacks {
    pub ctx: *mut c_void,
    pub on_log: extern "C" fn(*mut c_void, *const c_char),
    pub on_event: extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int, c_int),
    pub on_tun_up: extern "C" fn(*mut c_void, *const c_char, c_int, c_int, *const c_char),
    pub on_packet: extern "C" fn(*mut c_void, *const u8, usize),
}

#[repr(C)]
struct RawEval {
    autologin: c_int,
    static_challenge: [c_char; 512],
    static_challenge_echo: c_int,
    error: [c_char; 512],
}

extern "C" {
    fn ovpn_shim_new(
        config: *const c_char,
        callbacks: Callbacks,
        eval: *mut RawEval,
    ) -> *mut RawShim;
    fn ovpn_shim_provide_creds(
        shim: *mut RawShim,
        username: *const c_char,
        password: *const c_char,
        response: *const c_char,
        dynamic_cookie: *const c_char,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn ovpn_shim_parse_dynamic_challenge(
        cookie: *const c_char,
        challenge: *mut c_char,
        challenge_len: usize,
        echo: *mut c_int,
        response_required: *mut c_int,
    ) -> c_int;
    fn ovpn_shim_connect(shim: *mut RawShim, err: *mut c_char, err_len: usize) -> c_int;
    fn ovpn_shim_send(shim: *mut RawShim, data: *const u8, len: usize) -> c_int;
    fn ovpn_shim_stop(shim: *mut RawShim);
    fn ovpn_shim_free(shim: *mut RawShim);
}

/// What a profile asks of the person, read when it is parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eval {
    pub autologin: bool,
    /// The prompt of a static challenge (a one-time code typed with the
    /// password), if the profile has one.
    pub static_challenge: Option<Challenge>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub prompt: String,
    pub echo: bool,
}

/// A C string for a value that may be a secret: wiped when dropped.
struct CText(Zeroizing<Vec<u8>>);

impl CText {
    fn new(text: &str) -> Result<Self, String> {
        if text.as_bytes().contains(&0) {
            return Err("a value contains a NUL character".into());
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(text.len() + 1));
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
        Ok(Self(bytes))
    }

    fn opt(text: Option<&str>) -> Result<Option<Self>, String> {
        text.map(Self::new).transpose()
    }

    fn ptr(this: &Option<Self>) -> *const c_char {
        this.as_ref().map_or(ptr::null(), |t| t.0.as_ptr().cast())
    }
}

fn text_of(buf: &[c_char]) -> String {
    // SAFETY: every buffer passed here was zeroed before the shim wrote into
    // it, and the shim always NUL-terminates within its length.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// Reads a C string a callback was given. Empty for NULL.
///
/// # Safety
/// `p` is NULL or a NUL-terminated string valid for the call.
pub unsafe fn callback_text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// One parsed profile, ready to connect once. Owned by the session thread.
pub struct Shim(*mut RawShim);

impl Shim {
    /// `callbacks.ctx` must outlive the shim.
    pub fn new(config: &str, callbacks: Callbacks) -> Result<(Self, Eval), String> {
        let config = CText::new(config)?;
        // SAFETY: zeroed is a valid RawEval (integers and char arrays).
        let mut eval: RawEval = unsafe { std::mem::zeroed() };
        // SAFETY: `config` is NUL-terminated and outlives the call; `eval` is
        // writable and the shim bounds its writes by the arrays' sizes.
        let raw = unsafe { ovpn_shim_new(config.0.as_ptr().cast(), callbacks, &mut eval) };
        if raw.is_null() {
            return Err(text_of(&eval.error));
        }
        let prompt = text_of(&eval.static_challenge);
        Ok((
            Self(raw),
            Eval {
                autologin: eval.autologin != 0,
                static_challenge: (!prompt.is_empty()).then_some(Challenge {
                    prompt,
                    echo: eval.static_challenge_echo != 0,
                }),
            },
        ))
    }

    pub fn provide_creds(
        &mut self,
        username: Option<&str>,
        password: Option<&str>,
        response: Option<&str>,
        dynamic_cookie: Option<&str>,
    ) -> Result<(), String> {
        let username = CText::opt(username)?;
        let password = CText::opt(password)?;
        let response = CText::opt(response)?;
        let cookie = CText::opt(dynamic_cookie)?;
        let mut err = [0 as c_char; 512];
        // SAFETY: a live shim, NUL-terminated or NULL arguments that outlive
        // the call, and an error buffer bounded by its length.
        let rc = unsafe {
            ovpn_shim_provide_creds(
                self.0,
                CText::ptr(&username),
                CText::ptr(&password),
                CText::ptr(&response),
                CText::ptr(&cookie),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(text_of(&err))
        }
    }

    /// A handle the other threads may use while this shim lives. Revoke it
    /// with [`Remote::clear`] before dropping the shim.
    pub fn remote(&self) -> RemotePtr {
        RemotePtr(self.0)
    }

    /// Runs the session on this thread until it ends.
    pub fn connect(&mut self) -> Result<(), String> {
        let mut err = [0 as c_char; 512];
        // SAFETY: a live shim and an error buffer bounded by its length.
        let rc = unsafe { ovpn_shim_connect(self.0, err.as_mut_ptr(), err.len()) };
        if rc == 0 {
            Ok(())
        } else {
            Err(text_of(&err))
        }
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        // SAFETY: the shim came from ovpn_shim_new and is freed once.
        unsafe { ovpn_shim_free(self.0) }
    }
}

/// The prompt inside a dynamic challenge's cookie.
pub fn parse_dynamic_challenge(cookie: &str) -> Option<Challenge> {
    let cookie = CText::new(cookie).ok()?;
    let mut text = [0 as c_char; 1024];
    let (mut echo, mut required) = (0, 0);
    // SAFETY: NUL-terminated input, a bounded output buffer, two out-ints.
    let rc = unsafe {
        ovpn_shim_parse_dynamic_challenge(
            cookie.0.as_ptr().cast(),
            text.as_mut_ptr(),
            text.len(),
            &mut echo,
            &mut required,
        )
    };
    (rc == 0).then(|| Challenge {
        prompt: text_of(&text),
        echo: echo != 0,
    })
}

#[derive(Clone, Copy)]
pub struct RemotePtr(*mut RawShim);

/// The shim the session is running, for the threads that are not the
/// session's: the engine sends packets into it, the control thread stops it.
/// The session sets it before connecting and clears it before freeing the
/// shim; both happen under this lock, so no thread can reach a freed shim.
#[derive(Default)]
pub struct Remote(Mutex<Option<RemotePtrCell>>);

struct RemotePtrCell(RemotePtr);
// SAFETY: ovpn_shim_send and ovpn_shim_stop are thread-safe (ovpn_shim.h),
// and the pointer is only used while the lock proves it alive.
unsafe impl Send for RemotePtrCell {}

impl Remote {
    pub fn set(&self, ptr: RemotePtr) {
        *self.lock() = Some(RemotePtrCell(ptr));
    }

    pub fn clear(&self) {
        *self.lock() = None;
    }

    /// Queues one packet into the tunnel. False when no tunnel takes it.
    pub fn send(&self, packet: &[u8]) -> bool {
        match &*self.lock() {
            // SAFETY: alive while the lock is held (see the type's comment).
            Some(cell) => unsafe { ovpn_shim_send(cell.0 .0, packet.as_ptr(), packet.len()) == 0 },
            None => false,
        }
    }

    pub fn stop(&self) {
        if let Some(cell) = &*self.lock() {
            // SAFETY: alive while the lock is held (see the type's comment).
            unsafe { ovpn_shim_stop(cell.0 .0) }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<RemotePtrCell>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}
