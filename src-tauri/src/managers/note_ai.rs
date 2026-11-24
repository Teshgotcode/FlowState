//! Which AI writes meeting notes (and answers questions about a meeting).
//!
//! This is its own setting, apart from dictation post-processing: dictation
//! keeps running wherever the user set it up, and the meeting note goes to
//! the choice made here.
//!
//! * Claude Code or Codex: the CLI the user already has, logged in with their
//!   own subscription ([`agent_cli`]). Huge context, so one call reads the
//!   whole meeting.
//! * Local on this Mac: Ollama or LM Studio on localhost, or Apple
//!   Intelligence where macOS offers it. Only for meeting notes; nothing
//!   leaves the machine.
//! * NTNU IDUN: the university's service with the user's own key ([`idun`]).
//!
//! The three cloud choices send the transcript (text, never audio) off the
//! machine, so each needs the user's consent once; [`gate`] refuses a run
//! until that consent is stored.

use crate::llm_client;
use crate::managers::agent_cli::{self, AgentCli, CliError, ProcessRunner};
use crate::managers::idun;
use crate::managers::meeting_note::{is_local_llm_endpoint, MeetingNoteFailure, NoteLlm};
use crate::settings::{AppSettings, PostProcessApiFormat, PostProcessProvider};
use log::info;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The AI meeting notes are written with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum MeetingNoteProvider {
    /// Nothing chosen yet: meetings are saved with their transcript, and the
    /// window asks the user to pick an AI for the note.
    #[default]
    None,
    ClaudeCode,
    Codex,
    /// Ollama, LM Studio or Apple Intelligence on this machine.
    Local,
    Idun,
}

impl MeetingNoteProvider {
    /// Whether the transcript leaves the machine with this choice.
    pub fn is_cloud(self) -> bool {
        matches!(
            self,
            MeetingNoteProvider::ClaudeCode
                | MeetingNoteProvider::Codex
                | MeetingNoteProvider::Idun
        )
    }

    /// The key of this provider in `meeting_note_models`.
    pub fn key(self) -> &'static str {
        match self {
            MeetingNoteProvider::None => "none",
            MeetingNoteProvider::ClaudeCode => "claude_code",
            MeetingNoteProvider::Codex => "codex",
            MeetingNoteProvider::Local => "local",
            MeetingNoteProvider::Idun => "idun",
        }
    }

    fn cli(self) -> Option<AgentCli> {
        match self {
            MeetingNoteProvider::ClaudeCode => Some(AgentCli::ClaudeCode),
            MeetingNoteProvider::Codex => Some(AgentCli::Codex),
            _ => None,
        }
    }
}

/// The model the user picked for `provider`; empty means the provider's own
/// default (the CLI's default, IDUN's recommended model, the first local one).
pub fn chosen_model(settings: &AppSettings, provider: MeetingNoteProvider) -> String {
    settings
        .meeting_note_models
        .get(provider.key())
        .map(|model| model.trim().to_string())
        .unwrap_or_default()
}

/// The checks that need no machine or network: something is chosen, a cloud
/// choice has the user's consent, IDUN has a key. Returns the provider when
/// a run may go ahead.
pub fn gate(settings: &AppSettings) -> Result<MeetingNoteProvider, MeetingNoteFailure> {
    let provider = settings.meeting_note_provider;
    if provider == MeetingNoteProvider::None {
        return Err(MeetingNoteFailure::NoProvider);
    }
    if provider.is_cloud() && !settings.meeting_note_consents.contains(&provider) {
        return Err(MeetingNoteFailure::ConsentRequired);
    }
    if provider == MeetingNoteProvider::Idun
        && settings
            .meeting_note_api_keys
            .get(idun::IDUN_PROVIDER_ID)
            .is_none_or(|key| key.trim().is_empty())
    {
        return Err(MeetingNoteFailure::NoApiKey);
    }
    Ok(provider)
}

/* ---------- the engine one run talks to ----------------------------------- */

/// How a resolved run reaches its model.
#[derive(Clone)]
pub(crate) enum NoteEngine {
    /// An OpenAI-compatible endpoint: a local server, or IDUN (`idun` set:
    /// calls are serialized and a 429 is retried).
    Http { llm: NoteLlm, idun: bool },
    /// A logged-in agent CLI.
    Cli {
        cli: AgentCli,
        program: PathBuf,
        path_env: String,
        model: String,
        runner: Arc<dyn ProcessRunner>,
    },
    /// Apple's on-device model (macOS 26 with Apple Intelligence on).
    AppleIntelligence,
}

/// A run's resolved AI: who it is (for the note's label), how to reach it,
/// and how much transcript one call may carry.
#[derive(Clone)]
pub(crate) struct NoteAi {
    pub provider: MeetingNoteProvider,
    pub engine: NoteEngine,
    /// The model name for the note's label; empty for a CLI's default.
    pub model: String,
}

/// Characters of transcript per call for an engine. The CLIs' models read a
/// whole meeting at once; IDUN's models have long contexts but a 429-prone
/// shared service, so a few large calls; local models get small chunks.
pub(crate) fn chunk_target(engine: &NoteEngine, small: usize) -> usize {
    match engine {
        NoteEngine::Cli { .. } => 400_000,
        NoteEngine::Http { idun: true, .. } => 60_000,
        _ => small,
    }
}

/// Whether one call sees the whole meeting even for a long one.
pub(crate) fn reads_whole_meeting(engine: &NoteEngine) -> bool {
    matches!(
        engine,
        NoteEngine::Cli { .. } | NoteEngine::Http { idun: true, .. }
    )
}

/// Per-request timeout for HTTP engines: IDUN's long calls need more than
/// the client's default minute.
fn http_timeout(idun: bool) -> Option<Duration> {
    idun.then(|| Duration::from_secs(10 * 60))
}

impl NoteAi {
    /// Resolve the run's AI from the settings: the [`gate`], then the
    /// machine (is the CLI there, what serves locally) and, for IDUN, the
    /// model list.
    pub(crate) async fn resolve(
        settings: &AppSettings,
        app_data: Option<PathBuf>,
    ) -> Result<Self, MeetingNoteFailure> {
        let provider = gate(settings)?;
        let model = chosen_model(settings, provider);
        match provider {
            MeetingNoteProvider::ClaudeCode | MeetingNoteProvider::Codex => {
                let cli = provider.cli().expect("a CLI provider");
                let program = tauri::async_runtime::spawn_blocking(move || {
                    agent_cli::discover(cli, &agent_cli::SystemDiscovery)
                })
                .await
                .ok()
                .flatten()
                .ok_or(MeetingNoteFailure::NotInstalled)?;
                let path_env = agent_cli::child_path(Some(&program));
                Ok(NoteAi {
                    provider,
                    engine: NoteEngine::Cli {
                        cli,
                        program,
                        path_env,
                        model: model.clone(),
                        runner: Arc::new(agent_cli::SystemRunner),
                    },
                    model,
                })
            }
            MeetingNoteProvider::Idun => {
                let api_key = settings
                    .meeting_note_api_keys
                    .get(idun::IDUN_PROVIDER_ID)
                    .cloned()
                    .unwrap_or_default();
                let model = if model.is_empty() {
                    recommended_idun_model(&api_key, app_data).await?
                } else {
                    model
                };
                Ok(NoteAi {
                    provider,
                    engine: NoteEngine::Http {
                        llm: NoteLlm {
                            provider: idun::provider(),
                            model: model.clone(),
                            api_key,
                            disable_reasoning: false,
                        },
                        idun: true,
                    },
                    model,
                })
            }
            MeetingNoteProvider::Local => resolve_local(settings, &model).await,
            MeetingNoteProvider::None => Err(MeetingNoteFailure::NoProvider),
        }
    }

    /// An HTTP engine around a fixed endpoint, for tests of the pipelines.
    #[cfg(test)]
    pub(crate) fn http(llm: NoteLlm) -> Self {
        NoteAi {
            provider: MeetingNoteProvider::Local,
            model: llm.model.clone(),
            engine: NoteEngine::Http { llm, idun: false },
        }
    }
}

async fn recommended_idun_model(
    api_key: &str,
    app_data: Option<PathBuf>,
) -> Result<String, MeetingNoteFailure> {
    let models = idun_models(api_key, app_data).await.map_err(|detail| {
        info!("IDUN model list failed: {detail}");
        if detail.contains("401") || detail.contains("403") {
            MeetingNoteFailure::NoApiKey
        } else {
            MeetingNoteFailure::LlmUnreachable
        }
    })?;
    models.recommended.ok_or(MeetingNoteFailure::NoModel)
}

/// IDUN's models, ranked, with the recommended one first.
pub async fn idun_models(
    api_key: &str,
    app_data: Option<PathBuf>,
) -> Result<idun::IdunModels, String> {
    let available = llm_client::fetch_models(&idun::provider(), api_key.to_string()).await?;
    let cache = app_data
        .unwrap_or_else(std::env::temp_dir)
        .join("idun-models-cache.json");
    let ranking = idun::ranking(&cache).await;
    Ok(idun::rank_models(&available, &ranking))
}

/* ---------- local: Ollama, LM Studio, Apple Intelligence ------------------ */

/// The local servers probed, in order.
const LOCAL_ENDPOINTS: &[(&str, &str)] = &[
    ("ollama", "http://localhost:11434/v1"),
    ("lmstudio", "http://localhost:1234/v1"),
];

fn local_provider(id: &str, base_url: &str) -> PostProcessProvider {
    PostProcessProvider {
        id: id.to_string(),
        label: id.to_string(),
        base_url: base_url.to_string(),
        allow_base_url_edit: false,
        models_endpoint: Some("/models".to_string()),
        supports_structured_output: true,
        api_format: PostProcessApiFormat::OpenAi,
    }
}

/// The model a local server should use: the user's pick when the server
/// has it, else its first chat model.
pub(crate) fn pick_local_model(available: &[String], wanted: &str) -> Option<String> {
    if !wanted.is_empty() && available.iter().any(|model| model == wanted) {
        return Some(wanted.to_string());
    }
    available
        .iter()
        .find(|model| {
            let lower = model.to_lowercase();
            !lower.contains("embed") && !lower.contains("whisper")
        })
        .cloned()
}

/// What serves notes locally: a probed server with a model, then the
/// user's own local post-processing endpoint (a server on another port),
/// then Apple Intelligence. `None` when nothing does.
async fn resolve_local(settings: &AppSettings, wanted: &str) -> Result<NoteAi, MeetingNoteFailure> {
    let mut candidates: Vec<PostProcessProvider> = LOCAL_ENDPOINTS
        .iter()
        .map(|(id, url)| local_provider(id, url))
        .collect();
    if let Some(custom) = settings.active_post_process_provider().filter(|p| {
        p.api_format == PostProcessApiFormat::OpenAi && is_local_llm_endpoint(&p.base_url)
    }) {
        if !candidates.iter().any(|c| c.base_url == custom.base_url) {
            candidates.push(custom.clone());
        }
    }
    for provider in candidates {
        let probe = tokio::time::timeout(
            Duration::from_secs(3),
            llm_client::fetch_models(&provider, String::new()),
        )
        .await;
        let Ok(Ok(models)) = probe else {
            continue;
        };
        if let Some(model) = pick_local_model(&models, wanted) {
            info!("Local meeting notes use '{model}' at {}", provider.id);
            return Ok(NoteAi {
                provider: MeetingNoteProvider::Local,
                engine: NoteEngine::Http {
                    llm: NoteLlm {
                        disable_reasoning: true,
                        provider,
                        model: model.clone(),
                        api_key: String::new(),
                    },
                    idun: false,
                },
                model,
            });
        }
    }
    if apple_intelligence_available() {
        return Ok(NoteAi {
            provider: MeetingNoteProvider::Local,
            engine: NoteEngine::AppleIntelligence,
            model: "Apple Intelligence".to_string(),
        });
    }
    Err(MeetingNoteFailure::NoLocalLlm)
}

pub fn apple_intelligence_available() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        crate::apple_intelligence::check_apple_intelligence_availability()
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        false
    }
}

/* ---------- one call ------------------------------------------------------- */

/// Why one call produced no text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EngineError {
    Cancelled,
    Unreachable(String),
    NotInstalled,
    NotLoggedIn,
    RateLimited,
    TimedOut,
    Failed(String),
}

impl EngineError {
    /// The note's failure reason for this error.
    pub(crate) fn note_failure(&self) -> MeetingNoteFailure {
        match self {
            EngineError::Cancelled => MeetingNoteFailure::Cancelled,
            EngineError::Unreachable(_) => MeetingNoteFailure::LlmUnreachable,
            EngineError::NotInstalled => MeetingNoteFailure::NotInstalled,
            EngineError::NotLoggedIn => MeetingNoteFailure::NotLoggedIn,
            EngineError::RateLimited => MeetingNoteFailure::RateLimited,
            EngineError::TimedOut => MeetingNoteFailure::TimedOut,
            EngineError::Failed(_) => MeetingNoteFailure::InvalidResponse,
        }
    }

    pub(crate) fn detail(&self) -> Option<String> {
        match self {
            EngineError::Unreachable(detail) | EngineError::Failed(detail) => Some(detail.clone()),
            _ => None,
        }
    }
}

impl From<CliError> for EngineError {
    fn from(error: CliError) -> Self {
        match error {
            CliError::NotInstalled => EngineError::NotInstalled,
            CliError::NotLoggedIn => EngineError::NotLoggedIn,
            CliError::RateLimited(_) => EngineError::RateLimited,
            CliError::TimedOut => EngineError::TimedOut,
            CliError::Cancelled => EngineError::Cancelled,
            CliError::Failed(detail) => EngineError::Failed(detail),
        }
    }
}

/// One call to the run's AI: `system` instructions, `user` content, and
/// the JSON `schema` the answer must follow. Engines with structured output
/// get the schema; the others get `json_only` appended to the prompt. Stops
/// with [`EngineError::Cancelled`] as soon as `cancelled` is set.
pub(crate) async fn complete_json(
    ai: &NoteAi,
    system: &str,
    user: String,
    schema: serde_json::Value,
    json_only: &str,
    cancelled: &Arc<AtomicBool>,
) -> Result<String, EngineError> {
    match &ai.engine {
        NoteEngine::Http { llm, idun: false } => {
            complete_http(llm, system, user, schema, json_only, cancelled, None).await
        }
        NoteEngine::Http { llm, idun: true } => {
            // The whole structured-then-fallback exchange is one turn on the
            // IDUN lock; only a 429 inside it is retried.
            let call = || {
                complete_http(
                    llm,
                    system,
                    user.clone(),
                    schema.clone(),
                    json_only,
                    cancelled,
                    http_timeout(true),
                )
            };
            let busy = |error: &EngineError| matches!(error, EngineError::Unreachable(detail) if idun::is_rate_limited(detail));
            match idun::serialized_with_backoff(call, busy, cancelled, idun::SECOND).await {
                None => Err(EngineError::Cancelled),
                Some(Err(error)) if busy(&error) => Err(EngineError::RateLimited),
                Some(other) => other,
            }
        }
        NoteEngine::Cli {
            cli,
            program,
            path_env,
            model,
            runner,
        } => {
            let (cli, program, path_env, model, runner) = (
                *cli,
                program.clone(),
                path_env.clone(),
                model.clone(),
                Arc::clone(runner),
            );
            let system = system.to_string();
            let cancelled = Arc::clone(cancelled);
            tauri::async_runtime::spawn_blocking(move || {
                agent_cli::complete(
                    runner.as_ref(),
                    cli,
                    &program,
                    &path_env,
                    &model,
                    &system,
                    &user,
                    Some(&schema),
                    &cancelled,
                    agent_cli::NOTE_TIMEOUT,
                )
            })
            .await
            .map_err(|e| EngineError::Failed(format!("the CLI task failed: {e}")))?
            .map_err(EngineError::from)
        }
        NoteEngine::AppleIntelligence => complete_apple(system, &user, json_only, cancelled).await,
    }
}

/// One structured call to an OpenAI-compatible endpoint, with a
/// cancellation check that also aborts an in-flight request, and a
/// prompt-only fallback for endpoints that reject structured output.
pub(crate) async fn complete_http(
    llm: &NoteLlm,
    system: &str,
    user: String,
    schema: serde_json::Value,
    json_only: &str,
    cancelled: &AtomicBool,
    timeout: Option<Duration>,
) -> Result<String, EngineError> {
    let is_cancelled = || cancelled.load(Ordering::Relaxed);
    let call = llm_client::send_chat_completion_with_schema_and_timeout(
        &llm.provider,
        llm.api_key.clone(),
        &llm.model,
        user.clone(),
        Some(system.to_string()),
        Some(schema),
        llm.disable_reasoning,
        timeout,
    );
    let answer = crate::actions::complete_unless_cancelled(call, is_cancelled)
        .await
        .ok_or(EngineError::Cancelled)?;
    match answer {
        Ok(Some(content)) => Ok(content),
        Ok(None) => Err(EngineError::Failed(
            "The model returned no content".to_string(),
        )),
        Err(detail) => {
            // An endpoint that rejects the structured request outright
            // (400/422) is almost always one without structured-output
            // support; ask once more without the schema, demanding pure
            // JSON in the prompt.
            if !detail.contains("status 400") && !detail.contains("status 422") {
                return Err(EngineError::Unreachable(detail));
            }
            info!("Endpoint rejected structured output; retrying with a JSON-only prompt");
            // The plain request has no system message, so the instructions
            // lead the prompt instead of being dropped.
            let fallback_prompt = format!("{system}\n\n{user}\n\n{json_only}");
            let call = llm_client::send_chat_completion_with_schema_and_timeout(
                &llm.provider,
                llm.api_key.clone(),
                &llm.model,
                fallback_prompt,
                None,
                None,
                llm.disable_reasoning,
                timeout,
            );
            let answer = crate::actions::complete_unless_cancelled(call, is_cancelled)
                .await
                .ok_or(EngineError::Cancelled)?;
            match answer {
                Ok(Some(content)) => Ok(content),
                Ok(None) => Err(EngineError::Failed(
                    "The model returned no content".to_string(),
                )),
                Err(detail) => Err(EngineError::Unreachable(detail)),
            }
        }
    }
}

#[allow(unused_variables)]
async fn complete_apple(
    system: &str,
    user: &str,
    json_only: &str,
    cancelled: &Arc<AtomicBool>,
) -> Result<String, EngineError> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let system = format!("{system}\n\n{json_only}");
        let user = user.to_string();
        let answer = tauri::async_runtime::spawn_blocking(move || {
            crate::apple_intelligence::process_text_with_system_prompt(&system, &user, 0)
        })
        .await
        .map_err(|e| EngineError::Failed(e.to_string()))?;
        // The on-device call cannot be interrupted; a cancel drops its answer.
        if cancelled.load(Ordering::Relaxed) {
            return Err(EngineError::Cancelled);
        }
        answer.map_err(EngineError::Unreachable)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err(EngineError::Unreachable(
            "Apple Intelligence is not available on this platform".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::get_default_settings;

    fn settings_with(provider: MeetingNoteProvider) -> AppSettings {
        let mut settings = get_default_settings();
        settings.meeting_note_provider = provider;
        settings
    }

    #[test]
    fn nothing_chosen_is_the_default_and_asks_for_a_choice() {
        let settings = get_default_settings();
        assert_eq!(settings.meeting_note_provider, MeetingNoteProvider::None);
        assert_eq!(gate(&settings), Err(MeetingNoteFailure::NoProvider));
    }

    #[test]
    fn the_note_ai_ignores_the_dictation_post_processing_provider() {
        // Dictation set to a local endpoint does not make notes local.
        let mut settings = get_default_settings();
        settings.post_process_provider_id = "custom".to_string();
        settings
            .post_process_models
            .insert("custom".to_string(), "llama3".to_string());
        assert_eq!(gate(&settings), Err(MeetingNoteFailure::NoProvider));
    }

    #[test]
    fn every_cloud_choice_needs_its_own_consent_and_local_needs_none() {
        for provider in [
            MeetingNoteProvider::ClaudeCode,
            MeetingNoteProvider::Codex,
            MeetingNoteProvider::Idun,
        ] {
            let mut settings = settings_with(provider);
            settings
                .meeting_note_api_keys
                .insert(idun::IDUN_PROVIDER_ID.to_string(), "key".to_string());
            assert_eq!(
                gate(&settings),
                Err(MeetingNoteFailure::ConsentRequired),
                "{provider:?}"
            );
            // Consent for another provider does not count.
            settings.meeting_note_consents = vec![MeetingNoteProvider::Local];
            assert_eq!(gate(&settings), Err(MeetingNoteFailure::ConsentRequired));
            settings.meeting_note_consents.push(provider);
            assert_eq!(gate(&settings), Ok(provider));
        }
        assert_eq!(
            gate(&settings_with(MeetingNoteProvider::Local)),
            Ok(MeetingNoteProvider::Local)
        );
    }

    #[test]
    fn idun_without_a_key_is_refused_after_consent() {
        let mut settings = settings_with(MeetingNoteProvider::Idun);
        settings.meeting_note_consents = vec![MeetingNoteProvider::Idun];
        assert_eq!(gate(&settings), Err(MeetingNoteFailure::NoApiKey));
        settings
            .meeting_note_api_keys
            .insert(idun::IDUN_PROVIDER_ID.to_string(), "  ".to_string());
        assert_eq!(gate(&settings), Err(MeetingNoteFailure::NoApiKey));
    }

    #[test]
    fn the_chosen_model_is_per_provider_and_trimmed() {
        let mut settings = settings_with(MeetingNoteProvider::ClaudeCode);
        assert_eq!(chosen_model(&settings, MeetingNoteProvider::ClaudeCode), "");
        settings
            .meeting_note_models
            .insert("claude_code".to_string(), " sonnet ".to_string());
        assert_eq!(
            chosen_model(&settings, MeetingNoteProvider::ClaudeCode),
            "sonnet"
        );
        assert_eq!(chosen_model(&settings, MeetingNoteProvider::Codex), "");
    }

    #[test]
    fn a_local_server_uses_the_wanted_model_or_its_first_chat_model() {
        let served = vec![
            "nomic-embed-text".to_string(),
            "llama3.2:3b".to_string(),
            "qwen2.5:7b".to_string(),
        ];
        assert_eq!(
            pick_local_model(&served, "qwen2.5:7b").as_deref(),
            Some("qwen2.5:7b")
        );
        assert_eq!(
            pick_local_model(&served, "gone").as_deref(),
            Some("llama3.2:3b")
        );
        assert_eq!(
            pick_local_model(&served, "").as_deref(),
            Some("llama3.2:3b")
        );
        assert_eq!(
            pick_local_model(&["nomic-embed-text".to_string()], ""),
            None
        );
    }

    #[test]
    fn big_context_engines_read_the_whole_meeting_in_one_call() {
        let cli = NoteEngine::Cli {
            cli: AgentCli::ClaudeCode,
            program: PathBuf::from("/x/claude"),
            path_env: String::new(),
            model: String::new(),
            runner: Arc::new(agent_cli::SystemRunner),
        };
        assert_eq!(chunk_target(&cli, 3500), 400_000);
        assert!(reads_whole_meeting(&cli));
        let local = NoteEngine::AppleIntelligence;
        assert_eq!(chunk_target(&local, 3500), 3500);
        assert!(!reads_whole_meeting(&local));
    }

    #[test]
    fn cli_errors_map_to_their_own_note_failures() {
        assert_eq!(
            EngineError::from(CliError::NotLoggedIn).note_failure(),
            MeetingNoteFailure::NotLoggedIn
        );
        assert_eq!(
            EngineError::from(CliError::NotInstalled).note_failure(),
            MeetingNoteFailure::NotInstalled
        );
        assert_eq!(
            EngineError::from(CliError::RateLimited("credits".into())).note_failure(),
            MeetingNoteFailure::RateLimited
        );
        assert_eq!(
            EngineError::from(CliError::TimedOut).note_failure(),
            MeetingNoteFailure::TimedOut
        );
    }
}
