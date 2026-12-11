//! Invite links: `ncompute://join/<join code>` (or `ncompute://join?code=<join code>`).
//!
//! Clicking one starts Ncompute, or brings the running app forward (one instance only), on the
//! join form with the code filled in. A link never joins by itself: the person still presses
//! "Join group", because joining lets that group run jobs on this computer. Only the code is
//! taken from the link, and only if it is shaped like a join code; the agent checks its checksum
//! and the host's pinned key when it is used.

use parking_lot::Mutex;
use tauri::{AppHandle, Emitter, Manager, Runtime};

pub const SCHEME: &str = "ncompute";
const MAX_CODE: usize = 256;

/// The code of the last link opened, until the window takes it.
#[derive(Default)]
pub struct Pending(Mutex<Option<String>>);

/// The join code in an invite link, or `None` for anything else.
pub fn code_of(link: &str) -> Option<String> {
    let url = url::Url::parse(link.trim()).ok()?;
    if !url.scheme().eq_ignore_ascii_case(SCHEME) || !url.host_str()?.eq_ignore_ascii_case("join") {
        return None;
    }
    let in_path = url.path().trim_matches('/');
    let raw = if in_path.is_empty() {
        url.query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())?
    } else {
        in_path.to_owned()
    };
    let code = raw.trim().to_ascii_uppercase();
    let shaped = !code.is_empty()
        && code.len() <= MAX_CODE
        && !code.starts_with('-')
        && !code.ends_with('-')
        && !code.contains("--")
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    shaped.then_some(code)
}

/// Keep the first invite link among `args` (command-line arguments or opened URLs) for the
/// window, tell the window, and bring it forward.
pub fn open<R: Runtime>(app: &AppHandle<R>, args: impl IntoIterator<Item = String>) {
    let Some(code) = args.into_iter().find_map(|a| code_of(&a)) else {
        return;
    };
    if let Some(p) = app.try_state::<Pending>() {
        *p.0.lock() = Some(code);
    }
    let _ = app.emit("invite", ());
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// The window takes the code of the last invite link opened (once).
#[tauri::command]
pub fn take_invite(pending: tauri::State<'_, Pending>) -> Option<String> {
    pending.0.lock().take()
}

#[cfg(test)]
mod tests {
    use super::code_of;

    const CODE: &str = "04G2Y-RT9KM-8ZQ1X-HHV3A-0PDE7";

    #[test]
    fn invite_links_carry_a_join_code() {
        assert_eq!(
            code_of(&format!("ncompute://join/{CODE}")).as_deref(),
            Some(CODE)
        );
        assert_eq!(
            code_of(&format!("ncompute://join/{CODE}/")).as_deref(),
            Some(CODE)
        );
        assert_eq!(
            code_of(&format!("NCOMPUTE://JOIN?code={}", CODE.to_lowercase())).as_deref(),
            Some(CODE)
        );
    }

    #[test]
    fn anything_else_is_ignored() {
        for bad in [
            "",
            r"C:\Program Files\Ncompute\ncompute.exe",
            "--flag",
            "https://join/ABCDEFGHJK",
            "ncompute://settings/ABCDEFGHJK",
            "ncompute://join/",
            "ncompute://join/ABC%20DEF",
            "ncompute://join/<script>",
            "ncompute://join/-ABCDE",
            "ncompute://join/AB--CD",
            "ncompute://join?other=ABCDE",
        ] {
            assert_eq!(code_of(bad), None, "{bad:?}");
        }
        assert_eq!(
            code_of(&format!("ncompute://join/{}", "A".repeat(257))),
            None
        );
    }
}
