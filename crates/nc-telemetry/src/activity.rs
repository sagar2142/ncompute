//! What the owner is doing on this computer (game mode, share-only-while-away).
//!
//! Windows: `SHQueryUserNotificationState` reports a full-screen app (Direct3D exclusive
//! full screen, a borderless full-screen window, or presentation mode), and
//! `GetLastInputInfo` the time of the last keyboard or mouse input in this session. Both are
//! cheap calls that need no privileges; the agent runs in the owner's session.
//!
//! Other platforms report `None` for both: a headless worker has no owner at the keyboard,
//! so its sharing is never held back by these signals.

use nc_core::policy::OwnerActivity;

/// Sample the owner's activity now.
pub fn sample() -> OwnerActivity {
    imp::sample()
}

#[cfg(windows)]
mod imp {
    use nc_core::policy::OwnerActivity;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows_sys::Win32::UI::Shell::{
        QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY, QUNS_PRESENTATION_MODE,
        QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };

    pub fn sample() -> OwnerActivity {
        OwnerActivity {
            fullscreen: fullscreen(),
            idle_s: idle_s(),
        }
    }

    fn fullscreen() -> Option<bool> {
        let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
        // SAFETY: `state` is a valid out pointer for the duration of the call.
        let hr = unsafe { SHQueryUserNotificationState(&mut state) };
        (hr >= 0).then_some({
            matches!(
                state,
                QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE
            )
        })
    }

    fn idle_s() -> Option<u64> {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `info` is initialised with its size, as the API requires.
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return None;
        }
        // Both are 32-bit millisecond tick counts; wrapping_sub handles the 49.7-day rollover.
        // SAFETY: no arguments.
        let now = unsafe { GetTickCount() };
        Some(u64::from(now.wrapping_sub(info.dwTime)) / 1000)
    }
}

#[cfg(not(windows))]
mod imp {
    use nc_core::policy::OwnerActivity;

    pub fn sample() -> OwnerActivity {
        OwnerActivity::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sampling_never_panics() {
        let a = super::sample();
        if let Some(idle) = a.idle_s {
            assert!(
                idle < 60 * 60 * 24 * 50,
                "idle time within the tick-count range"
            );
        }
    }
}
