//! Keeps Windows from sleeping while a suite records or Tune fans runs. The display may still turn off.
//! A power request belongs to its handle, so dropping it always ends it. A thread execution
//! state would need a matching reset on the same thread. `powercfg /requests` shows the reason.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
};
use windows_sys::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};

pub(in crate::app::configurations) struct Awake(OwnedHandle);

#[cfg(test)]
thread_local! {
    /// Requests this test's thread holds.
    pub(in crate::app::configurations) static HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Awake {
    /// `None` when Windows refuses. The measurement then runs without it.
    pub fn hold() -> Option<Self> {
        let mut reason: Vec<u16> = "mdfan is measuring under load\0".encode_utf16().collect();
        let context = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: reason.as_mut_ptr(),
            },
        };
        // SAFETY: the context and its terminated string outlive the call, and a valid handle
        // is owned from here on.
        let handle = unsafe {
            let raw = PowerCreateRequest(&context);
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                return None;
            }
            OwnedHandle::from_raw_handle(raw)
        };
        // SAFETY: a live power request handle.
        if unsafe { PowerSetRequest(handle.as_raw_handle(), PowerRequestSystemRequired) } == 0 {
            return None;
        }
        #[cfg(test)]
        HELD.set(HELD.get() + 1);
        Some(Self(handle))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: still our live handle. Closing it right after would also end the request.
        let _cleared =
            unsafe { PowerClearRequest(self.0.as_raw_handle(), PowerRequestSystemRequired) };
        #[cfg(test)]
        {
            assert_ne!(_cleared, 0);
            HELD.set(HELD.get() - 1);
        }
    }
}
