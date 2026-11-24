//! The meeting-note AI setting: which AI writes notes, its model, the IDUN
//! key, the per-provider consent, and the checks the settings page shows.

use crate::managers::agent_cli::{self, AgentCli, AgentCliStatus};
use crate::managers::idun::{IdunModels, IDUN_PROVIDER_ID};
use crate::managers::meeting_note;
use crate::managers::note_ai::{self, MeetingNoteProvider};
use crate::settings::{get_settings, update_settings, MASKED_API_KEY};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Emitter, Manager};

/// Tell the settings store to re-read: without this, a choice made here
/// never reaches the pages that follow it.
fn announce(app: &AppHandle, setting: &str) {
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({ "setting": setting }),
    );
}

/// Choose the AI that writes meeting notes. Dictation is not affected.
#[tauri::command]
#[specta::specta]
pub fn set_meeting_note_provider(app: AppHandle, provider: MeetingNoteProvider) {
    update_settings(&app, |settings| settings.meeting_note_provider = provider);
    announce(&app, "meeting_note_provider");
}

/// Pick the model for one meeting-note provider; an empty string returns to
/// the provider's default.
#[tauri::command]
#[specta::specta]
pub fn set_meeting_note_model(app: AppHandle, provider: MeetingNoteProvider, model: String) {
    let model = model.trim().to_string();
    update_settings(&app, |settings| {
        if model.is_empty() {
            settings.meeting_note_models.remove(provider.key());
        } else {
            settings
                .meeting_note_models
                .insert(provider.key().to_string(), model);
        }
    });
    announce(&app, "meeting_note_models");
}

/// Store the user's agreement to send meeting transcripts (text only) to a
/// cloud provider. Asked once per provider, the first time it is used.
#[tauri::command]
#[specta::specta]
pub fn grant_meeting_note_consent(app: AppHandle, provider: MeetingNoteProvider) {
    update_settings(&app, |settings| {
        if provider.is_cloud() && !settings.meeting_note_consents.contains(&provider) {
            settings.meeting_note_consents.push(provider);
        }
    });
    announce(&app, "meeting_note_consents");
}

/// Withdraw the agreement for a cloud provider: no transcript goes there
/// until the user agrees again.
#[tauri::command]
#[specta::specta]
pub fn revoke_meeting_note_consent(app: AppHandle, provider: MeetingNoteProvider) {
    update_settings(&app, |settings| {
        settings
            .meeting_note_consents
            .retain(|given| *given != provider);
    });
    announce(&app, "meeting_note_consents");
}

/// Store the user's IDUN API key. The masked placeholder the settings page
/// shows for a stored key is ignored, so an untouched field keeps the key;
/// an empty string clears it.
#[tauri::command]
#[specta::specta]
pub fn set_idun_api_key(app: AppHandle, api_key: String) {
    if api_key == MASKED_API_KEY {
        return;
    }
    let key = api_key.trim().to_string();
    update_settings(&app, |settings| {
        settings
            .meeting_note_api_keys
            .insert(IDUN_PROVIDER_ID.to_string(), key);
    });
    announce(&app, "meeting_note_api_keys");
}

/// Where the CLI was found and whether it is logged in.
#[tauri::command]
#[specta::specta]
pub async fn check_meeting_note_cli(cli: AgentCli) -> AgentCliStatus {
    tauri::async_runtime::spawn_blocking(move || {
        agent_cli::check_status(cli, &agent_cli::SystemRunner)
    })
    .await
    .unwrap_or(AgentCliStatus {
        path: None,
        logged_in: None,
    })
}

/// What "Local on this Mac" would use right now.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct LocalNoteAiStatus {
    /// The model a local server would write notes with, when one answers.
    pub model: Option<String>,
    /// Whether Apple Intelligence can write them instead.
    pub apple_intelligence: bool,
}

/// Probe the local options the way a note run would.
#[tauri::command]
#[specta::specta]
pub async fn check_local_meeting_note_ai(app: AppHandle) -> LocalNoteAiStatus {
    let mut settings = get_settings(&app);
    settings.meeting_note_provider = MeetingNoteProvider::Local;
    let resolved = note_ai::NoteAi::resolve(&settings, None).await.ok();
    let model = resolved.and_then(|ai| match ai.engine {
        note_ai::NoteEngine::Http { llm, .. } => Some(llm.model),
        _ => None,
    });
    LocalNoteAiStatus {
        model,
        apple_intelligence: note_ai::apple_intelligence_available(),
    }
}

/// IDUN's models with the recommended one first. Fails (with an English
/// detail for the log) when IDUN cannot be reached, which off the NTNU
/// network or VPN is the normal answer.
#[tauri::command]
#[specta::specta]
pub async fn get_idun_models(app: AppHandle) -> Result<IdunModels, String> {
    let key = get_settings(&app)
        .meeting_note_api_keys
        .get(IDUN_PROVIDER_ID)
        .cloned()
        .unwrap_or_default();
    if key.trim().is_empty() {
        return Err("no IDUN API key".to_string());
    }
    note_ai::idun_models(&key, app.path().app_data_dir().ok()).await
}

/// Whether a note is being written for the entry right now.
#[tauri::command]
#[specta::specta]
pub fn is_meeting_note_running(entry_id: i64) -> bool {
    meeting_note::is_running(entry_id)
}
