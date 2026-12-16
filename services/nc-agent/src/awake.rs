//! Keeps the computer from going to sleep by itself while it works for the group.
//!
//! Windows counts only the owner's keyboard and mouse as use: a laptop left alone to train a
//! model goes to sleep in the middle of it. While a job runs here, the agent asks Windows to
//! stay awake (`powercfg /requests` shows the request and its reason). With the owner's
//! "stay awake while sharing" it asks for as long as sharing is on and the computer is plugged
//! in. The screen still turns off, and closing the lid or choosing Sleep still works.

use crate::state::Shared;
use nc_core::policy::SharingPolicy;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const CHECK_EVERY: Duration = Duration::from_secs(5);

/// Why this computer should stay awake now, if it should.
fn reason(policy: &SharingPolicy, running: usize, on_ac: Option<bool>) -> Option<&'static str> {
    if running > 0 {
        Some("Ncompute is running work for your group")
    } else if policy.enabled && policy.power.keep_awake && on_ac != Some(false) {
        Some("Ncompute is sharing this computer with your group")
    } else {
        None
    }
}

pub async fn keep_loop(s: Shared, cancel: CancellationToken) {
    let mut held: Option<(&'static str, Request)> = None;
    let mut refused = false;
    loop {
        let on_ac = s.live.read().as_ref().and_then(|l| l.sample.power.on_ac);
        let want = reason(&s.policy.read(), s.executor.running_count(), on_ac);
        if want != held.as_ref().map(|(why, _)| *why) {
            // The new request first, so there is no moment without one.
            let next = want.and_then(|why| match Request::new(why) {
                Ok(r) => Some((why, r)),
                Err(e) => {
                    if !std::mem::replace(&mut refused, true) {
                        tracing::warn!(error = %e, "could not ask the system to stay awake");
                    }
                    None
                }
            });
            if next.is_some() || want.is_none() {
                tracing::info!(reason = want.unwrap_or("none"), "stay-awake request");
            }
            held = next;
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(CHECK_EVERY) => {}
        }
    }
}

/// A request to the system to stay awake, held until dropped.
#[cfg(windows)]
struct Request(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl Request {
    fn new(why: &str) -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Power::{
            PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
        };
        use windows_sys::Win32::System::Threading::{
            POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
        };

        let mut text: Vec<u16> = why.encode_utf16().chain([0]).collect();
        let context = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: text.as_mut_ptr(),
            },
        };
        // SAFETY: the context and its zero-terminated text live through the call, which copies them.
        let handle = unsafe { PowerCreateRequest(&raw const context) };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: PowerCreateRequest returned a fresh handle that we own; closing it ends the request.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        // SAFETY: the handle is a live power request.
        if unsafe { PowerSetRequest(handle.as_raw_handle(), PowerRequestSystemRequired) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

#[cfg(windows)]
impl Drop for Request {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Power::{PowerClearRequest, PowerRequestSystemRequired};
        // SAFETY: the handle is the live power request set in `new`.
        unsafe { PowerClearRequest(self.0.as_raw_handle(), PowerRequestSystemRequired) };
    }
}

/// Linux workers are servers or CI machines, which do not go to sleep by themselves.
#[cfg(not(windows))]
struct Request;

#[cfg(not(windows))]
impl Request {
    fn new(_why: &str) -> std::io::Result<Self> {
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_keep_the_computer_awake_and_sharing_only_when_the_owner_says_so() {
        let mut p = SharingPolicy {
            enabled: true,
            ..Default::default()
        };
        assert_eq!(reason(&p, 0, Some(true)), None);
        assert!(reason(&p, 1, Some(true)).unwrap().contains("running work"));
        // A job that started on battery is finished, not left halfway.
        assert!(reason(&p, 1, Some(false)).is_some());

        p.power.keep_awake = true;
        assert!(reason(&p, 0, Some(true)).unwrap().contains("sharing"));
        assert!(reason(&p, 0, None).is_some()); // a desktop without a battery
        assert_eq!(reason(&p, 0, Some(false)), None);
        p.enabled = false;
        assert_eq!(reason(&p, 0, Some(true)), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_accepts_the_request() {
        let r = Request::new("Ncompute test").unwrap();
        drop(r);
    }
}
