//! Dedicated libvirt event-loop thread isolated from GTK4's default `GMainContext`.
//!
//! Modern libvirt implements `virEventRegisterDefaultImpl` on top of GLib's default
//! `GMainContext`, which would race with GTK4's UI thread if run from a background
//! thread. Instead, we register a lightweight `poll(2)` + wakeup-pipe implementation
//! via `virEventRegisterImpl` running exclusively on `"vking-libvirt-events"`.

use std::ffi::{CStr, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, error};
use virt::connect::Connect;

use crate::model::VmState;

struct HandleEntry {
    watch: c_int,
    fd: c_int,
    events: c_int,
    cb: virt_sys::virEventHandleCallback,
    opaque: usize,
    ff: virt_sys::virFreeCallback,
    deleted: bool,
}

struct TimeoutEntry {
    timer: c_int,
    frequency_ms: c_int,
    next_fire: Option<Instant>,
    cb: virt_sys::virEventTimeoutCallback,
    opaque: usize,
    ff: virt_sys::virFreeCallback,
    deleted: bool,
}

struct EventLoopState {
    next_id: c_int,
    handles: Vec<HandleEntry>,
    timeouts: Vec<TimeoutEntry>,
    wake_read_fd: c_int,
    wake_write_fd: c_int,
}

impl EventLoopState {
    fn wake(&self) {
        let byte: u8 = 1;
        // SAFETY: `wake_write_fd` is a valid non-blocking pipe write end.
        unsafe {
            let _ = libc::write(self.wake_write_fd, (&raw const byte).cast::<c_void>(), 1);
        }
    }
}

static LOOP_STATE: OnceLock<Mutex<EventLoopState>> = OnceLock::new();
static EVENT_LOOP_INIT: Once = Once::new();
static EVENT_LOOP_STOP: AtomicBool = AtomicBool::new(false);
static EVENT_LOOP_THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn state_lock() -> &'static Mutex<EventLoopState> {
    LOOP_STATE.get().expect("libvirt event loop initialized")
}

/// Start the process-wide isolated libvirt event loop on its own background thread.
/// Must be called before opening any libvirt `Connect` that registers event callbacks.
pub fn ensure_event_loop_running() {
    EVENT_LOOP_INIT.call_once(|| {
        let mut fds = [0 as c_int; 2];
        // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe(2)`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            error!("failed to create wakeup pipe for libvirt event loop");
            return;
        }
        for &fd in &fds {
            // SAFETY: Set non-blocking and close-on-exec on our newly created pipe FDs.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                let fd_flags = libc::fcntl(fd, libc::F_GETFD);
                let _ = libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
            }
        }

        let _ = LOOP_STATE.set(Mutex::new(EventLoopState {
            next_id: 1,
            handles: Vec::new(),
            timeouts: Vec::new(),
            wake_read_fd: fds[0],
            wake_write_fd: fds[1],
        }));

        // SAFETY: Registers our thread-safe `poll(2)` callbacks with libvirt before any `Connect`.
        unsafe {
            virt_sys::virEventRegisterImpl(
                Some(ev_add_handle),
                Some(ev_update_handle),
                Some(ev_remove_handle),
                Some(ev_add_timeout),
                Some(ev_update_timeout),
                Some(ev_remove_timeout),
            );
        }

        match std::thread::Builder::new()
            .name("vking-libvirt-events".into())
            .spawn(event_loop_thread_main)
        {
            Ok(handle) => {
                if let Ok(mut guard) = EVENT_LOOP_THREAD.lock() {
                    *guard = Some(handle);
                }
            }
            Err(err) => error!("failed to spawn libvirt event loop thread: {err}"),
        }
    });
}

/// Gracefully stop and join the libvirt event loop thread before process exit.
pub fn shutdown_event_loop() {
    EVENT_LOOP_STOP.store(true, Ordering::Release);
    if let Some(lock) = LOOP_STATE.get()
        && let Ok(guard) = lock.lock()
    {
        guard.wake();
    }
    if let Some(handle) = EVENT_LOOP_THREAD.lock().ok().and_then(|mut g| g.take()) {
        let _ = handle.join();
    }
}

fn event_loop_thread_main() {
    debug!("isolated libvirt poll() event loop thread started");

    while !EVENT_LOOP_STOP.load(Ordering::Acquire) {
        let (pollfds, watch_ids, timeout_ms, wake_read_fd) = {
            let guard = state_lock().lock().unwrap();
            let mut pfds = Vec::with_capacity(guard.handles.len() + 1);
            let mut ids = Vec::with_capacity(guard.handles.len());

            pfds.push(libc::pollfd {
                fd: guard.wake_read_fd,
                events: libc::POLLIN,
                revents: 0,
            });

            for h in &guard.handles {
                if !h.deleted && h.events != 0 {
                    pfds.push(libc::pollfd {
                        fd: h.fd,
                        events: libvirt_to_poll_events(h.events),
                        revents: 0,
                    });
                    ids.push(h.watch);
                }
            }

            let now = Instant::now();
            let mut min_timeout: c_int = -1;
            for t in &guard.timeouts {
                if !t.deleted
                    && let Some(fire_at) = t.next_fire
                {
                    let rem_ms = fire_at
                        .saturating_duration_since(now)
                        .as_millis()
                        .min(i32::MAX as u128) as c_int;
                    if min_timeout < 0 || rem_ms < min_timeout {
                        min_timeout = rem_ms;
                    }
                }
            }

            (pfds, ids, min_timeout, guard.wake_read_fd)
        };

        let mut pollfds = pollfds;
        // SAFETY: `pollfds` is a valid contiguous slice of `libc::pollfd`.
        let ready = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                timeout_ms,
            )
        };

        if EVENT_LOOP_STOP.load(Ordering::Acquire) {
            break;
        }

        // Drain wakeup pipe if signalled.
        if ready > 0 && (pollfds[0].revents & libc::POLLIN) != 0 {
            let mut drain = [0u8; 64];
            // SAFETY: Non-blocking read drains all pending wakeup bytes.
            while unsafe {
                libc::read(
                    wake_read_fd,
                    drain.as_mut_ptr().cast::<c_void>(),
                    drain.len(),
                )
            } > 0
            {}
        }

        // Collect ready handle callbacks without holding lock during callback invocation.
        let mut handle_calls: Vec<(c_int, c_int, c_int, virt_sys::virEventHandleCallback, usize)> =
            Vec::new();
        let mut timeout_calls: Vec<(c_int, virt_sys::virEventTimeoutCallback, usize)> = Vec::new();
        let mut to_free: Vec<(virt_sys::virFreeCallback, usize)> = Vec::new();

        {
            let mut guard = state_lock().lock().unwrap();

            if ready > 0 {
                for (pfd, &watch) in pollfds[1..].iter().zip(watch_ids.iter()) {
                    if pfd.revents != 0
                        && let Some(h) = guard
                            .handles
                            .iter()
                            .find(|h| !h.deleted && h.watch == watch)
                    {
                        let rev = poll_to_libvirt_events(pfd.revents);
                        if rev != 0 {
                            handle_calls.push((h.watch, h.fd, rev, h.cb, h.opaque));
                        }
                    }
                }
            }

            let now = Instant::now();
            for t in &mut guard.timeouts {
                if !t.deleted
                    && let Some(fire_at) = t.next_fire
                    && now >= fire_at
                {
                    timeout_calls.push((t.timer, t.cb, t.opaque));
                    t.next_fire = if t.frequency_ms >= 0 {
                        Some(now + Duration::from_millis(t.frequency_ms as u64))
                    } else {
                        None
                    };
                }
            }

            // Reap deleted handles & timeouts (free callbacks run outside the lock below).
            guard.handles.retain(|h| {
                if h.deleted {
                    if h.ff.is_some() {
                        to_free.push((h.ff, h.opaque));
                    }
                    false
                } else {
                    true
                }
            });
            guard.timeouts.retain(|t| {
                if t.deleted {
                    if t.ff.is_some() {
                        to_free.push((t.ff, t.opaque));
                    }
                    false
                } else {
                    true
                }
            });
        }

        for (watch, fd, revents, cb, opaque) in handle_calls {
            if let Some(f) = cb {
                // SAFETY: Libvirt registered this handle callback and opaque pointer.
                unsafe { f(watch, fd, revents, opaque as *mut c_void) };
            }
        }
        for (timer, cb, opaque) in timeout_calls {
            if let Some(f) = cb {
                // SAFETY: Libvirt registered this timeout callback and opaque pointer.
                unsafe { f(timer, opaque as *mut c_void) };
            }
        }
        for (ff, opaque) in to_free {
            if let Some(f) = ff {
                // SAFETY: Invoking deferred `virFreeCallback` outside our lock as required by libvirt.
                unsafe { f(opaque as *mut c_void) };
            }
        }
    }

    debug!("isolated libvirt event loop thread stopped cleanly");
}

fn libvirt_to_poll_events(ev: c_int) -> i16 {
    let mut out: i16 = 0;
    let ev_u = ev as u32;
    if (ev_u & virt_sys::VIR_EVENT_HANDLE_READABLE) != 0 {
        out |= libc::POLLIN;
    }
    if (ev_u & virt_sys::VIR_EVENT_HANDLE_WRITABLE) != 0 {
        out |= libc::POLLOUT;
    }
    out
}

fn poll_to_libvirt_events(rev: i16) -> c_int {
    let mut out: u32 = 0;
    if (rev & libc::POLLIN) != 0 {
        out |= virt_sys::VIR_EVENT_HANDLE_READABLE;
    }
    if (rev & libc::POLLOUT) != 0 {
        out |= virt_sys::VIR_EVENT_HANDLE_WRITABLE;
    }
    if (rev & libc::POLLERR) != 0 {
        out |= virt_sys::VIR_EVENT_HANDLE_ERROR;
    }
    if (rev & libc::POLLHUP) != 0 {
        out |= virt_sys::VIR_EVENT_HANDLE_HANGUP;
    }
    out as c_int
}

unsafe extern "C" fn ev_add_handle(
    fd: c_int,
    events: c_int,
    cb: virt_sys::virEventHandleCallback,
    opaque: *mut c_void,
    ff: virt_sys::virFreeCallback,
) -> c_int {
    let Ok(mut guard) = state_lock().lock() else {
        return -1;
    };
    let watch = guard.next_id;
    guard.next_id = guard.next_id.wrapping_add(1).max(1);
    guard.handles.push(HandleEntry {
        watch,
        fd,
        events,
        cb,
        opaque: opaque as usize,
        ff,
        deleted: false,
    });
    guard.wake();
    watch
}

unsafe extern "C" fn ev_update_handle(watch: c_int, events: c_int) {
    if let Ok(mut guard) = state_lock().lock() {
        if let Some(h) = guard
            .handles
            .iter_mut()
            .find(|h| !h.deleted && h.watch == watch)
        {
            h.events = events;
        }
        guard.wake();
    }
}

unsafe extern "C" fn ev_remove_handle(watch: c_int) -> c_int {
    let Ok(mut guard) = state_lock().lock() else {
        return -1;
    };
    if let Some(h) = guard
        .handles
        .iter_mut()
        .find(|h| !h.deleted && h.watch == watch)
    {
        h.deleted = true;
        guard.wake();
        0
    } else {
        -1
    }
}

unsafe extern "C" fn ev_add_timeout(
    frequency: c_int,
    cb: virt_sys::virEventTimeoutCallback,
    opaque: *mut c_void,
    ff: virt_sys::virFreeCallback,
) -> c_int {
    let Ok(mut guard) = state_lock().lock() else {
        return -1;
    };
    let timer = guard.next_id;
    guard.next_id = guard.next_id.wrapping_add(1).max(1);
    let next_fire = if frequency >= 0 {
        Some(Instant::now() + Duration::from_millis(frequency as u64))
    } else {
        None
    };
    guard.timeouts.push(TimeoutEntry {
        timer,
        frequency_ms: frequency,
        next_fire,
        cb,
        opaque: opaque as usize,
        ff,
        deleted: false,
    });
    guard.wake();
    timer
}

unsafe extern "C" fn ev_update_timeout(timer: c_int, frequency: c_int) {
    if let Ok(mut guard) = state_lock().lock() {
        if let Some(t) = guard
            .timeouts
            .iter_mut()
            .find(|t| !t.deleted && t.timer == timer)
        {
            t.frequency_ms = frequency;
            t.next_fire = if frequency >= 0 {
                Some(Instant::now() + Duration::from_millis(frequency as u64))
            } else {
                None
            };
        }
        guard.wake();
    }
}

unsafe extern "C" fn ev_remove_timeout(timer: c_int) -> c_int {
    let Ok(mut guard) = state_lock().lock() else {
        return -1;
    };
    if let Some(t) = guard
        .timeouts
        .iter_mut()
        .find(|t| !t.deleted && t.timer == timer)
    {
        t.deleted = true;
        guard.wake();
        0
    } else {
        -1
    }
}

#[derive(Debug, Clone)]
pub struct RawLifecycleEvent {
    pub uuid: String,
    pub name: String,
    pub state: Option<VmState>,
}

struct CallbackState {
    notify: Box<dyn Fn(RawLifecycleEvent) + Send + Sync>,
}

/// Active lifecycle callback registration; automatically deregistered when dropped.
pub struct LifecycleSubscription {
    conn_ptr: virt_sys::virConnectPtr,
    callback_id: c_int,
}

impl LifecycleSubscription {
    /// Register a `VIR_DOMAIN_EVENT_ID_LIFECYCLE` callback on `conn`.
    pub fn register<F>(conn: &Connect, on_event: F) -> Result<Self, String>
    where
        F: Fn(RawLifecycleEvent) + Send + Sync + 'static,
    {
        ensure_event_loop_running();

        let boxed = Box::new(CallbackState {
            notify: Box::new(on_event),
        });
        let opaque = Box::into_raw(boxed).cast::<c_void>();

        // SAFETY: `virConnectDomainEventRegisterAny` casts the generic callback back to
        // `virConnectDomainEventCallback` for `VIR_DOMAIN_EVENT_ID_LIFECYCLE`.
        let generic_cb: virt_sys::virConnectDomainEventGenericCallback = unsafe {
            let typed: virt_sys::virConnectDomainEventCallback = Some(lifecycle_event_trampoline);
            std::mem::transmute(typed)
        };

        let callback_id = unsafe {
            virt_sys::virConnectDomainEventRegisterAny(
                conn.as_ptr(),
                ptr::null_mut(),
                virt_sys::VIR_DOMAIN_EVENT_ID_LIFECYCLE as c_int,
                generic_cb,
                opaque,
                Some(lifecycle_free_cb),
            )
        };

        if callback_id < 0 {
            unsafe {
                drop(Box::from_raw(opaque.cast::<CallbackState>()));
            }
            return Err(format!(
                "virConnectDomainEventRegisterAny failed: {}",
                virt::error::Error::last_error()
            ));
        }

        debug!("registered libvirt lifecycle event callback id={callback_id}");
        Ok(Self {
            // SAFETY: `conn` outlives `LifecycleSubscription` on the worker thread.
            conn_ptr: unsafe { conn.as_ptr() },
            callback_id,
        })
    }
}

impl Drop for LifecycleSubscription {
    fn drop(&mut self) {
        if self.callback_id >= 0 && !self.conn_ptr.is_null() {
            // SAFETY: `conn_ptr` is owned by the worker thread and outlives this subscription.
            unsafe {
                let _ =
                    virt_sys::virConnectDomainEventDeregisterAny(self.conn_ptr, self.callback_id);
            }
        }
    }
}

unsafe extern "C" fn lifecycle_event_trampoline(
    _conn: virt_sys::virConnectPtr,
    dom: virt_sys::virDomainPtr,
    event: c_int,
    detail: c_int,
    opaque: *mut c_void,
) -> c_int {
    if opaque.is_null() || dom.is_null() {
        return 0;
    }

    // SAFETY: `opaque` points to a live `CallbackState` until `lifecycle_free_cb` runs.
    let state = unsafe { &*(opaque.cast::<CallbackState>()) };

    let mut uuid_buf = [0 as std::ffi::c_char; virt_sys::VIR_UUID_STRING_BUFLEN as usize];
    let uuid = unsafe {
        if virt_sys::virDomainGetUUIDString(dom, uuid_buf.as_mut_ptr()) == 0 {
            CStr::from_ptr(uuid_buf.as_ptr())
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        }
    };

    let name = unsafe {
        let ptr = virt_sys::virDomainGetName(dom);
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    };

    let mapped_state = map_lifecycle_event(event as u32, detail as u32);
    (state.notify)(RawLifecycleEvent {
        uuid,
        name,
        state: mapped_state,
    });
    0
}

unsafe extern "C" fn lifecycle_free_cb(opaque: *mut c_void) {
    if !opaque.is_null() {
        // SAFETY: Matches `Box::into_raw` in `LifecycleSubscription::register`.
        unsafe {
            drop(Box::from_raw(opaque.cast::<CallbackState>()));
        }
    }
}

fn map_lifecycle_event(event: u32, detail: u32) -> Option<VmState> {
    match event {
        x if x == virt_sys::VIR_DOMAIN_EVENT_STARTED => Some(VmState::Running),
        x if x == virt_sys::VIR_DOMAIN_EVENT_RESUMED => Some(VmState::Running),
        x if x == virt_sys::VIR_DOMAIN_EVENT_SUSPENDED => Some(VmState::Paused),
        x if x == virt_sys::VIR_DOMAIN_EVENT_SHUTDOWN => Some(VmState::ShuttingDown),
        x if x == virt_sys::VIR_DOMAIN_EVENT_STOPPED => {
            if detail == virt_sys::VIR_DOMAIN_EVENT_STOPPED_SAVED {
                Some(VmState::Saved)
            } else if detail == virt_sys::VIR_DOMAIN_EVENT_STOPPED_CRASHED {
                Some(VmState::Crashed)
            } else {
                Some(VmState::ShutOff)
            }
        }
        x if x == virt_sys::VIR_DOMAIN_EVENT_CRASHED => Some(VmState::Crashed),
        x if x == virt_sys::VIR_DOMAIN_EVENT_PMSUSPENDED => Some(VmState::Paused),
        _ => None,
    }
}
