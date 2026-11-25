//! NTNU IDUN: the university's OpenAI-compatible LLM service, reachable only
//! from the NTNU network or VPN. Everyone uses the same base URL with their
//! own API key.
//!
//! Which model to recommend changes as IDUN adds and drops models, so the
//! ranking lives in a small JSON file in the FlowState repository
//! (`src-tauri/resources/idun-models.json` on `main`), fetched at most once a
//! day and cached; the copy shipped in the app is the fallback when GitHub
//! cannot be reached. The fetch carries nothing about the user.
//!
//! IDUN answers 429 when one key runs two requests at once, so every IDUN
//! call goes through one process-wide lock and a 429 is retried with backoff.

use crate::settings::{PostProcessApiFormat, PostProcessProvider};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

pub const IDUN_BASE_URL: &str = "https://llm.hpc.ntnu.no/v1";
pub const IDUN_PROVIDER_ID: &str = "idun";

/// The ranking file on the repository's main branch.
pub const RECOMMENDED_URL: &str =
    "https://raw.githubusercontent.com/Teshgotcode/FlowState/main/src-tauri/resources/idun-models.json";

/// The ranking as shipped, used until (and whenever) GitHub cannot answer.
const SHIPPED_RANKING: &str = include_str!("../../resources/idun-models.json");

/// How long a fetched ranking is trusted before it is fetched again.
const RANKING_MAX_AGE_SECS: i64 = 24 * 60 * 60;

/// Backoff before each retry of a 429, in seconds. Five retries span about
/// a minute, long enough for another client's request on the key to finish.
const BACKOFF_SECS: [u64; 5] = [2, 4, 8, 16, 30];

/// The ranking file: model ids best first. A model on the list that IDUN
/// does not serve is skipped; models IDUN serves that are not on the list
/// follow, ordered by [`heuristic_score`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ranking {
    #[serde(default)]
    pub recommended: Vec<String>,
    /// Substrings of model ids that are never offered for notes (embedding,
    /// speech, reranking and guard models).
    #[serde(default)]
    pub exclude: Vec<String>,
}

pub fn shipped_ranking() -> Ranking {
    serde_json::from_str(SHIPPED_RANKING).unwrap_or_default()
}

/// The provider record the HTTP client needs for IDUN.
pub fn provider() -> PostProcessProvider {
    PostProcessProvider {
        id: IDUN_PROVIDER_ID.to_string(),
        label: "NTNU IDUN".to_string(),
        base_url: IDUN_BASE_URL.to_string(),
        allow_base_url_edit: false,
        models_endpoint: Some("/models".to_string()),
        supports_structured_output: true,
        api_format: PostProcessApiFormat::OpenAi,
    }
}

/// A rough guess at how well an unlisted model writes notes: big general
/// chat models first. Only orders what the ranking file does not name.
fn heuristic_score(model: &str) -> i32 {
    let lower = model.to_lowercase();
    let mut score = 0;
    for (needle, points) in [
        ("glm", 40),
        ("deepseek", 38),
        ("qwen", 34),
        ("gpt-oss", 32),
        ("llama", 28),
        ("mistral", 26),
        ("gemma", 22),
        ("instruct", 6),
        ("chat", 4),
    ] {
        if lower.contains(needle) {
            score += points;
        }
    }
    // Larger parameter counts write better notes.
    for (needle, points) in [
        ("405b", 9),
        ("235b", 8),
        ("120b", 7),
        ("70b", 6),
        ("32b", 4),
        ("8b", 1),
    ] {
        if lower.contains(needle) {
            score += points;
            break;
        }
    }
    score
}

fn is_excluded(model: &str, ranking: &Ranking) -> bool {
    let lower = model.to_lowercase();
    let built_in = [
        "embed",
        "whisper",
        "rerank",
        "tts",
        "guard",
        "moderation",
        "clip",
    ];
    built_in.iter().any(|needle| lower.contains(needle))
        || ranking
            .exclude
            .iter()
            .any(|needle| !needle.is_empty() && lower.contains(&needle.to_lowercase()))
}

/// The models IDUN serves, best first, and the recommended one (the first),
/// when any model is left after the exclusions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct IdunModels {
    pub models: Vec<String>,
    pub recommended: Option<String>,
}

pub fn rank_models(available: &[String], ranking: &Ranking) -> IdunModels {
    let mut listed: Vec<String> = ranking
        .recommended
        .iter()
        .filter(|wanted| available.iter().any(|model| model == *wanted))
        .cloned()
        .collect();
    listed.dedup();
    let mut rest: Vec<String> = available
        .iter()
        .filter(|model| !listed.contains(model) && !is_excluded(model, ranking))
        .cloned()
        .collect();
    rest.sort_by(|a, b| heuristic_score(b).cmp(&heuristic_score(a)).then(a.cmp(b)));
    rest.dedup();
    listed.extend(rest);
    IdunModels {
        recommended: listed.first().cloned(),
        models: listed,
    }
}

/* ---------- the ranking file: fetched, cached, shipped -------------------- */

#[derive(Serialize, Deserialize)]
struct CachedRanking {
    fetched_at: i64,
    ranking: Ranking,
}

/// The cached ranking at `cache`, when it is younger than a day.
fn fresh_cache(cache: &Path, now: i64) -> Option<Ranking> {
    let text = std::fs::read_to_string(cache).ok()?;
    let cached: CachedRanking = serde_json::from_str(&text).ok()?;
    (now - cached.fetched_at < RANKING_MAX_AGE_SECS && !cached.ranking.recommended.is_empty())
        .then_some(cached.ranking)
}

/// The best ranking available: a fresh cache, else GitHub (cached on
/// success), else a stale cache, else the shipped file.
pub async fn ranking(cache: &Path) -> Ranking {
    let now = chrono::Utc::now().timestamp();
    if let Some(ranking) = fresh_cache(cache, now) {
        return ranking;
    }
    match fetch_ranking().await {
        Ok(ranking) => {
            let cached = CachedRanking {
                fetched_at: now,
                ranking: ranking.clone(),
            };
            if let Ok(text) = serde_json::to_string(&cached) {
                let _ = std::fs::write(cache, text);
            }
            ranking
        }
        Err(detail) => {
            info!("IDUN model ranking not fetched ({detail}); using the cached or shipped list");
            std::fs::read_to_string(cache)
                .ok()
                .and_then(|text| serde_json::from_str::<CachedRanking>(&text).ok())
                .map(|cached| cached.ranking)
                .filter(|ranking| !ranking.recommended.is_empty())
                .unwrap_or_else(shipped_ranking)
        }
    }
}

async fn fetch_ranking() -> Result<Ranking, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(RECOMMENDED_URL)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("status {}", response.status()));
    }
    let ranking: Ranking = response.json().await.map_err(|e| e.to_string())?;
    if ranking.recommended.is_empty() {
        return Err("the file names no model".to_string());
    }
    Ok(ranking)
}

/* ---------- one call at a time, 429 retried -------------------------------- */

fn call_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Whether an llm_client error is IDUN's "busy" answer.
pub fn is_rate_limited(detail: &str) -> bool {
    detail.contains("status 429") || detail.contains("(429")
}

/// Run `call` while holding the IDUN lock, retrying an error `is_busy`
/// calls a 429 after [`BACKOFF_SECS`] (scaled by `unit`, so tests run in
/// milliseconds). Stops with `None` as soon as `cancelled` is set, also
/// while waiting. The last 429 is returned when every retry is spent.
pub async fn serialized_with_backoff<T, E, F, Fut, B>(
    mut call: F,
    is_busy: B,
    cancelled: &AtomicBool,
    unit: Duration,
) -> Option<Result<T, E>>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    B: Fn(&E) -> bool,
{
    // A run queued behind another one must still be cancellable: waiting for
    // the lock can last as long as the run in front (minutes).
    let _turn = crate::actions::complete_unless_cancelled(call_lock().lock(), || {
        cancelled.load(Ordering::Relaxed)
    })
    .await?;
    let mut attempt = 0usize;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let result =
            crate::actions::complete_unless_cancelled(call(), || cancelled.load(Ordering::Relaxed))
                .await?;
        match result {
            Err(error) if is_busy(&error) && attempt < BACKOFF_SECS.len() => {
                let wait = unit * BACKOFF_SECS[attempt] as u32;
                attempt += 1;
                warn!("IDUN is busy (429); retry {attempt} in {wait:?}");
                let mut waited = Duration::ZERO;
                while waited < wait {
                    if cancelled.load(Ordering::Relaxed) {
                        return None;
                    }
                    let step = (wait - waited).min(Duration::from_millis(100));
                    tokio::time::sleep(step).await;
                    waited += step;
                }
            }
            other => return Some(other),
        }
    }
}

/// The wall-clock unit for [`serialized_with_backoff`] in the app.
pub const SECOND: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_shipped_ranking_parses_and_names_models() {
        let ranking = shipped_ranking();
        assert!(!ranking.recommended.is_empty());
    }

    #[test]
    fn listed_models_come_first_in_file_order_and_the_first_is_recommended() {
        let ranking = Ranking {
            recommended: ids(&[
                "Inferact/GLM-5.3-NVFP4",
                "deepseek-ai/DeepSeek-V4.1-Flash-1017",
            ]),
            exclude: vec![],
        };
        let available = ids(&[
            "BAAI/bge-m3-embedding",
            "meta-llama/Llama-3.3-70B-Instruct",
            "deepseek-ai/DeepSeek-V4.1-Flash-1017",
            "openai/whisper-large-v3",
            "Inferact/GLM-5.3-NVFP4",
        ]);
        let ranked = rank_models(&available, &ranking);
        assert_eq!(
            ranked.models,
            ids(&[
                "Inferact/GLM-5.3-NVFP4",
                "deepseek-ai/DeepSeek-V4.1-Flash-1017",
                "meta-llama/Llama-3.3-70B-Instruct",
            ])
        );
        assert_eq!(
            ranked.recommended.as_deref(),
            Some("Inferact/GLM-5.3-NVFP4")
        );
    }

    #[test]
    fn a_listed_model_idun_dropped_is_skipped_and_unlisted_ones_are_ordered() {
        let ranking = Ranking {
            recommended: ids(&["gone/Model-1"]),
            exclude: ids(&["vision"]),
        };
        let available = ids(&[
            "mistralai/Mistral-Small-24B",
            "zai-org/GLM-5.3-Flash",
            "some/vision-only",
        ]);
        let ranked = rank_models(&available, &ranking);
        assert_eq!(
            ranked.models,
            ids(&["zai-org/GLM-5.3-Flash", "mistralai/Mistral-Small-24B"])
        );
        assert_eq!(ranked.recommended.as_deref(), Some("zai-org/GLM-5.3-Flash"));
        assert_eq!(rank_models(&[], &ranking).recommended, None);
    }

    #[test]
    fn a_fresh_cache_wins_and_a_stale_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("idun.json");
        let cached = CachedRanking {
            fetched_at: 1_000,
            ranking: Ranking {
                recommended: ids(&["a/B"]),
                exclude: vec![],
            },
        };
        std::fs::write(&cache, serde_json::to_string(&cached).unwrap()).unwrap();
        assert_eq!(
            fresh_cache(&cache, 1_000 + 60).unwrap().recommended,
            ids(&["a/B"])
        );
        assert!(fresh_cache(&cache, 1_000 + RANKING_MAX_AGE_SECS + 1).is_none());
        assert!(fresh_cache(&dir.path().join("missing.json"), 0).is_none());
    }

    #[tokio::test]
    async fn a_429_is_retried_with_backoff_until_it_clears() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let result = serialized_with_backoff(
            move || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 2 {
                        Err("API request failed with status 429 Too Many Requests: busy"
                            .to_string())
                    } else {
                        Ok("note")
                    }
                }
            },
            |detail: &String| is_rate_limited(detail),
            &AtomicBool::new(false),
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(result, Some(Ok("note")));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn other_errors_are_not_retried_and_retries_run_out() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let result: Option<Result<(), String>> = serialized_with_backoff(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { Err("API request failed with status 401 Unauthorized".to_string()) }
            },
            |detail: &String| is_rate_limited(detail),
            &AtomicBool::new(false),
            Duration::from_millis(1),
        )
        .await;
        assert!(matches!(result, Some(Err(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let result: Option<Result<(), String>> = serialized_with_backoff(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { Err("API request failed with status 429".to_string()) }
            },
            |detail: &String| is_rate_limited(detail),
            &AtomicBool::new(false),
            Duration::from_millis(1),
        )
        .await;
        assert!(matches!(result, Some(Err(detail)) if is_rate_limited(&detail)));
        assert_eq!(calls.load(Ordering::SeqCst), 1 + BACKOFF_SECS.len());
    }

    #[tokio::test]
    async fn calls_never_overlap() {
        let running = Arc::new(AtomicUsize::new(0));
        let overlapped = Arc::new(AtomicBool::new(false));
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let running = Arc::clone(&running);
            let overlapped = Arc::clone(&overlapped);
            tasks.push(tokio::spawn(async move {
                let cancelled = AtomicBool::new(false);
                serialized_with_backoff(
                    || {
                        let running = Arc::clone(&running);
                        let overlapped = Arc::clone(&overlapped);
                        async move {
                            if running.fetch_add(1, Ordering::SeqCst) > 0 {
                                overlapped.store(true, Ordering::SeqCst);
                            }
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            running.fetch_sub(1, Ordering::SeqCst);
                            Ok::<_, String>(())
                        }
                    },
                    |detail: &String| is_rate_limited(detail),
                    &cancelled,
                    Duration::from_millis(1),
                )
                .await
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert!(
            !overlapped.load(Ordering::SeqCst),
            "IDUN calls ran in parallel"
        );
    }

    #[tokio::test]
    async fn a_cancel_while_queued_behind_another_call_stops_the_wait() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let held = call_lock().lock().await;
        let flag = Arc::clone(&cancelled);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flag.store(true, Ordering::SeqCst);
        });
        let started = std::time::Instant::now();
        let result: Option<Result<(), String>> = serialized_with_backoff(
            || async { Ok(()) },
            |detail: &String| is_rate_limited(detail),
            &cancelled,
            Duration::from_millis(1),
        )
        .await;
        drop(held);
        assert!(result.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn a_cancel_during_backoff_stops_the_wait() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        let started = std::time::Instant::now();
        let result: Option<Result<(), String>> = serialized_with_backoff(
            move || {
                flag.store(true, Ordering::SeqCst);
                async { Err("status 429".to_string()) }
            },
            |detail: &String| is_rate_limited(detail),
            &cancelled,
            Duration::from_secs(10),
        )
        .await;
        assert!(result.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
