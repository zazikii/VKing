//! Dedicated libvirt event-loop thread and domain lifecycle event registration.
//!
//! `virt` 0.5.0 does not wrap `virConnectDomainEventRegisterAny`, so we use
//! `virt-sys` directly for zero-polling push notifications whenever any domain
//! starts, stops, pauses, is defined, or is undefined (including from `virt-manager`).

use std::ffi::{CStr, c_int, c_void};
use std::ptr;
use std::sync::Once;
use std::sync::mpsc::Sender as StdSender;

use tracing::{debug, error, warn};
use virt::connect::Connect;

use crate::model::VmState;

static EVENT_LOOP_INIT: Once = Once::new();

/// Start the process-wide libvirt default event loop on its own background thread.
/// Must be called before opening any libvirt `Connect` that registers event callbacks.
pub fn ensure_event_loop_running() {
    EVENT_LOOP_INIT.call_once(|| {
        if let Err(err) = virt::event::event_register_default_impl() {
            error!("virEventRegisterDefaultImpl failed: {err}");
            return;
        }
        if let Err(err) = std::thread::Builder::new()
            .name("vmui-libvirt-events".into())
            .spawn(|| {
                debug!("libvirt event loop thread started");
                loop {
                    if let Err(err) = virt::event::event_run_default_impl() {
                        warn!("virEventRunDefaultImpl returned error: {err}");
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
            })
        {
            error!("failed to spawn libvirt event loop thread: {err}");
        }
    });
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

        // SAFETY: `virConnectDomainEventRegisterAny` expects a generic callback function
        // pointer that libvirt casts back to `virConnectDomainEventCallback` for
        // `VIR_DOMAIN_EVENT_ID_LIFECYCLE`. `opaque` is freed via `lifecycle_free_cb`.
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
            // Registration failed — libvirt will NOT invoke `lifecycle_free_cb`, so reclaim now.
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

/// Helper to forward lifecycle notifications onto the worker command channel without blocking.
pub fn notify_worker<T>(tx: &StdSender<T>, msg: T) {
    let _ = tx.send(msg);
}
