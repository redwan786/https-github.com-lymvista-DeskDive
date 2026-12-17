//! macOS HUD settings. The MCP transport, CLI prompts and explicit TOML profiles
//! never inherit the model or monitor selected for a typed HUD command.
use crate::{
    desktop::CaptureRequest,
    models::{Brain, ProfileConfig, brain},
};
use std::{
    ffi::{CStr, c_char},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::*},
    },
};

struct Selection {
    brain: Arc<dyn Brain>,
    model: String,
    monitor: Option<String>,
    language: String,
}
static ACTIVE: Mutex<Option<Selection>> = Mutex::new(None);
static NOTICE: Mutex<String> = Mutex::new(String::new());
static OPEN: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static DEFAULT: AtomicBool = AtomicBool::new(false);
static REDRAW: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn dd_settings_show();
    fn dd_settings_restore() -> bool;
}

pub fn enable(default: bool) {
    ENABLED.store(true, Release);
    if unsafe { dd_settings_restore() } {
        DEFAULT.store(default, Release);
    } else {
        notice("Check Brain settings");
    }
}
pub(crate) fn enabled() -> bool {
    ENABLED.load(Acquire)
}
pub(crate) fn open() -> bool {
    OPEN.load(Acquire)
}
pub(crate) fn redraw() -> bool {
    REDRAW.swap(false, AcqRel)
}
pub(crate) fn show() {
    if enabled() {
        OPEN.store(true, Release);
        unsafe { dd_settings_show() }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dd_settings_closed() {
    OPEN.store(false, Release);
    REDRAW.store(true, Release);
}

#[derive(serde::Deserialize)]
struct Profile {
    adapter: String,
    model: String,
    endpoint: String,
    monitor: String,
    language: String,
}

fn build(p: Profile, key: Option<&str>) -> Option<Selection> {
    let url = url::Url::parse(&p.endpoint).ok()?;
    if !(url.scheme() == "https"
        || (url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || p.model.trim().is_empty()
        || !matches!(
            p.adapter.as_str(),
            "anthropic" | "openai-compat" | "ollama" | "deepseek-chat"
        )
    {
        return None;
    }
    let config = ProfileConfig {
        adapter: p.adapter,
        model: Some(p.model.clone()),
        endpoint: Some(p.endpoint),
        api_key_env: None,
        thinking: None,
        reasoning_effort: None,
    };
    Some(Selection {
        brain: brain::build(&config, key).ok()?,
        model: p.model,
        monitor: (!p.monitor.is_empty()).then_some(p.monitor),
        language: p.language,
    })
}

// Both pointers borrow NUL-terminated strings for this call only.
#[unsafe(no_mangle)]
unsafe extern "C" fn dd_settings_apply(
    json: *const c_char,
    key: *const c_char,
    commit: bool,
) -> bool {
    let value = if json.is_null() {
        None
    } else {
        let Ok(profile) = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes()) else {
            return false;
        };
        let key = if key.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(key) }.to_str().ok()
        };
        let Some(value) = build(profile, key) else {
            return false;
        };
        Some(value)
    };
    if commit {
        *ACTIVE.lock().unwrap() = value;
        notice("");
        REDRAW.store(true, Release);
    }
    true
}
pub(crate) fn configured() -> bool {
    DEFAULT.load(Acquire) || ACTIVE.lock().unwrap().is_some()
}
pub(crate) fn hint() -> Option<String> {
    if !enabled() {
        return None;
    }
    let message = NOTICE.lock().unwrap().clone();
    if !message.is_empty() {
        return Some(message);
    }
    if let Some(s) = ACTIVE.lock().unwrap().as_ref() {
        return Some(format!("Ask {}…", s.model));
    }
    (!DEFAULT.load(Acquire)).then(|| "Set up Brain in Settings".to_string())
}
pub(crate) fn notice(s: &str) {
    *NOTICE.lock().unwrap() = s.to_owned();
}
pub(crate) fn answer(delta: &str) {
    let mut line = NOTICE.lock().unwrap();
    if line.len() < 300 {
        line.extend(delta.chars().filter(|c| !c.is_control()).take(140));
    }
}
pub(crate) fn brain() -> Option<Arc<dyn Brain>> {
    ACTIVE.lock().unwrap().as_ref().map(|s| s.brain.clone())
}
pub(crate) fn prepare(text: &mut String, request: &mut CaptureRequest) {
    if let Some(s) = ACTIVE.lock().unwrap().as_ref() {
        request.monitor_id = s.monitor.clone();
        match s.language.as_str() {
            "pt" => text.push_str("\nResponda em português."),
            "en" => text.push_str("\nRespond in English."),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile(endpoint: &str) -> Profile {
        Profile {
            endpoint: endpoint.into(),
            adapter: "openai-compat".into(),
            model: "test".into(),
            monitor: "1".into(),
            language: "pt".into(),
        }
    }
    #[test]
    fn custom_endpoint_rejects_plaintext_remote_or_embedded_credentials() {
        for value in [
            "http://example.org",
            "https://user:password@example.org",
            "https://example.org?key=value",
            "https://example.org/#token",
            "file:///tmp/socket",
        ] {
            assert!(build(profile(value), None).is_none());
        }
        assert!(build(profile("http://127.0.0.1:11434/v1"), None).is_some());
    }
    #[test]
    fn a_bad_profile_cannot_replace_the_current_model() {
        let ok=c"{\"adapter\":\"ollama\",\"model\":\"test\",\"language\":\"pt\",\"monitor\":\"1\",\"endpoint\":\"http://localhost:11434\"}";
        unsafe {
            assert!(dd_settings_apply(ok.as_ptr(), std::ptr::null(), true));
            assert!(!dd_settings_apply(c"{}".as_ptr(), std::ptr::null(), true));
        }
        let mut text = "test".to_string();
        let mut request = CaptureRequest::default();
        prepare(&mut text, &mut request);
        assert_eq!(request.monitor_id.as_deref(), Some("1"));
        assert!(text.ends_with("Responda em português."));
        assert!(brain().is_some());
        assert!(unsafe { dd_settings_apply(std::ptr::null(), std::ptr::null(), true) });
        assert!(brain().is_none());
    }
}
