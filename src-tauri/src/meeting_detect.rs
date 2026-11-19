//! Notices that a call app has the microphone open, which is what a meeting
//! looks like from the outside.
//!
//! From macOS 14.2 CoreAudio lists its client processes, each with a bundle
//! id and whether it is capturing input (`cidre::core_audio::Process`, the
//! same objects Yogurt's mac helper reads). The watcher maps those bundle
//! ids onto a table of call apps ported from Yogurt (`detect.ts`, MIT, see
//! NOTICE) and offers to record only when one of them holds the mic, naming
//! it in the prompt. A browser on the mic is a possible meeting (Meet,
//! Teams or Zoom on the web) and is offered under its own name; nothing
//! here reads its window title (an `osascript` read would raise an
//! Automation dialog from a background poll).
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

/// This tick's meeting source: a call app on the mic, or without the
/// process list, any busy input device.
fn probe_source() -> Option<Source> {
    match mic_holders() {
        Some(holders) => source_of(&call_apps_on_mic(&holders, app_is_running)),
        None => input_device_is_busy().then(Source::busy),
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
    loop {
        let now = Instant::now();
        let source = probe_source();
        let spell = source.as_ref().map(|source| source.key.as_str());
        let own = own_capture(&app);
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
