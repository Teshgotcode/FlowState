//! Notices that a call app has the microphone open, which is what a meeting
//! looks like from the outside.
//!
//! From macOS 14.2 CoreAudio lists its client processes, each with a bundle
//! id and whether it is capturing input (`cidre::core_audio::Process`, the
//! same objects Yogurt's mac helper reads). The watcher maps those bundle
//! ids onto a table of call apps ported from Yogurt (`detect.ts`, MIT, see
//! NOTICE) and offers to record only when one of them holds the mic, naming
//! it in the prompt. A browser on the mic is a possible meeting (Meet,
//! Teams or Zoom on the web) and is offered under its own name. Its window
//! title is never read with `osascript` (an Automation dialog from a
//! background poll); the auto-stop reads it through Accessibility, only
//! when FlowState already holds that grant, and otherwise does without.
//!
//! While a meeting records, the same list drives the auto-stop: a recording
//! that saw a call app on the mic stops by itself once that app has let go
//! of the mic and both tracks have been quiet for a minute (Yogurt's
//! `callGone`).
//!
//! On an older macOS, or when the list cannot be read, the watcher falls
//! back to the device-wide check: the default input device answers
//! `kAudioDevicePropertyDeviceIsRunningSomewhere` while any process records
//! from it, with no app identity.
//!
//! The probes are thin; the decisions are pure functions so they can be
//! tested without audio hardware.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How often the probe runs. Coarse on purpose: a meeting does not start in
/// the 200 ms between two ticks, and polling less keeps the CPU idle.
const POLL_INTERVAL: Duration = Duration::from_secs(4);
/// The device must stay busy this long before we say anything, so a short
/// voice memo in another app does not trigger the prompt.
const CONFIRM_AFTER: Duration = Duration::from_secs(12);
/// After a prompt is dismissed, stay quiet for this long.
const QUIET_AFTER_DISMISS: Duration = Duration::from_secs(30 * 60);

/// The key of a spell seen without app identity: the input device is busy,
/// by whom is unknown.
pub const BUSY_KEY: &str = "busy";

/// What the watcher remembers between ticks: the current spell (one key per
/// meeting source, see [`BUSY_KEY`]) and whether it was already offered.
#[derive(Clone, Debug, Default)]
pub struct Watch {
    /// The key of the spell under way, if one is.
    pub spell: Option<String>,
    /// The first tick of that spell.
    pub since: Option<Instant>,
    /// The spell was offered (or recorded) already: never ask twice for it.
    pub prompted: bool,
}

/// FlowState's own use of the microphone at one tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Own {
    /// A meeting is recording: whatever is on the mic is being captured.
    pub meeting: bool,
    /// A dictation take is recording.
    pub dictating: bool,
}

/// The outcome of one tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing to do.
    Idle,
    /// A new spell begins now under this key.
    Arm(String, Instant),
    /// Stay silent and keep the current spell.
    Hold,
    /// Show the prompt for the current spell.
    Prompt,
    /// Our own meeting covers this spell: count it as offered, so stopping
    /// the recording mid-call does not bring the prompt back for that call.
    Covered(String, Instant),
    /// The spell ended: forget it.
    Clear,
}

/// Decide what one tick means. `spell` is this tick's meeting source key
/// (`None` when nothing that looks like a meeting holds the mic) and
/// `dismissed` says whether that key was dismissed recently.
pub fn step(watch: &Watch, spell: Option<&str>, own: Own, dismissed: bool, now: Instant) -> Step {
    let Some(key) = spell else {
        return if watch.spell.is_some() {
            Step::Clear
        } else {
            Step::Idle
        };
    };
    let same_spell = watch.spell.as_deref() == Some(key);
    if own.meeting {
        return if same_spell && watch.prompted {
            Step::Hold
        } else {
            Step::Covered(key.to_string(), now)
        };
    }
    if !same_spell {
        // A dictation never starts a spell: without app identity the busy
        // device may be our own take.
        return if own.dictating {
            Step::Idle
        } else {
            Step::Arm(key.to_string(), now)
        };
    }
    if watch.prompted || dismissed || own.dictating {
        return Step::Hold;
    }
    match watch.since {
        Some(since) if now.duration_since(since) >= CONFIRM_AFTER => Step::Prompt,
        _ => Step::Hold,
    }
}

/// Apply a [`Step`] to the watcher's memory.
pub fn apply(watch: &mut Watch, step: &Step) {
    match step {
        Step::Idle | Step::Hold => {}
        Step::Arm(key, at) => {
            *watch = Watch {
                spell: Some(key.clone()),
                since: Some(*at),
                prompted: false,
            }
        }
        Step::Covered(key, at) => {
            if watch.spell.as_deref() != Some(key.as_str()) {
                watch.spell = Some(key.clone());
                watch.since = Some(*at);
            }
            watch.prompted = true;
        }
        Step::Prompt => watch.prompted = true,
        Step::Clear => *watch = Watch::default(),
    }
}

/// Prompts the user closed, by spell key, shared between the dismiss
/// command and the watcher thread.
#[derive(Default)]
pub struct Dismissals(Mutex<HashMap<String, Instant>>);

impl Dismissals {
    /// The prompt for `key` was closed at `now`: stay quiet about it for
    /// [`QUIET_AFTER_DISMISS`].
    pub fn dismiss(&self, key: &str, now: Instant) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, at| now.duration_since(*at) < QUIET_AFTER_DISMISS);
        map.insert(key.to_string(), now);
    }

    /// Whether `key` was dismissed within the quiet period.
    pub fn recent(&self, key: &str, now: Instant) -> bool {
        let map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key)
            .is_some_and(|at| now.duration_since(*at) < QUIET_AFTER_DISMISS)
    }
}

/// How long the call app must be off the mic before a recording may stop:
/// a new headset or a mute can let go of it for a moment (Yogurt's
/// `CALL_GONE_MS`).
const CALL_GONE: Duration = Duration::from_secs(4);
/// Both tracks must have been quiet this long too: a call app can release
/// the mic mid-conversation (Yogurt's `CALL_SILENCE_MS`).
const CALL_SILENCE: Duration = Duration::from_secs(60);

/// What the auto-stop remembers about the recording under way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallWatch {
    /// The recording this belongs to (its start, unix seconds).
    pub session: Option<i64>,
    /// A call app was on the mic during this recording.
    pub seen: bool,
    /// The first tick the call app was gone, while it still is.
    pub gone_since: Option<Instant>,
}

/// Should the recording stop by itself? Only one that saw a call app on
/// the mic, once that app has been gone for [`CALL_GONE`] and both tracks
/// have been quiet for [`CALL_SILENCE`]. A recording that never saw a call
/// (a lecture on the built-in mic) never stops. A new `session` starts
/// from scratch.
pub fn call_gone(
    watch: &mut CallWatch,
    session: i64,
    call_on_mic: bool,
    quiet_for: Duration,
    now: Instant,
) -> bool {
    if watch.session != Some(session) {
        *watch = CallWatch {
            session: Some(session),
            ..CallWatch::default()
        };
    }
    if call_on_mic {
        watch.seen = true;
        watch.gone_since = None;
        return false;
    }
    if !watch.seen {
        return false;
    }
    let gone = *watch.gone_since.get_or_insert(now);
    now.duration_since(gone) >= CALL_GONE && quiet_for >= CALL_SILENCE
}

/// Yogurt's `WEB_CALL` (`/\b(meet|teams|zoom)\b/i`): a window title that
/// names a web call.
pub fn web_call_title(title: &str) -> bool {
    title
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| ["meet", "teams", "zoom"].contains(&word.to_lowercase().as_str()))
}

/// The `meeting-detected` event's payload: which spell is offered (the key
/// the dismissal sends back) and the call app's name, when known.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Detected {
    pub key: String,
    pub app: Option<String>,
}

/* ---------- call apps (ported from Yogurt's detect.ts) ---------------------- */

/// An app that makes calls. Browsers count only as a possible meeting.
#[derive(Debug, PartialEq, Eq)]
pub struct CallApp {
    pub id: &'static str,
    pub name: &'static str,
    pub browser: bool,
}

const fn app(id: &'static str, name: &'static str) -> CallApp {
    CallApp {
        id,
        name,
        browser: false,
    }
}

const fn browser(id: &'static str, name: &'static str) -> CallApp {
    CallApp {
        id,
        name,
        browser: true,
    }
}

/// Yogurt's `MAC_APPS`: bundle ids of the call apps and the browsers.
const MAC_APPS: &[CallApp] = &[
    app("us.zoom.xos", "Zoom"),
    app("com.microsoft.teams", "Teams"),
    app("com.microsoft.teams2", "Teams"),
    app("com.cisco.webexmeetingsapp", "Webex"),
    app("Cisco-Systems.Spark", "Webex"),
    app("com.apple.FaceTime", "FaceTime"),
    app("com.tinyspeck.slackmacgap", "Slack"),
    app("com.hnc.Discord", "Discord"),
    app("net.whatsapp.WhatsApp", "WhatsApp"),
    app("WhatsApp", "WhatsApp"),
    browser("com.google.Chrome", "Chrome"),
    browser("company.thebrowser.Browser", "Arc"),
    browser("com.apple.Safari", "Safari"),
    browser("com.microsoft.edgemac", "Edge"),
    browser("org.mozilla.firefox", "Firefox"),
    browser("com.brave.Browser", "Brave"),
];

/// Yogurt's `MAC_HELPERS`: audio helpers whose bundle id is not a child of
/// their app's, mapped to the app. A helper counts only while that app runs.
const MAC_HELPERS: &[(&str, &str)] = &[
    ("us.zoom.CptHost", "us.zoom.xos"),
    ("com.apple.avconferenced", "com.apple.FaceTime"),
    ("WhatsApp-Helper", "WhatsApp"),
    ("org.mozilla.plugincontainer", "org.mozilla.firefox"),
    ("com.apple.WebKit.WebContent", "com.apple.Safari"),
    ("com.apple.WebKit.GPU", "com.apple.Safari"),
];

/// `id` is `base` or one of its children (`com.google.Chrome.helper`).
fn is_or_child_of(id: &str, base: &str) -> bool {
    id.strip_prefix(base)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// The call app an audio process's bundle id belongs to, if any.
pub fn call_app_of(bundle_id: &str) -> Option<&'static CallApp> {
    let id = MAC_HELPERS
        .iter()
        .find(|(helper, _)| is_or_child_of(bundle_id, helper))
        .map_or(bundle_id, |(_, owner)| owner);
    MAC_APPS.iter().find(|app| is_or_child_of(id, app.id))
}

/// One process capturing from the microphone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicHolder {
    pub bundle_id: String,
    pub pid: i32,
}

/// What holds the mic, as far as a meeting is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// The spell key: `app:<bundle id>`, or [`BUSY_KEY`] without identity.
    pub key: String,
    /// The call app's name for the prompt, when known.
    pub app: Option<String>,
    /// The call app, when known.
    pub call_app: Option<&'static CallApp>,
}

impl Source {
    fn busy() -> Self {
        Self {
            key: BUSY_KEY.to_string(),
            app: None,
            call_app: None,
        }
    }
}

/// The call apps among the mic holders, dedicated call apps before
/// browsers. A holder that is the app itself proves the app runs; a helper
/// or child process counts only while `running(app id)` says its app does.
pub fn call_apps_on_mic(
    holders: &[MicHolder],
    running: impl Fn(&str) -> bool,
) -> Vec<&'static CallApp> {
    let mut apps: Vec<&'static CallApp> = Vec::new();
    for holder in holders {
        let Some(app) = call_app_of(&holder.bundle_id) else {
            continue;
        };
        if holder.bundle_id != app.id && !running(app.id) {
            continue;
        }
        if !apps.contains(&app) {
            apps.push(app);
        }
    }
    apps.sort_by_key(|app| (app.browser, app.id));
    apps
}

/// The meeting source this tick: the first call app on the mic. `None`
/// means the process list was not available; the caller falls back to the
/// device-wide busy check.
pub fn source_of(apps: &[&'static CallApp]) -> Option<Source> {
    apps.first().map(|app| Source {
        key: format!("app:{}", app.id),
        app: Some(app.name.to_string()),
        call_app: Some(app),
    })
}

/// The processes capturing from any input device right now, FlowState
/// itself left out. `None` when this macOS has no process objects (before
/// 14.2) or the list cannot be read.
#[cfg(target_os = "macos")]
pub fn mic_holders() -> Option<Vec<MicHolder>> {
    let version = cidre::ns::ProcessInfo::current().os_version();
    if version.major < 14 || (version.major == 14 && version.minor < 2) {
        return None;
    }
    let own = std::process::id() as i32;
    let processes = cidre::core_audio::Process::list().ok()?;
    Some(
        processes
            .iter()
            .filter(|process| process.is_running_input().unwrap_or(false))
            .filter_map(|process| {
                let pid = process.pid().ok()?;
                if pid == own {
                    return None;
                }
                let bundle_id = process.bundle_id().ok()?.to_string();
                (!bundle_id.is_empty()).then_some(MicHolder { bundle_id, pid })
            })
            .collect(),
    )
}

#[cfg(not(target_os = "macos"))]
pub fn mic_holders() -> Option<Vec<MicHolder>> {
    None
}

/// Whether an app with this bundle id is running (NSRunningApplication).
#[cfg(target_os = "macos")]
pub fn app_is_running(bundle_id: &str) -> bool {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        bundle_id,
    ));
    apps.count() > 0
}

#[cfg(not(target_os = "macos"))]
pub fn app_is_running(_bundle_id: &str) -> bool {
    false
}

/// The focused window's title of the running app with this bundle id,
/// read through Accessibility. `None` unless FlowState already holds the
/// Accessibility grant (never asks for it: an ad-hoc signed build loses it
/// on every install, so `None` is the normal case), and on any failure.
#[cfg(target_os = "macos")]
fn focused_window_title(bundle_id: &str) -> Option<String> {
    use cidre::{arc, ax};
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    if !ax::is_process_trusted() {
        return None;
    }
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        bundle_id,
    ));
    let pid = apps.firstObject()?.processIdentifier();
    let app = ax::UiElement::with_app_pid(pid);
    // A hung browser must not hold the watcher for AX's default 6 s.
    let _ = app.set_messaging_timeout(Duration::from_millis(500));
    let window = app.attr_value(ax::attr::focused_window()).ok()?;
    if window.get_type_id() != ax::UiElement::type_id() {
        return None;
    }
    // SAFETY: the type id says this CF object is an AXUIElement, and both
    // are retained CF pointers of the same layout.
    let window: arc::R<ax::UiElement> = unsafe { std::mem::transmute(window) };
    let _ = window.set_messaging_timeout(Duration::from_millis(500));
    let title = window.attr_value(ax::attr::title()).ok()?;
    title.try_as_string().map(|title| title.to_string())
}

#[cfg(not(target_os = "macos"))]
fn focused_window_title(_bundle_id: &str) -> Option<String> {
    None
}

/// Whether a call app this tick is a real call: a dedicated call app always,
/// a browser only when its front window names a web call.
fn is_call(app: &CallApp) -> bool {
    !app.browser || focused_window_title(app.id).is_some_and(|title| web_call_title(&title))
}

/// One tick's reading of the mic: the meeting source to offer, and whether
/// a confirmed call holds the mic (for the auto-stop; asked only while a
/// meeting records, since it may read a browser's title).
struct Probe {
    source: Option<Source>,
    call_on_mic: bool,
}

/// Read the mic once: a call app on it, or without the process list, any
/// busy input device (which never counts as a confirmed call).
fn probe(recording: bool) -> Probe {
    match mic_holders() {
        Some(holders) => {
            let apps = call_apps_on_mic(&holders, app_is_running);
            Probe {
                call_on_mic: recording && apps.iter().any(|app| is_call(app)),
                source: source_of(&apps),
            }
        }
        None => Probe {
            source: input_device_is_busy().then(Source::busy),
            call_on_mic: false,
        },
    }
}

/// The auto-stop's tick while a meeting records: stop it on the main
/// thread (the stop touches windows) through the stop button's own path.
fn auto_stop_tick(app: &tauri::AppHandle, calls: &mut CallWatch, call_on_mic: bool, now: Instant) {
    use crate::managers::meeting::{MeetingManager, MeetingStatus};
    use std::sync::Arc;
    use tauri::Manager;
    let Some(meetings) = app.try_state::<Arc<MeetingManager>>() else {
        return;
    };
    let (MeetingStatus::Recording { started_at, .. }, Some(quiet)) =
        (meetings.status(), meetings.quiet_for(now))
    else {
        *calls = CallWatch::default();
        return;
    };
    if !call_gone(calls, started_at, call_on_mic, quiet, now) {
        return;
    }
    // Never in the middle of a dictation take's own stop; the next tick
    // asks again.
    if !crate::settings::get_settings(app).meeting_auto_stop
        || crate::tray::dictation_in_progress(app)
    {
        return;
    }
    log::info!(
        "The call app left the mic and both tracks were quiet for {}s; stopping the meeting",
        quiet.as_secs()
    );
    // Asked once per recording: whatever happens, this one is handled.
    calls.seen = false;
    let handle = app.clone();
    let dispatched = app.run_on_main_thread(move || {
        let meetings = handle.state::<Arc<MeetingManager>>();
        match meetings.stop_if_recording() {
            Ok(Some(stopped)) => log::info!(
                "Meeting stopped by itself after {}s; history entry {:?}",
                stopped.duration_secs,
                stopped.entry_id
            ),
            Ok(None) => log::debug!("The meeting was already stopped"),
            Err(e) => log::error!("The automatic meeting stop failed: {e}"),
        }
    });
    if let Err(e) = dispatched {
        log::error!("Could not reach the main thread to stop the meeting: {e}");
    }
}

/// Whether the default input device is in use by any process right now.
/// Returns false when the property cannot be read, so a broken probe is quiet
/// rather than noisy.
#[cfg(target_os = "macos")]
pub fn input_device_is_busy() -> bool {
    use std::ptr::NonNull;

    use objc2_core_audio::{
        kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioHardwarePropertyDefaultInputDevice,
        kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal as Scope,
        AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
        AudioObjectPropertyScope,
    };

    // kAudioObjectSystemObject: the system-wide object every property hangs off.
    const SYSTEM_OBJECT: AudioObjectID = 1;

    let mut device: AudioObjectID = 0;
    let mut size = std::mem::size_of::<AudioObjectID>() as u32;
    let mut device_address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDefaultInputDevice,
        mScope: Scope,
        mElement: kAudioObjectPropertyElementMain,
    };
    // SAFETY: address and out-pointer are valid for one call; the sizes match.
    let status = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM_OBJECT,
            NonNull::from(&mut device_address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    };
    if status != 0 || device == 0 {
        return false;
    }

    let mut running: u32 = 0;
    let mut running_size = std::mem::size_of::<u32>() as u32;
    let mut running_address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyDeviceIsRunningSomewhere,
        mScope: Scope,
        mElement: kAudioObjectPropertyElementMain,
    };
    // SAFETY: same contract as above; the device answers a u32 for this selector.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&mut running_address),
            0,
            std::ptr::null(),
            NonNull::from(&mut running_size),
            NonNull::from(&mut running).cast(),
        )
    };
    status == 0 && running != 0
}

#[cfg(not(target_os = "macos"))]
pub fn input_device_is_busy() -> bool {
    false
}

/// FlowState's own use of the microphone right now. The meeting manager is
/// managed as `Arc<MeetingManager>` (its constructor returns one); asking
/// for the bare type always answered "not recording".
pub fn own_capture(app: &tauri::AppHandle) -> Own {
    use crate::managers::meeting::MeetingManager;
    use std::sync::Arc;
    use tauri::Manager;
    let meeting = app
        .try_state::<Arc<MeetingManager>>()
        .is_some_and(|manager| manager.is_recording());
    // The recorder is busy for a meeting too; only the rest is a dictation.
    let dictating = !meeting
        && app
            .try_state::<Arc<crate::managers::audio::AudioRecordingManager>>()
            .is_some_and(|manager| manager.is_recording());
    Own { meeting, dictating }
}

/// Poll the probe forever and call `on_prompt` once per confirmed spell.
/// A spell ends when the device goes quiet, so the next meeting is offered
/// again; a dismissed one stays quiet for [`QUIET_AFTER_DISMISS`].
pub fn watch_forever<F>(app: tauri::AppHandle, mut on_prompt: F)
where
    F: FnMut(Detected),
{
    use tauri::Manager;
    let mut watch = Watch::default();
    let mut calls = CallWatch::default();
    loop {
        let now = Instant::now();
        let own = own_capture(&app);
        // The probe calls AppKit and CoreAudio from this plain thread,
        // which has no autorelease pool of its own: without one, whatever
        // they autorelease would pile up for as long as the app runs.
        #[cfg(target_os = "macos")]
        let Probe {
            source,
            call_on_mic,
        } = objc2::rc::autoreleasepool(|_| probe(own.meeting));
        #[cfg(not(target_os = "macos"))]
        let Probe {
            source,
            call_on_mic,
        } = probe(own.meeting);
        if own.meeting {
            auto_stop_tick(&app, &mut calls, call_on_mic, now);
        } else {
            calls = CallWatch::default();
        }
        let spell = source.as_ref().map(|source| source.key.as_str());
        let dismissed = spell.is_some_and(|key| {
            app.try_state::<Dismissals>()
                .is_some_and(|d| d.recent(key, now))
        });
        let next = step(&watch, spell, own, dismissed, now);
        apply(&mut watch, &next);
        if next == Step::Prompt {
            if let Some(source) = source {
                on_prompt(Detected {
                    key: source.key,
                    app: source.app,
                });
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_answers_without_panicking() {
        // Runs the real CoreAudio query on this machine: no assertion on the
        // value, only that the unsafe block is sound and returns.
        let _ = input_device_is_busy();
    }

    /// Run `ticks` (seconds from the start, the spell key that tick) through
    /// the watcher and return the seconds at which it prompted.
    fn prompts_at(ticks: &[(u64, Option<&str>, Own)], dismissals: &Dismissals) -> Vec<u64> {
        let start = Instant::now();
        let mut watch = Watch::default();
        let mut out = Vec::new();
        for (secs, spell, own) in ticks {
            let now = start + Duration::from_secs(*secs);
            let dismissed = spell.is_some_and(|key| dismissals.recent(key, now));
            let next = step(&watch, *spell, *own, dismissed, now);
            apply(&mut watch, &next);
            if next == Step::Prompt {
                out.push(*secs);
            }
        }
        out
    }

    const NONE: Own = Own {
        meeting: false,
        dictating: false,
    };
    const MEETING: Own = Own {
        meeting: true,
        dictating: false,
    };
    const DICTATING: Own = Own {
        meeting: false,
        dictating: true,
    };

    #[test]
    fn the_process_list_answers_without_panicking() {
        // The real CoreAudio list on this machine; no assertion on its
        // contents, only that the probe is sound and leaves us out.
        if let Some(holders) = mic_holders() {
            let own = std::process::id() as i32;
            assert!(holders.iter().all(|holder| holder.pid != own));
        }
    }

    fn holder(bundle_id: &str) -> MicHolder {
        MicHolder {
            bundle_id: bundle_id.to_string(),
            pid: 1,
        }
    }

    #[test]
    fn call_apps_are_known_by_bundle_id_and_child_ids() {
        assert_eq!(call_app_of("us.zoom.xos").map(|a| a.name), Some("Zoom"));
        assert_eq!(
            call_app_of("com.microsoft.teams2").map(|a| a.name),
            Some("Teams")
        );
        // A child process of a browser is that browser.
        let chrome = call_app_of("com.google.Chrome.helper").expect("Chrome's helper");
        assert_eq!(chrome.name, "Chrome");
        assert!(chrome.browser);
        // Helpers outside the app's id map through the table.
        assert_eq!(
            call_app_of("us.zoom.CptHost").map(|a| a.id),
            Some("us.zoom.xos")
        );
        assert_eq!(
            call_app_of("com.apple.WebKit.GPU").map(|a| a.id),
            Some("com.apple.Safari")
        );
        // A prefix that is not a child is not the app.
        assert_eq!(call_app_of("us.zoom.xosx"), None);
        assert_eq!(call_app_of("com.apple.VoiceMemos"), None);
    }

    #[test]
    fn only_a_call_app_on_the_mic_is_a_meeting() {
        let nothing_runs = |_: &str| false;
        // A voice memo or a dictation app holding the mic: no prompt.
        let apps = call_apps_on_mic(&[holder("com.apple.VoiceMemos")], nothing_runs);
        assert_eq!(source_of(&apps), None);
        // Zoom itself proves it runs.
        let apps = call_apps_on_mic(&[holder("us.zoom.xos")], nothing_runs);
        let source = source_of(&apps).expect("Zoom is a meeting");
        assert_eq!(source.key, "app:us.zoom.xos");
        assert_eq!(source.app.as_deref(), Some("Zoom"));
    }

    #[test]
    fn a_helper_counts_only_while_its_app_runs() {
        let holders = [holder("com.apple.avconferenced")];
        assert!(call_apps_on_mic(&holders, |_| false).is_empty());
        let apps = call_apps_on_mic(&holders, |id| id == "com.apple.FaceTime");
        assert_eq!(apps.first().map(|a| a.name), Some("FaceTime"));
    }

    #[test]
    fn a_call_app_wins_over_a_browser() {
        let holders = [
            holder("com.google.Chrome.helper"),
            holder("com.hnc.Discord"),
        ];
        let apps = call_apps_on_mic(&holders, |_| true);
        assert_eq!(
            apps.iter().map(|a| a.name).collect::<Vec<_>>(),
            vec!["Discord", "Chrome"]
        );
        // A browser alone is a possible meeting, offered under its name.
        let apps = call_apps_on_mic(&[holder("com.google.Chrome.helper")], |_| true);
        assert_eq!(
            source_of(&apps).and_then(|s| s.app).as_deref(),
            Some("Chrome")
        );
    }

    #[test]
    fn web_call_titles_are_recognised() {
        assert!(web_call_title("Meet - abc-defg-hij"));
        assert!(web_call_title("Chat | Microsoft Teams"));
        assert!(web_call_title("ZOOM Cloud Meeting"));
        // Whole words only, as Yogurt's \b.
        assert!(!web_call_title("Meeting notes - Google Docs"));
        assert!(!web_call_title("Zoomed out map"));
        assert!(!web_call_title(""));
    }

    /// Ticks every 4 s from `start`: (call on the mic, quiet for) per tick.
    /// Returns the second at which the recording would stop.
    fn stops_at(ticks: &[(bool, u64)]) -> Option<u64> {
        let start = Instant::now();
        let mut calls = CallWatch::default();
        ticks.iter().enumerate().find_map(|(i, (call, quiet))| {
            let secs = i as u64 * 4;
            call_gone(
                &mut calls,
                1,
                *call,
                Duration::from_secs(*quiet),
                start + Duration::from_secs(secs),
            )
            .then_some(secs)
        })
    }

    #[test]
    fn a_call_that_ended_stops_after_the_grace_and_the_quiet_minute() {
        // The call holds the mic, then lets go; the room went quiet at 0 s.
        let mut ticks = vec![(true, 0); 3];
        ticks.extend((3..30).map(|i| (false, i * 4)));
        // Gone since 12 s, grace passed at 16 s, but the quiet minute only
        // at 60 s.
        assert_eq!(stops_at(&ticks), Some(60));
    }

    #[test]
    fn a_recording_that_never_saw_a_call_never_stops() {
        let ticks: Vec<_> = (0..40).map(|i| (false, i * 4)).collect();
        assert_eq!(stops_at(&ticks), None);
    }

    #[test]
    fn the_call_coming_back_inside_the_grace_holds() {
        // Quiet for long, the app lets go for one tick and comes back.
        let ticks = [(true, 120), (false, 124), (true, 128), (true, 132)];
        assert_eq!(stops_at(&ticks), None);
    }

    #[test]
    fn talk_after_the_call_keeps_recording() {
        // The app is gone, but the room keeps talking: never quiet a minute.
        let mut ticks = vec![(true, 0)];
        ticks.extend((1..40).map(|_| (false, 10)));
        assert_eq!(stops_at(&ticks), None);
    }

    #[test]
    fn the_quiet_minute_is_inclusive() {
        let ticks = [(true, 0), (false, 59), (false, 59), (false, 60)];
        assert_eq!(stops_at(&ticks), Some(12));
    }

    #[test]
    fn a_new_recording_forgets_the_last_call() {
        let start = Instant::now();
        let mut calls = CallWatch::default();
        assert!(!call_gone(&mut calls, 1, true, Duration::ZERO, start));
        // The next recording never saw a call: no stop, however quiet.
        let later = start + Duration::from_secs(600);
        assert!(!call_gone(
            &mut calls,
            2,
            false,
            Duration::from_secs(600),
            later
        ));
        assert!(!call_gone(
            &mut calls,
            2,
            false,
            Duration::from_secs(700),
            later + Duration::from_secs(100)
        ));
    }

    #[test]
    fn a_short_blip_in_another_app_never_prompts() {
        let ticks = [
            (0, Some(BUSY_KEY), NONE),
            (4, Some(BUSY_KEY), NONE),
            (8, None, NONE),
        ];
        assert!(prompts_at(&ticks, &Dismissals::default()).is_empty());
    }

    #[test]
    fn a_confirmed_spell_prompts_once() {
        let ticks: Vec<_> = (0..20).map(|i| (i * 4, Some(BUSY_KEY), NONE)).collect();
        assert_eq!(prompts_at(&ticks, &Dismissals::default()), vec![12]);
    }

    #[test]
    fn the_next_meeting_is_offered_again() {
        // The first spell ends (the device goes quiet); a later one is a new
        // meeting and gets its own prompt. This used to be once per launch.
        let mut ticks: Vec<_> = (0..5).map(|i| (i * 4, Some(BUSY_KEY), NONE)).collect();
        ticks.push((20, None, NONE));
        ticks.extend((0..5).map(|i| (100 + i * 4, Some(BUSY_KEY), NONE)));
        assert_eq!(prompts_at(&ticks, &Dismissals::default()), vec![12, 112]);
    }

    #[test]
    fn a_dismissal_keeps_it_quiet_for_half_an_hour() {
        let dismissals = Dismissals::default();
        let start = Instant::now();
        dismissals.dismiss(BUSY_KEY, start);
        assert!(dismissals.recent(BUSY_KEY, start + Duration::from_secs(60)));
        assert!(!dismissals.recent(BUSY_KEY, start + QUIET_AFTER_DISMISS));
        let ticks: Vec<_> = (0..5).map(|i| (i * 4, Some(BUSY_KEY), NONE)).collect();
        assert!(prompts_at(&ticks, &dismissals).is_empty());
    }

    #[test]
    fn our_own_meeting_counts_as_the_offer() {
        // Recording the call covers it; after a manual stop mid-call the
        // prompt does not come back for the same spell.
        let mut ticks: Vec<_> = (0..5).map(|i| (i * 4, Some(BUSY_KEY), MEETING)).collect();
        ticks.extend((5..10).map(|i| (i * 4, Some(BUSY_KEY), NONE)));
        assert!(prompts_at(&ticks, &Dismissals::default()).is_empty());
    }

    #[test]
    fn a_dictation_never_starts_a_spell() {
        let ticks: Vec<_> = (0..6).map(|i| (i * 4, Some(BUSY_KEY), DICTATING)).collect();
        assert!(prompts_at(&ticks, &Dismissals::default()).is_empty());
    }
}
