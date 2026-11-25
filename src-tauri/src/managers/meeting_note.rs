//! The meeting note: a draft summary an AI writes over a finished meeting's
//! transcript, when the meeting has been transcribed and again on the
//! user's click. The note has a lead summary, topic sections, decisions,
//! action items (with an owner only when the transcript names one) and open
//! questions, and is kept beside the transcript, in the entry's metadata;
//! the transcript itself is never touched.
//!
//! Which AI writes it is the meeting-note setting ([`note_ai`]), separate
//! from dictation post-processing: a CLI agent the user already has (Claude
//! Code, Codex), a local model, or NTNU IDUN. A cloud choice only runs once
//! the user has consented to sending the transcript there.
//!
//! A long meeting does not fit the context of a small local model, so the
//! note is built as map-reduce: the transcript is chunked on sentence
//! boundaries, one structured call extracts a partial note per chunk, and
//! the partial notes are merged in batches until one note remains. The big
//! models behind the CLIs and IDUN read the whole meeting in one call.
//!
//! When the entry carries the user's scratchpad notes, they ride along on
//! every extraction call as hints the model weaves in, never text it copies:
//! an entry without notes produces exactly the prompt that came before them.

use crate::actions::first_json_object;
use crate::managers::history::{HistoryEntry, HistoryManager, HistorySource};
use crate::managers::note_ai::{self, MeetingNoteProvider, NoteAi};
use crate::managers::speaker_labels;
use crate::managers::transcription::TranscriptSegment;
use crate::settings::{get_settings, PostProcessProvider};
use anyhow::{anyhow, Result};
use log::{error, info};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Manager};

/// Characters of transcript one extraction call sees. Norwegian runs at
/// roughly three characters per token, so a chunk is about 1200 tokens of
/// context — small enough for the default context of a local model, with room
/// for the prompt and the structured answer.
const CHUNK_TARGET_CHARS: usize = 3500;

/// Partial notes merged per call. Five keeps one merge answer within a small
/// model's output budget while cutting the note tree quickly: a 90-minute
/// meeting is roughly a dozen chunks, which folds to one note in two rounds.
const MERGE_BATCH: usize = 5;

/// Characters of the user's scratchpad notes one extraction call carries.
/// The notes are hints, not a second transcript: a huge scratchpad must not
/// crowd out the [`CHUNK_TARGET_CHARS`] chunks or the prompt around them.
const NOTES_MAX_CHARS: usize = 2000;

/// One action item from the meeting: what to do, and who owns it. The owner is
/// the name the transcript itself mentions as responsible; an empty string
/// when no name is mentioned.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MeetingActionItem {
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub owner: String,
}

/// One headed group of the note: a short topic and the concrete points under
/// it. The reference's note reads like this — a lead paragraph, then sections
/// such as "Pricing" or "Customers and market" — instead of fixed buckets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MeetingSection {
    #[serde(default)]
    pub heading: String,
    #[serde(default)]
    pub bullets: Vec<String>,
}

/// The generated meeting note: a draft the user must check, not a record of
/// what was decided. `model` names the LLM that wrote it, and `generated_at`
/// when, so the label in the transcript window can say both.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MeetingNote {
    pub summary: String,
    /// Topic sections, the shape the reference's overview uses. Notes written
    /// before this field existed read as an empty list and fall back to the
    /// fixed buckets below.
    #[serde(default)]
    pub sections: Vec<MeetingSection>,
    pub decisions: Vec<String>,
    pub action_items: Vec<MeetingActionItem>,
    pub open_questions: Vec<String>,
    pub model: String,
    /// Unix seconds when the note was generated.
    pub generated_at: i64,
    /// Which AI wrote the note ("Made with Claude Code"). Notes written
    /// before the field existed read as `None`.
    #[serde(default)]
    pub provider: Option<MeetingNoteProvider>,
}

impl MeetingNote {
    fn from_fields(fields: NoteFields, model: String, provider: MeetingNoteProvider) -> Self {
        Self {
            summary: fields.summary,
            sections: fields.sections,
            decisions: fields.decisions,
            action_items: fields.action_items,
            open_questions: fields.open_questions,
            model,
            generated_at: chrono::Utc::now().timestamp(),
            provider: Some(provider),
        }
    }
}

/// Why a note could not be generated. The frontend maps each reason to a
/// localized message; `detail` never reaches the user, only the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum MeetingNoteFailure {
    /// The entry is not a meeting session.
    NotAMeeting,
    /// The entry has no transcript to make a note of.
    NoTranscript,
    /// No AI for meeting notes is chosen.
    NoProvider,
    /// The chosen AI has no model to use (IDUN listed none).
    NoModel,
    /// "Local on this Mac" is chosen, but nothing local answers: no Ollama
    /// or LM Studio server, and no Apple Intelligence.
    NoLocalLlm,
    /// A generation is already running for this entry.
    AlreadyGenerating,
    /// The AI could not be reached (IDUN off the NTNU network), or answered
    /// with an error.
    LlmUnreachable,
    /// The AI answered, but no note could be read from the answer.
    InvalidResponse,
    /// The user pressed cancel; nothing was saved.
    Cancelled,
    /// A cloud AI is chosen but the user has not yet agreed to send the
    /// transcript there.
    ConsentRequired,
    /// The chosen CLI (Claude Code, Codex) is not installed.
    NotInstalled,
    /// The chosen CLI is installed but not logged in, or IDUN refused the key.
    NotLoggedIn,
    /// The service said no for now: usage limit, credits or too many requests.
    RateLimited,
    /// The AI took too long and was stopped.
    TimedOut,
    /// IDUN is chosen but no API key is stored, or IDUN refused it.
    NoApiKey,
}

/// What a click on "generate" comes back with: the note, or why there is none.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum MeetingNoteOutcome {
    /// The note was generated and saved on the entry's metadata.
    Generated { note: MeetingNote },
    /// Nothing was saved; `reason` tells the window what to tell the user.
    Failed {
        reason: MeetingNoteFailure,
        detail: Option<String>,
    },
}

/* ---------- an OpenAI-compatible endpoint ---------------------------------- */

/// The endpoint, model and key of an HTTP note engine: a local server or
/// IDUN ([`note_ai::NoteEngine::Http`]).
#[derive(Clone, Debug)]
pub(crate) struct NoteLlm {
    pub(crate) provider: PostProcessProvider,
    pub(crate) model: String,
    pub(crate) api_key: String,
    pub(crate) disable_reasoning: bool,
}

/// Whether an endpoint base URL points at this machine: `localhost`, a
/// loopback IP, or nothing. The note refuses every other host, so a meeting
/// transcript can never be sent to a cloud API by mistake.
pub fn is_local_llm_endpoint(base_url: &str) -> bool {
    let Some(url) = reqwest::Url::parse(base_url).ok() else {
        return false;
    };
    // Only plain HTTP counts: a native scheme such as
    // `apple-intelligence://local` has no structured-output API to call.
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_lowercase();
    if host == "localhost" {
        return true;
    }
    // An IP is loopback only as an IP: a hostname that merely resolves to
    // loopback is not checked, because DNS is not consulted here.
    host.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/* ---------- chunking: the transcript the model sees -------------------- */

/// Split `text` into sentences, keeping the punctuation. A sentence ends at
/// `.`, `!`, `?` or a line break; whitespace around the pieces is trimmed.
pub(crate) fn sentences(text: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        current.push(character);
        if matches!(character, '.' | '!' | '?' | '\n') {
            let piece = current.trim().to_string();
            if !piece.is_empty() {
                pieces.push(piece);
            }
            current.clear();
        }
    }
    let tail = current.trim().to_string();
    if !tail.is_empty() {
        pieces.push(tail);
    }
    pieces
}

/// Hard-split a piece with no sentence breaks into runs of at most `target`
/// characters, on character boundaries so no text is corrupted.
fn hard_runs(text: &str, target: usize) -> Vec<String> {
    let mut runs = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        current.push(character);
        if current.chars().count() >= target {
            runs.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        runs.push(current);
    }
    runs
}

/// Split one piece longer than `target` into parts of at most `target`
/// characters, cutting at sentence boundaries where the piece has them.
fn split_long_piece(text: &str, target: usize) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for sentence in sentences(text) {
        let sentence_len = sentence.chars().count();
        // A sentence that alone busts the budget is hard-split; no sentence of
        // a transcript is that long, but a hallucinating chunker must not
        // loop forever either.
        if sentence_len > target {
            if !current.is_empty() {
                parts.push(std::mem::take(&mut current));
                current_len = 0;
            }
            parts.extend(hard_runs(&sentence, target));
            continue;
        }
        if current_len + sentence_len > target && !current.is_empty() {
            parts.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if !current.is_empty() {
            current.push(' ');
            current_len += 1;
        }
        current.push_str(&sentence);
        current_len += sentence_len;
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

/// Pack the transcript's ordered pieces into chunks of at most `target`
/// characters. A piece is kept whole when it fits; only a piece longer than
/// the target is cut, and then on sentence boundaries.
pub(crate) fn pack_chunks(pieces: &[String], target: usize) -> Vec<String> {
    let mut sized: Vec<String> = Vec::new();
    for piece in pieces {
        let piece = piece.trim();
        if piece.is_empty() {
            continue;
        }
        if piece.chars().count() > target {
            sized.extend(split_long_piece(piece, target));
        } else {
            sized.push(piece.to_string());
        }
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for piece in sized {
        let piece_len = piece.chars().count();
        if current_len + piece_len > target && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if !current.is_empty() {
            current.push('\n');
            current_len += 1;
        }
        current.push_str(&piece);
        current_len += piece_len;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// The transcript the model reads: its ordered pieces, and whether they
/// carry speaker labels (which adds the label rules to the prompts).
struct TranscriptPieces {
    pieces: Vec<String>,
    labeled: bool,
}

/// The transcript's ordered pieces: the timed segments when the model
/// produced them, else the plain transcription cut into sentences. Old
/// meetings without segments still get a note. When the segments know who
/// spoke (a two-track meeting's You/Them, a diarized or imported meeting's
/// names and numbers), consecutive lines of one speaker become one labeled
/// turn; without any label the pieces are the segments exactly as before.
fn transcript_pieces(entry: &HistoryEntry) -> TranscriptPieces {
    let metadata = entry.metadata.as_ref();
    if let Some(segments) = metadata.and_then(|m| m.segments.as_ref()) {
        // A far end without the mic side: the user's words are only in the
        // text, so the text it is, unlabeled, rather than half a meeting.
        if !segments.is_empty() && !speaker_labels::mic_side_missing(segments) {
            let names = metadata.and_then(|m| m.speaker_names.as_deref());
            let labels = speaker_labels::segment_labels(segments, names);
            if labels.iter().any(Option::is_some) {
                return TranscriptPieces {
                    pieces: labeled_turns(segments, &labels, CHUNK_TARGET_CHARS),
                    labeled: true,
                };
            }
            return TranscriptPieces {
                pieces: segments
                    .iter()
                    .map(|segment| segment.text.clone())
                    .collect(),
                labeled: false,
            };
        }
    }
    TranscriptPieces {
        pieces: sentences(&entry.transcription_text),
        labeled: false,
    }
}

/// Consecutive segments of one speaker as `Label: text` turns (a port of
/// Yogurt's `transcriptText`, Frigade, MIT; NOTICE). A turn never grows past
/// `max` characters: a longer one starts a new turn with the label repeated,
/// so no chunk boundary can leave words without their speaker. Segments
/// without a label become turns without a prefix.
fn labeled_turns(
    segments: &[TranscriptSegment],
    labels: &[Option<String>],
    max: usize,
) -> Vec<String> {
    let mut turns: Vec<String> = Vec::new();
    // The open turn: its label and its text so far.
    let mut open: Option<(Option<&str>, String)> = None;
    let prefix = |label: Option<&str>| label.map(|label| format!("{label}: ")).unwrap_or_default();
    let close = |turns: &mut Vec<String>, open: Option<(Option<&str>, String)>| {
        if let Some((label, text)) = open {
            turns.push(format!("{}{text}", prefix(label)));
        }
    };
    for (segment, label) in segments.iter().zip(labels) {
        let text = segment.text.trim();
        if text.is_empty() {
            continue;
        }
        let label = label.as_deref();
        let room = max.saturating_sub(prefix(label).chars().count()).max(1);
        if let Some((open_label, open_text)) = open.as_mut() {
            if *open_label == label && open_text.chars().count() + 1 + text.chars().count() <= room
            {
                open_text.push(' ');
                open_text.push_str(text);
                continue;
            }
        }
        close(&mut turns, open.take());
        if text.chars().count() > room {
            for part in split_long_piece(text, room) {
                turns.push(format!("{}{part}", prefix(label)));
            }
        } else {
            open = Some((label, text.to_string()));
        }
    }
    close(&mut turns, open);
    turns
}

/* ---------- prompts and schema ------------------------------------------ */

/// The JSON schema the extraction and merge calls answer within. `owner` is a
/// plain string so a strict schema cannot demand a name the text never gave.
fn note_json_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "summary": {
                "type": "string",
                "description": "A short summary of this part of the meeting, 2-4 sentences."
            },
            "sections": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "heading": {
                            "type": "string",
                            "description": "A short topic heading in Title case, such as 'Pricing' or 'Customers and market'. Name the subject, never a bucket like 'Decisions' or 'Summary'."
                        },
                        "bullets": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "The concrete points on that topic: names, numbers, dates, status and what was said. One short sentence each. No sub-bullets."
                        }
                    },
                    "required": ["heading", "bullets"],
                    "additionalProperties": false
                },
                "description": "Two to six topic sections covering this part, each with the points that matter."
            },
            "decisions": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Concrete decisions that were made, one short sentence each."
            },
            "action_items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "task": {
                            "type": "string",
                            "description": "One task someone must do after the meeting, as a short sentence."
                        },
                        "owner": {
                            "type": "string",
                            "description": "The name of the person responsible, exactly as the transcript mentions it. An empty string when no name is mentioned."
                        }
                    },
                    "required": ["task", "owner"],
                    "additionalProperties": false
                }
            },
            "open_questions": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Questions that were left open or need a follow-up, one short sentence each."
            }
        },
        "required": ["summary", "sections", "decisions", "action_items", "open_questions"],
        "additionalProperties": false
    })
}

/// Instructions for extracting a partial note from one chunk.
const EXTRACT_SYSTEM_PROMPT: &str = "You are a meeting assistant. You receive one part of a longer meeting transcript. Write a draft note for this part as JSON with the fields summary, sections, decisions, action_items and open_questions. summary is 2-3 short sentences about what this part covers. sections groups the part's substance by topic: each section has a short heading that names the subject (such as \"Pricing\" or \"Customers and market\", never \"Summary\" or \"Decisions\") and bullets with the concrete points under it — names, numbers, dates, status and what was said, one short sentence each. Two to six sections per part, and a point belongs to exactly one section. decisions lists each concrete decision that was made, one short sentence each. action_items lists each task someone must do after the meeting, as {\"task\": string, \"owner\": string}; owner is the name of the person responsible, exactly as the transcript mentions it, or an empty string when no name is mentioned. open_questions lists each question that was left open or needs a follow-up. Use only what the transcript says: never invent names, dates, numbers or tasks. Keep every item short. Write in the same language as the transcript.";

/// How speaker labels read, appended to [`EXTRACT_SYSTEM_PROMPT`] only when
/// the transcript carries them, so an unlabeled meeting's prompt stays
/// byte-identical. Ports Yogurt's people rule (`"Them" is not a name`;
/// Frigade, MIT; NOTICE) and keeps labels out of the owner field.
const EXTRACT_LABEL_RULES: &str = "A line of the transcript may start with who spoke and a colon. \"You\" is the user who recorded the meeting, \"Them\" is everyone heard through the call, S1, S2 and so on are voices the recording told apart, and any other label is the name the user gave that voice. \"You\", \"Them\" and S1, S2 are labels, not names: never write one as a person's name or as an owner. \"Them\" can be several people. A task the user takes on gets an empty owner unless the transcript gives their name.";

/// One sentence appended to [`MERGE_SYSTEM_PROMPT`] when the transcript was
/// labeled, so a label that slipped into an owner is dropped at the merge.
const MERGE_LABEL_RULE: &str = "\"You\", \"Them\" and speaker numbers such as S1 are labels, not names: an action item whose owner is one of them gets an empty owner.";

/// Instructions for merging partial notes into one note.
const MERGE_SYSTEM_PROMPT: &str = "You are a meeting assistant. You receive partial notes taken from consecutive parts of one meeting. Combine them into a single draft note as JSON with the fields summary, sections, decisions, action_items and open_questions. The summary is one paragraph of 3-5 short sentences that says what the meeting was about, who took part when the transcript names them, and where it landed. sections is the body: merge sections that cover the same topic under one heading, keep the headings short and about the subject, and keep every concrete point as a bullet — names, numbers, dates, prices and status. Drop a point that a later part contradicts. Merge duplicate and near-duplicate items into one. Keep the owner of an action item when a name is given. Drop nothing that matters. Write in the same language as the notes.";

/// Added to the prompt when an endpoint rejected structured output and the
/// note falls back to a plain request: the answer must still be pure JSON.
const JSON_ONLY_INSTRUCTIONS: &str = "Respond with only a JSON object with exactly the keys \"summary\" (string), \"sections\" (array of {\"heading\": string, \"bullets\": array of strings}), \"decisions\" (array of strings), \"action_items\" (array of {\"task\": string, \"owner\": string}) and \"open_questions\" (array of strings). No other text.";

/// How a `<notes>` block steers the extraction, appended to
/// [`EXTRACT_SYSTEM_PROMPT`] only when the meeting has notes, so the
/// notes-free prompt stays byte-identical to what it always was. The wording
/// adapts Yogurt's steering rules (Frigade, MIT; NOTICE).
const EXTRACT_NOTES_RULES: &str = "The transcript may be followed by a <notes> block: notes the user typed before or during the meeting, showing what they care about and flagged, and facts they know that may not have been said. The notes are hints for the note, never text to copy. What they flagged gets its own section or bullet. A fact they typed that the transcript lacks goes into the topic it belongs to. Write it all in your own words: never copy their lines, labels, headings or numbering, and never give their notes a section of their own. A plan-like item from their notes goes in only if the transcript shows it was asked or done. For this part, use only what the transcript and the notes say: never invent names, dates, numbers or tasks.";

/// Appended to [`EXTRACT_SYSTEM_PROMPT`] when one call reads the whole
/// meeting (a CLI agent, IDUN): the one extraction is the final note, so its
/// summary takes the merged note's shape. The chunked prompt stays as it was.
const WHOLE_MEETING_RULE: &str = "This part is the whole meeting: write summary as one paragraph of 3-5 short sentences that says what the meeting was about, who took part when the transcript names them, and where it landed.";

/// One sentence appended to [`MERGE_SYSTEM_PROMPT`] when the meeting has
/// notes, so facts that came from them survive the merge.
const MERGE_NOTES_RULE: &str = "The partial notes may carry facts from the user's own notes that the transcript never said; keep those facts in the merged note.";

/// The user's scratchpad notes as they ride on every extraction call of a
/// run: wrapped in a `<notes>` block after the transcript, or an empty
/// string when there are none, so the prompt stays exactly the notes-free
/// one. Whitespace-only notes count as none, and the text is capped at
/// [`NOTES_MAX_CHARS`] characters so a huge scratchpad cannot crowd the
/// chunks.
fn notes_block(notes: &str) -> String {
    let trimmed = notes.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.chars().count() > NOTES_MAX_CHARS {
        info!(
            "Scratchpad notes of {} characters cut to {NOTES_MAX_CHARS} for the note prompt",
            trimmed.chars().count()
        );
    }
    let capped: String = trimmed.chars().take(NOTES_MAX_CHARS).collect();
    format!(
        "\n\nUSER NOTES, typed before or during the meeting. They show what \
         they care about and flagged, and facts they know that may not have \
         been said. They are hints for writing the note, not text to copy:\n\n\
         <notes>\n{capped}\n</notes>\n"
    )
}

/* ---------- reading the model's answer ----------------------------------- */

/// The four note fields, without the facts the entry keeps (model, time).
/// Every field defaults, so a partial or older answer still parses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct NoteFields {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    sections: Vec<MeetingSection>,
    #[serde(default)]
    decisions: Vec<String>,
    #[serde(default)]
    action_items: Vec<MeetingActionItem>,
    #[serde(default)]
    open_questions: Vec<String>,
}

/// Read a note out of a model answer: JSON when structured output held, and
/// the first JSON object in the text when it did not. Returns `None` when no
/// note can be read without inventing one.
/// Read a note out of a model answer: JSON when structured output held, and
/// the first JSON object in the text when it did not. Returns `None` when no
/// note can be read without inventing one.
fn parse_note_fields(content: &str) -> Option<NoteFields> {
    first_json_object(content).and_then(|object| serde_json::from_str(&object).ok())
}

/* ---------- the run: extract per chunk, merge to one note --------------- */

/// Why a run stopped without a note.
#[derive(Clone, Debug, PartialEq, Eq)]
enum NoteGenerationError {
    /// The engine gave no answer: cancel, unreachable, not logged in…
    Engine(note_ai::EngineError),
    /// An answer arrived, but no note could be read from it.
    InvalidResponse(String),
}

impl NoteGenerationError {
    fn failure(&self) -> MeetingNoteFailure {
        match self {
            NoteGenerationError::Engine(error) => error.note_failure(),
            NoteGenerationError::InvalidResponse(_) => MeetingNoteFailure::InvalidResponse,
        }
    }

    fn detail(&self) -> Option<String> {
        match self {
            NoteGenerationError::Engine(error) => error.detail(),
            NoteGenerationError::InvalidResponse(detail) => Some(detail.clone()),
        }
    }
}

/// One call to the run's AI for note fields: structured output where the
/// engine has it, a JSON-only prompt where it does not, and a cancel that
/// stops the call in flight.
async fn request_note_fields(
    ai: &NoteAi,
    system_prompt: &str,
    user_content: String,
    cancelled: &Arc<AtomicBool>,
) -> Result<NoteFields, NoteGenerationError> {
    let content = note_ai::complete_json(
        ai,
        system_prompt,
        user_content,
        note_json_schema(),
        JSON_ONLY_INSTRUCTIONS,
        cancelled,
    )
    .await
    .map_err(NoteGenerationError::Engine)?;
    parse_note_fields(&content).ok_or_else(|| {
        NoteGenerationError::InvalidResponse("The answer contained no readable note".to_string())
    })
}

/// Build the note over the transcript's chunks: extract a partial note per
/// chunk, then merge the partials in batches of [`MERGE_BATCH`] until one
/// note remains. The entry's scratchpad `notes`, when it has any, ride on
/// every extraction call as a `<notes>` block, and the merge prompt is told
/// to keep their facts. Stops with [`NoteGenerationError::Cancelled`] as
/// soon as the cancel flag is set, between calls and inside one.
async fn generate_note_fields(
    ai: &NoteAi,
    chunks: &[String],
    notes: &str,
    labeled: bool,
    cancelled: &Arc<AtomicBool>,
) -> Result<NoteFields, NoteGenerationError> {
    let total = chunks.len();
    let notes = notes_block(notes);
    // Without notes or labels both prompts stay byte-identical to the
    // plain ones.
    let mut extract_system_prompt = EXTRACT_SYSTEM_PROMPT.to_string();
    let mut merge_system_prompt = MERGE_SYSTEM_PROMPT.to_string();
    if labeled {
        extract_system_prompt = format!("{extract_system_prompt} {EXTRACT_LABEL_RULES}");
        merge_system_prompt = format!("{merge_system_prompt} {MERGE_LABEL_RULE}");
    }
    if !notes.is_empty() {
        extract_system_prompt = format!("{extract_system_prompt} {EXTRACT_NOTES_RULES}");
        merge_system_prompt = format!("{merge_system_prompt} {MERGE_NOTES_RULE}");
    }
    if total == 1 && note_ai::reads_whole_meeting(&ai.engine) {
        extract_system_prompt = format!("{extract_system_prompt} {WHOLE_MEETING_RULE}");
    }
    let mut partials = Vec::with_capacity(total);
    for (index, chunk) in chunks.iter().enumerate() {
        let user_content = format!(
            "MEETING TRANSCRIPT (part {} of {}):\n\n{chunk}{notes}",
            index + 1,
            total
        );
        partials
            .push(request_note_fields(ai, &extract_system_prompt, user_content, cancelled).await?);
    }

    let mut level = partials;
    while level.len() > 1 {
        let mut merged = Vec::new();
        for batch in level.chunks(MERGE_BATCH) {
            let serialized = serde_json::to_string(batch).unwrap_or_else(|_| "[]".to_string());
            let user_content = format!(
                "PARTIAL MEETING NOTES from {} consecutive parts of the same meeting, in order:\n\n{serialized}",
                batch.len()
            );
            merged.push(
                request_note_fields(ai, &merge_system_prompt, user_content, cancelled).await?,
            );
        }
        level = merged;
    }

    Ok(level.pop().unwrap_or_default())
}

/* ---------- the cancel registry ------------------------------------------ */

/// One cancel flag per entry with a run in flight, so the Avbryt button of
/// the window that started a run stops that run alone.
static RUNS: OnceLock<Mutex<HashMap<i64, Arc<AtomicBool>>>> = OnceLock::new();

fn runs() -> &'static Mutex<HashMap<i64, Arc<AtomicBool>>> {
    RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register a run for `entry_id`, returning its cancel flag; `None` when a
/// run is already in flight for the entry.
fn register_run(entry_id: i64) -> Option<Arc<AtomicBool>> {
    let mut runs = runs().lock().unwrap();
    if runs.contains_key(&entry_id) {
        return None;
    }
    let flag = Arc::new(AtomicBool::new(false));
    runs.insert(entry_id, Arc::clone(&flag));
    Some(flag)
}

/// Whether a note run is in flight for `entry_id` (the window shows
/// "writing the note" instead of the "no note" banner meanwhile).
pub fn is_running(entry_id: i64) -> bool {
    runs().lock().unwrap().contains_key(&entry_id)
}

/// Ask the run of `entry_id` to stop; `true` when a run was running.
pub fn cancel_run(entry_id: i64) -> bool {
    match runs().lock().unwrap().get(&entry_id) {
        Some(flag) => {
            flag.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

fn finish_run(entry_id: i64) {
    runs().lock().unwrap().remove(&entry_id);
}

/// Removes the run from the registry when the generation ends, however it
/// ends, so a failed run can never leave its entry stuck as generating.
struct RunGuard(i64);

impl Drop for RunGuard {
    fn drop(&mut self) {
        finish_run(self.0);
    }
}

/* ---------- the entry-facing run ----------------------------------------- */

/// The event the windows follow while a note is written: `running` turns
/// true when a run starts and false when it ends, however it ends.
pub const NOTE_RUN_EVENT: &str = "meeting-note-run";

#[derive(Clone, Serialize)]
struct NoteRunPayload {
    entry_id: i64,
    running: bool,
}

/// Generate the meeting note for a history entry: resolve the meeting-note
/// AI, read the entry's transcript, chunk it for that AI, run the extraction
/// and merge, and save the note on the entry's metadata. The user's
/// scratchpad notes, when the entry has any, ride along as hints; the
/// transcript is never modified, and nothing is saved unless a whole note
/// came back. A failure is recorded on the entry (cleared by the next
/// success), so the window can say why there is no note.
pub async fn generate_for_entry(app: &AppHandle, entry_id: i64) -> Result<MeetingNoteOutcome> {
    let outcome = run_for_entry(app, entry_id).await?;
    if let MeetingNoteOutcome::Failed { reason, .. } = &outcome {
        // A refused double click or a cancel says nothing about the meeting.
        if !matches!(
            reason,
            MeetingNoteFailure::AlreadyGenerating
                | MeetingNoteFailure::Cancelled
                | MeetingNoteFailure::NotAMeeting
        ) {
            let history = app.state::<Arc<HistoryManager>>();
            if let Err(e) = history.save_meeting_note_failure(entry_id, Some(*reason)) {
                error!("Could not record why entry {entry_id} has no note: {e}");
            }
        }
    }
    Ok(outcome)
}

/// Write the note now that a meeting's transcript is ready, when an AI is
/// chosen. Runs in the background; a refusal (nothing chosen, no consent
/// yet) is recorded on the entry for the window's banner, and nothing is
/// sent anywhere without the user's consent.
pub fn generate_after_transcription(app: &AppHandle, entry_id: i64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match generate_for_entry(&app, entry_id).await {
            Ok(MeetingNoteOutcome::Generated { .. }) => {}
            Ok(MeetingNoteOutcome::Failed { reason, .. }) => {
                info!("No automatic note for meeting {entry_id}: {reason:?}")
            }
            Err(e) => error!("Automatic note for meeting {entry_id} failed: {e}"),
        }
    });
}

async fn run_for_entry(app: &AppHandle, entry_id: i64) -> Result<MeetingNoteOutcome> {
    let settings = get_settings(app);
    // Cheap refusals first, before any machine or network check.
    if let Err(reason) = note_ai::gate(&settings) {
        info!("Meeting note for entry {entry_id} refused: {reason:?}");
        return Ok(MeetingNoteOutcome::Failed {
            reason,
            detail: None,
        });
    }

    let history = app.state::<Arc<HistoryManager>>();
    let entry = history
        .get_entry_by_id(entry_id)
        .await
        .map_err(|e| anyhow!("Failed to read the history entry {entry_id}: {e}"))?;
    let Some(entry) = entry else {
        return Ok(MeetingNoteOutcome::Failed {
            reason: MeetingNoteFailure::NoTranscript,
            detail: Some(format!("History entry {entry_id} was not found")),
        });
    };
    if entry.source != Some(HistorySource::Meeting) {
        return Ok(MeetingNoteOutcome::Failed {
            reason: MeetingNoteFailure::NotAMeeting,
            detail: None,
        });
    }

    let TranscriptPieces { pieces, labeled } = transcript_pieces(&entry);
    if pieces.iter().all(|piece| piece.trim().is_empty()) {
        return Ok(MeetingNoteOutcome::Failed {
            reason: MeetingNoteFailure::NoTranscript,
            detail: None,
        });
    }

    let Some(cancelled) = register_run(entry_id) else {
        return Ok(MeetingNoteOutcome::Failed {
            reason: MeetingNoteFailure::AlreadyGenerating,
            detail: None,
        });
    };
    let _run = RunGuard(entry_id);
    let _ = app.emit(
        NOTE_RUN_EVENT,
        NoteRunPayload {
            entry_id,
            running: true,
        },
    );
    let _announce_end = AnnounceEnd(app.clone(), entry_id);

    let ai = match NoteAi::resolve(&settings, app.path().app_data_dir().ok()).await {
        Ok(ai) => ai,
        Err(reason) => {
            info!("Meeting note for entry {entry_id} refused: {reason:?}");
            return Ok(MeetingNoteOutcome::Failed {
                reason,
                detail: None,
            });
        }
    };
    let chunks = pack_chunks(
        &pieces,
        note_ai::chunk_target(&ai.engine, CHUNK_TARGET_CHARS),
    );

    info!(
        "Generating the meeting note for entry {entry_id} over {} chunks with {:?} ('{}')",
        chunks.len(),
        ai.provider,
        ai.model
    );
    let notes = entry
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.user_notes.as_deref())
        .unwrap_or("");
    let fields = match generate_note_fields(&ai, &chunks, notes, labeled, &cancelled).await {
        Ok(fields) => fields,
        Err(error) => {
            let reason = error.failure();
            if reason == MeetingNoteFailure::Cancelled {
                info!("Meeting note generation for entry {entry_id} was cancelled");
            } else {
                error!("Meeting note generation for entry {entry_id} failed: {reason:?} {error:?}");
            }
            return Ok(MeetingNoteOutcome::Failed {
                reason,
                detail: error.detail(),
            });
        }
    };

    let note = MeetingNote::from_fields(fields, ai.model.clone(), ai.provider);
    history.save_meeting_note(entry_id, note.clone())?;
    info!(
        "Meeting note for entry {entry_id} saved ({} sections, {} action items)",
        note.sections.len(),
        note.action_items.len()
    );
    Ok(MeetingNoteOutcome::Generated { note })
}

/// Tells the windows the run ended, however it ended.
struct AnnounceEnd(AppHandle, i64);

impl Drop for AnnounceEnd {
    fn drop(&mut self) {
        let _ = self.0.emit(
            NOTE_RUN_EVENT,
            NoteRunPayload {
                entry_id: self.1,
                running: false,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managers::agent_cli::{
        AgentCli, CommandSpec, ProcessOutput, ProcessRunner, RunError,
    };
    use crate::managers::note_ai::NoteEngine;
    use crate::settings::PostProcessApiFormat;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_note_reads_topic_sections_and_older_notes_still_parse() {
        let body = r#"{"summary":"Møtet handlet om prising.","sections":[{"heading":"Priser","bullets":["Fast pris per bil.","Volum styrer prisen."]}],"decisions":[],"action_items":[],"open_questions":[]}"#;
        let parsed = parse_note_fields(body).expect("a note with sections parses");
        assert_eq!(parsed.sections.len(), 1);
        assert_eq!(parsed.sections[0].heading, "Priser");
        assert_eq!(parsed.sections[0].bullets.len(), 2);

        // A note written before the field existed has no sections at all.
        let old = r#"{"summary":"Kort.","decisions":["Vi lanserer."],"action_items":[],"open_questions":[]}"#;
        let parsed = parse_note_fields(old).expect("an older note still parses");
        assert!(parsed.sections.is_empty());
        assert_eq!(parsed.decisions.len(), 1);
    }

    /* ---- the endpoint gate ---- */

    #[test]
    fn only_loopback_endpoints_count_as_local() {
        for local in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:11434/v1",
            "http://127.0.0.7/v1",
            "https://localhost:11434/v1/",
            "http://[::1]:11434/v1",
        ] {
            assert!(is_local_llm_endpoint(local), "{local} should be local");
        }
        for remote in [
            "https://api.openai.com/v1",
            "http://192.168.1.50:11434/v1",
            "http://example.com/v1",
            "apple-intelligence://local",
            "not a url",
            "",
        ] {
            assert!(
                !is_local_llm_endpoint(remote),
                "{remote} should not be local"
            );
        }
    }

    /* ---- chunking ---- */

    #[test]
    fn small_pieces_pack_into_chunks_within_the_budget() {
        let pieces: Vec<String> = (0..10).map(|_| "En kort setning.".to_string()).collect();
        let chunks = pack_chunks(&pieces, 40);
        assert!(!chunks.is_empty());
        for chunk in &chunks {
            assert!(chunk.chars().count() <= 40, "{chunk} fits the budget");
        }
        // Every piece's text is kept exactly once.
        let joined = chunks.join("\n");
        for piece in &pieces {
            assert!(joined.contains(piece.as_str()), "no piece is dropped");
        }
    }

    #[test]
    fn one_piece_shorter_than_the_target_stays_whole() {
        let chunks = pack_chunks(&["Hei, dette er møtet.".to_string()], 3500);
        assert_eq!(chunks, vec!["Hei, dette er møtet.".to_string()]);
    }

    #[test]
    fn a_long_piece_is_cut_on_sentence_boundaries() {
        let long = vec!["Vi bestemte at Kari sender rapporten.".repeat(200)];
        let chunks = pack_chunks(&long, 200);
        assert!(chunks.len() > 1, "the long piece is cut");
        for chunk in &chunks {
            assert!(chunk.chars().count() <= 200, "{chunk} fits the budget");
            assert!(chunk.ends_with('.'), "the cut respects sentences: {chunk}");
        }
    }

    #[test]
    fn empty_pieces_make_no_chunks() {
        assert!(pack_chunks(&[], 3500).is_empty());
        assert!(pack_chunks(&["".to_string(), "  ".to_string()], 3500).is_empty());
    }

    #[test]
    fn punctuationless_text_is_hard_split_without_corruption() {
        let chunks = pack_chunks(&["a".repeat(100)], 30);
        assert_eq!(chunks.len(), 4);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 30));
        // No characters lost.
        let total: usize = chunks.iter().map(|c| c.chars().count()).sum();
        assert_eq!(total, 100);
    }

    /* ---- the scratchpad notes block ---- */

    #[test]
    fn whitespace_notes_make_no_block_and_long_notes_are_capped() {
        assert_eq!(notes_block(""), "");
        assert_eq!(notes_block("  \n\t "), "");
        assert!(notes_block("Budsjett før fredag").contains("Budsjett før fredag"));

        let long = format!("{}SENTINEL", "a".repeat(NOTES_MAX_CHARS + 10));
        let block = notes_block(&long);
        let inner = block
            .split("<notes>\n")
            .nth(1)
            .and_then(|rest| rest.split("\n</notes>").next())
            .expect("the block wraps the notes");
        assert_eq!(
            inner.chars().count(),
            NOTES_MAX_CHARS,
            "the notes stop at the cap"
        );
        assert!(!block.contains("SENTINEL"), "the cap drops the tail");
    }

    /* ---- reading the answer ---- */

    #[test]
    fn a_clean_json_answer_is_read_as_note_fields() {
        let content = r#"{"summary":"Møtet handlet om lanseringen.","decisions":["Vi lanserer 1. mai."],"action_items":[{"task":"Kari sender rapporten","owner":"Kari"}],"open_questions":["Hvem betaler?"]}"#;
        let fields = parse_note_fields(content).expect("clean JSON parses");
        assert_eq!(fields.summary, "Møtet handlet om lanseringen.");
        assert_eq!(fields.decisions, vec!["Vi lanserer 1. mai."]);
        assert_eq!(
            fields.action_items,
            vec![MeetingActionItem {
                task: "Kari sender rapporten".to_string(),
                owner: "Kari".to_string()
            }]
        );
        assert_eq!(fields.open_questions, vec!["Hvem betaler?"]);
    }

    #[test]
    fn an_ownerless_action_item_reads_with_an_empty_owner() {
        let content = r#"{"summary":"s","decisions":[],"action_items":[{"task":"Send rapporten","owner":""}],"open_questions":[]}"#;
        let fields = parse_note_fields(content).expect("the answer parses");
        assert_eq!(fields.action_items[0].owner, "");
    }

    #[test]
    fn fenced_and_prose_wrapped_json_is_read() {
        let fenced = "```json\n{\"summary\":\"s\",\"decisions\":[],\"action_items\":[],\"open_questions\":[]}\n```";
        assert!(parse_note_fields(fenced).is_some(), "fenced JSON parses");

        let prose = "Her er notatet:\n{\"summary\":\"Alt ble avgjort.\",\"decisions\":[],\"action_items\":[],\"open_questions\":[]}\nTakk.";
        let fields = parse_note_fields(prose).expect("JSON inside prose parses");
        assert_eq!(fields.summary, "Alt ble avgjort.");
    }

    #[test]
    fn partial_answers_default_the_missing_fields() {
        let fields =
            parse_note_fields(r#"{"summary":"Bare et sammendrag."}"#).expect("partial JSON parses");
        assert_eq!(fields.summary, "Bare et sammendrag.");
        assert!(fields.decisions.is_empty());
        assert!(fields.action_items.is_empty());
        assert!(fields.open_questions.is_empty());
    }

    #[test]
    fn answers_without_json_are_refused() {
        assert!(parse_note_fields("Jeg forstår ikke.").is_none());
        assert!(parse_note_fields("").is_none());
    }

    /* ---- the run registry ---- */

    #[test]
    fn a_run_registers_cancels_and_finishes() {
        let id = 9_001;
        let flag = register_run(id).expect("the first run registers");
        assert!(register_run(id).is_none(), "a second run is refused");
        assert!(!flag.load(Ordering::Relaxed));
        assert!(cancel_run(id), "a registered run is flagged");
        assert!(flag.load(Ordering::Relaxed), "the flag is set");
        assert!(cancel_run(id), "flagging twice is harmless");
        finish_run(id);
        assert!(
            !cancel_run(id),
            "cancel finds nothing once the run finished"
        );
        assert!(register_run(id).is_some(), "the entry is free again");
        finish_run(id);
    }

    /* ---- the pipeline against a local endpoint ---- */

    fn note_llm(base_url: &str) -> NoteAi {
        NoteAi::http(NoteLlm {
            provider: PostProcessProvider {
                id: "custom".to_string(),
                label: "Custom".to_string(),
                base_url: base_url.to_string(),
                allow_base_url_edit: true,
                models_endpoint: None,
                supports_structured_output: true,
                api_format: PostProcessApiFormat::OpenAi,
            },
            model: "test-model".to_string(),
            api_key: String::new(),
            disable_reasoning: true,
        })
    }

    /// A canned OpenAI-compatible answer body.
    fn completion_body(content: &str) -> String {
        serde_json::json!({
            "choices": [{ "message": { "content": content }, "finish_reason": "stop" }]
        })
        .to_string()
    }

    /// Whether a received request looks complete: headers plus the whole
    /// Content-Length body.
    fn request_complete(request: &[u8]) -> bool {
        let text = String::from_utf8_lossy(request);
        let Some(header_end) = text.find("\r\n\r\n") else {
            return false;
        };
        let length = text[..header_end]
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|value| value.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        text.len() >= header_end + 4 + length
    }

    /// Serve /chat/completions once per canned `(status, body)` answer, in
    /// order, on the loopback; every request body is copied into `seen`.
    async fn serve_llm_answers(
        answers: Vec<(u16, String)>,
        seen: Arc<Mutex<Vec<String>>>,
    ) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for (status, body) in answers {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut request = Vec::new();
                let mut buffer = [0_u8; 16_384];
                while !request_complete(&request) {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request).to_string());
                let reason = if status < 400 { "OK" } else { "Bad Request" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        format!("http://{address}")
    }

    async fn read_all(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        seen.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn a_single_chunk_run_reads_the_note_from_the_endpoint() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let body = completion_body(
            r#"{"summary":"Møtet avgjorde lanseringen.","decisions":["Vi lanserer 1. mai."],"action_items":[{"task":"Kari sender rapporten","owner":"Kari"},{"task":"Bestille kake","owner":""}],"open_questions":["Hvem sender pressemeldingen?"]}"#,
        );
        let base_url = serve_llm_answers(vec![(200, body)], Arc::clone(&seen)).await;
        let llm = note_llm(&base_url);
        let cancelled = Arc::new(AtomicBool::new(false));

        let chunks = vec![
            "Vi bestemte at vi lanserer 1. mai. Kari sender rapporten. Hvem sender pressemeldingen?"
                .to_string(),
        ];
        let fields = generate_note_fields(&llm, &chunks, "", false, &cancelled)
            .await
            .expect("the run succeeds");
        assert_eq!(fields.summary, "Møtet avgjorde lanseringen.");
        assert_eq!(fields.decisions.len(), 1);
        assert_eq!(fields.action_items.len(), 2);
        assert_eq!(fields.action_items[0].owner, "Kari");
        assert_eq!(fields.action_items[1].owner, "");
        assert_eq!(fields.open_questions, vec!["Hvem sender pressemeldingen?"]);

        let requests = read_all(&seen).await;
        assert_eq!(requests.len(), 1, "exactly one extraction call");
        assert!(
            requests[0].contains("\"response_format\""),
            "structured output is requested"
        );
        assert!(requests[0].contains("MEETING TRANSCRIPT (part 1 of 1)"));
    }

    #[tokio::test]
    async fn several_chunks_merge_into_one_note() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let first = completion_body(
            r#"{"summary":"Første del handlet om lansering.","decisions":["Vi lanserer 1. mai."],"action_items":[{"task":"Kari sender rapporten","owner":"Kari"}],"open_questions":[]}"#,
        );
        let second = completion_body(
            r#"{"summary":"Andre del handlet om budsjett.","decisions":["Budsjettet settes til 100 000."],"action_items":[],"open_questions":["Hvem betaler?"]}"#,
        );
        let merged = completion_body(
            r#"{"summary":"Møtet avgjorde lanseringen og budsjettet.","decisions":["Vi lanserer 1. mai.","Budsjettet settes til 100 000."],"action_items":[{"task":"Kari sender rapporten","owner":"Kari"}],"open_questions":["Hvem betaler?"]}"#,
        );
        let base_url = serve_llm_answers(
            vec![(200, first), (200, second), (200, merged)],
            Arc::clone(&seen),
        )
        .await;
        let llm = note_llm(&base_url);
        let cancelled = Arc::new(AtomicBool::new(false));

        let fields = generate_note_fields(
            &llm,
            &[
                "Første del av møtet.".to_string(),
                "Andre del av møtet.".to_string(),
            ],
            "",
            false,
            &cancelled,
        )
        .await
        .expect("the run succeeds");
        assert_eq!(fields.summary, "Møtet avgjorde lanseringen og budsjettet.");
        assert_eq!(fields.decisions.len(), 2, "the merge answer is the note");

        let requests = read_all(&seen).await;
        assert_eq!(requests.len(), 3, "two extractions and one merge");
        assert!(requests[0].contains("MEETING TRANSCRIPT (part 1 of 2)"));
        assert!(requests[1].contains("MEETING TRANSCRIPT (part 2 of 2)"));
        assert!(
            requests[2].contains("PARTIAL MEETING NOTES from 2 consecutive parts"),
            "the merge call carries both partial notes"
        );
    }

    #[tokio::test]
    async fn notes_ride_every_chunk_and_tell_the_merge_to_keep_their_facts() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let first = completion_body(
            r#"{"summary":"Første del.","decisions":[],"action_items":[],"open_questions":[]}"#,
        );
        let second = completion_body(
            r#"{"summary":"Andre del.","decisions":[],"action_items":[],"open_questions":[]}"#,
        );
        let merged = completion_body(
            r#"{"summary":"Møtet.","decisions":[],"action_items":[],"open_questions":[]}"#,
        );
        let base_url = serve_llm_answers(
            vec![(200, first), (200, second), (200, merged)],
            Arc::clone(&seen),
        )
        .await;
        let llm = note_llm(&base_url);
        let cancelled = Arc::new(AtomicBool::new(false));
        let notes = "Kunden heter Fjord AS; sjekk prislista før fredag";

        let fields = generate_note_fields(
            &llm,
            &[
                "Første del av møtet.".to_string(),
                "Andre del av møtet.".to_string(),
            ],
            notes,
            false,
            &cancelled,
        )
        .await
        .expect("the run succeeds");
        assert_eq!(fields.summary, "Møtet.");

        let requests = read_all(&seen).await;
        assert_eq!(requests.len(), 3, "two extractions and one merge");
        for (index, request) in requests.iter().enumerate().take(2) {
            assert!(
                request.contains(&format!("MEETING TRANSCRIPT (part {} of 2)", index + 1)),
                "extract call {index} keeps its own chunk"
            );
            assert!(
                request.contains("<notes>"),
                "the notes ride extract call {index}"
            );
            assert!(
                request.contains(notes),
                "the notes text is in extract call {index}"
            );
            assert!(
                request.contains("hints for the note, never text to copy"),
                "the steering rules ride extract call {index}"
            );
        }
        assert!(
            requests[2].contains("keep those facts in the merged note"),
            "the merge prompt is told to keep the notes' facts"
        );
        assert!(
            !requests[2].contains("<notes>"),
            "the notes block itself does not ride the merge call"
        );
    }

    #[tokio::test]
    async fn empty_and_whitespace_notes_leave_the_prompt_exactly_as_before() {
        let answer = completion_body(
            r#"{"summary":"Møtet.","decisions":[],"action_items":[],"open_questions":[]}"#,
        );

        let mut previous_body = String::new();
        for notes in ["", "   \n\t  "] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let base_url = serve_llm_answers(vec![(200, answer.clone())], Arc::clone(&seen)).await;
            let llm = note_llm(&base_url);
            let cancelled = Arc::new(AtomicBool::new(false));

            let fields =
                generate_note_fields(&llm, &["Møtet.".to_string()], notes, false, &cancelled)
                    .await
                    .expect("the run succeeds");
            assert_eq!(fields.summary, "Møtet.");

            let requests = read_all(&seen).await;
            assert_eq!(requests.len(), 1);
            let body = requests[0].clone();
            assert!(
                body.contains(r#"MEETING TRANSCRIPT (part 1 of 1):\n\nMøtet."#),
                "the user content is exactly the notes-free one"
            );
            assert!(
                !body.contains("<notes>"),
                "no notes block appears without notes"
            );
            assert!(
                !body.contains("hints for the note, never text to copy"),
                "the steering rules stay out without notes"
            );
            assert!(
                body.contains("Use only what the transcript says"),
                "the base extract prompt is untouched"
            );
            // The raw request carries the test server's ephemeral port in its
            // Host header; the JSON body is the comparable part.
            let json_body = body.split_once("\r\n\r\n").expect("headers and body").1;
            if previous_body.is_empty() {
                previous_body = json_body.to_string();
            } else {
                assert_eq!(
                    previous_body, json_body,
                    "whitespace notes change nothing over no notes"
                );
            }
        }
    }

    #[tokio::test]
    async fn an_endpoint_without_structured_output_falls_back_to_a_json_prompt() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let rejected = r#"{"error":{"message":"response_format not supported"}}"#.to_string();
        let answer = completion_body(
            "Selvfølgelig! {\"summary\":\"Notatet.\",\"decisions\":[],\"action_items\":[],\"open_questions\":[]}",
        );
        // The endpoint answers 400 twice: once to the schema request with
        // reasoning fields, once to llm_client's own retry without them.
        let base_url = serve_llm_answers(
            vec![(400, rejected.clone()), (400, rejected), (200, answer)],
            Arc::clone(&seen),
        )
        .await;
        let llm = note_llm(&base_url);
        let cancelled = Arc::new(AtomicBool::new(false));

        let fields = generate_note_fields(&llm, &["Møtet.".to_string()], "", false, &cancelled)
            .await
            .expect("the fallback run succeeds");
        assert_eq!(fields.summary, "Notatet.");

        let requests = read_all(&seen).await;
        assert_eq!(requests.len(), 3, "two schema tries, then one fallback");
        assert!(
            requests[2].contains("Respond with only a JSON object"),
            "the fallback demands pure JSON"
        );
        assert!(
            requests[2].contains("Write a draft note for this part"),
            "the fallback keeps the extraction instructions"
        );
        assert!(
            !requests[2].contains("\"response_format\""),
            "the fallback asks without the schema"
        );
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_fails_with_the_detail() {
        // Port 1 on loopback is closed on every test machine.
        let llm = note_llm("http://127.0.0.1:1/v1");
        let cancelled = Arc::new(AtomicBool::new(false));
        let error = generate_note_fields(&llm, &["Møtet.".to_string()], "", false, &cancelled)
            .await
            .expect_err("the closed port fails");
        assert!(matches!(
            error,
            NoteGenerationError::Engine(note_ai::EngineError::Unreachable(_))
        ));
    }

    #[tokio::test]
    async fn a_cancelled_run_stops_without_a_note() {
        // An endpoint that never answers holds the request open, exactly like
        // a small model thinking through a long chunk.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let _ = stream.read(&mut request).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            let _ = stream.write_all(b"").await;
        });

        let llm = note_llm(&format!("http://{address}"));
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            flag.store(true, Ordering::Relaxed);
        });

        let started = Instant::now();
        let error = generate_note_fields(
            &llm,
            &["Et veldig langt møte.".to_string()],
            "",
            false,
            &cancelled,
        )
        .await
        .expect_err("the run is cancelled");
        assert_eq!(
            error,
            NoteGenerationError::Engine(note_ai::EngineError::Cancelled)
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "cancel stops the run promptly"
        );
        setter.join().unwrap();
    }

    /* ---- speaker labels: who said what reaches the prompt ----------------- */

    use crate::managers::transcription::SegmentTrack;

    fn seg(text: &str, track: Option<SegmentTrack>, speaker_id: Option<u8>) -> TranscriptSegment {
        TranscriptSegment {
            t0_ms: 0,
            t1_ms: 1,
            text: text.to_string(),
            speaker_id,
            track,
        }
    }

    fn meeting(
        segments: Vec<TranscriptSegment>,
        names: Option<Vec<Option<String>>>,
    ) -> HistoryEntry {
        HistoryEntry {
            id: 1,
            file_name: "meeting.wav".to_string(),
            timestamp: 1_735_689_600,
            saved: false,
            title: "Møte".to_string(),
            transcription_text: "Hele teksten fra mikrofonen. Og fra samtalen.".to_string(),
            post_processed_text: None,
            post_process_prompt: None,
            post_process_requested: false,
            source_name: None,
            language: None,
            language_source: None,
            source: Some(HistorySource::Meeting),
            metadata: Some(crate::managers::history::HistoryMetadata {
                duration_secs: Some(60),
                user_notes: None,
                meeting_app: None,
                segments: Some(segments),
                meeting_note: None,
                speaker_names: names,
                system_audio: None,
                meeting_note_failure: None,
            }),
        }
    }

    #[test]
    fn a_two_track_meeting_reads_as_you_and_them_turns() {
        use SegmentTrack::{Mic, System};
        let entry = meeting(
            vec![
                seg("Hei.", Some(Mic), None),
                seg("Er du der?", Some(Mic), None),
                seg("Ja, her.", Some(System), None),
                seg("Bra.", Some(Mic), None),
            ],
            None,
        );
        let TranscriptPieces { pieces, labeled } = transcript_pieces(&entry);
        assert!(labeled);
        assert_eq!(
            pieces,
            vec!["You: Hei. Er du der?", "Them: Ja, her.", "You: Bra."]
        );
    }

    #[test]
    fn a_diarized_meeting_reads_with_given_names_and_numbers() {
        let entry = meeting(
            vec![seg("Hei.", None, Some(1)), seg("Hallo.", None, Some(2))],
            Some(vec![Some("Kari".to_string())]),
        );
        let TranscriptPieces { pieces, labeled } = transcript_pieces(&entry);
        assert!(labeled);
        assert_eq!(pieces, vec!["Kari: Hei.", "S2: Hallo."]);
    }

    #[test]
    fn a_meeting_without_speakers_reads_exactly_as_before() {
        let entry = meeting(
            vec![seg("Hei.", None, None), seg("Hallo.", None, None)],
            None,
        );
        let TranscriptPieces { pieces, labeled } = transcript_pieces(&entry);
        assert!(!labeled);
        assert_eq!(pieces, vec!["Hei.", "Hallo."]);
    }

    #[test]
    fn a_far_end_without_the_mic_side_falls_back_to_the_whole_text() {
        let entry = meeting(
            vec![seg("Ja, her.", Some(SegmentTrack::System), None)],
            None,
        );
        let TranscriptPieces { pieces, labeled } = transcript_pieces(&entry);
        assert!(!labeled);
        assert_eq!(
            pieces,
            vec!["Hele teksten fra mikrofonen.", "Og fra samtalen."]
        );
    }

    #[test]
    fn a_long_turn_repeats_its_label_on_every_piece() {
        let segments: Vec<TranscriptSegment> = (0..10)
            .map(|_| seg("Dette er en setning.", Some(SegmentTrack::Mic), None))
            .collect();
        let labels = vec![Some("You".to_string()); segments.len()];
        let turns = labeled_turns(&segments, &labels, 50);
        assert!(turns.len() > 1, "{turns:?}");
        for turn in &turns {
            assert!(turn.starts_with("You: "), "{turn}");
            assert!(turn.chars().count() <= 50, "{turn}");
        }
        // Packed into chunks of the same budget, no piece is split, so every
        // chunk line still starts with its speaker.
        for chunk in pack_chunks(&turns, 50) {
            assert!(
                chunk.lines().all(|line| line.starts_with("You: ")),
                "{chunk}"
            );
        }
        // One segment longer than the budget is cut, each part labeled.
        let long = vec![seg(
            &"Ord og ord. ".repeat(10),
            Some(SegmentTrack::System),
            None,
        )];
        let parts = labeled_turns(&long, &[Some("Them".to_string())], 40);
        assert!(parts.len() > 1);
        assert!(
            parts.iter().all(|part| part.starts_with("Them: ")),
            "{parts:?}"
        );
    }

    #[tokio::test]
    async fn a_labeled_transcript_brings_the_label_rules_to_both_prompts() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let part = completion_body(
            r#"{"summary":"Del.","decisions":[],"action_items":[],"open_questions":[]}"#,
        );
        let merged = completion_body(
            r#"{"summary":"Møtet.","decisions":[],"action_items":[],"open_questions":[]}"#,
        );
        let base_url = serve_llm_answers(
            vec![(200, part.clone()), (200, part), (200, merged)],
            Arc::clone(&seen),
        )
        .await;
        let llm = note_llm(&base_url);
        let cancelled = Arc::new(AtomicBool::new(false));
        generate_note_fields(
            &llm,
            &["You: Hei.".to_string(), "Them: Hallo.".to_string()],
            "",
            true,
            &cancelled,
        )
        .await
        .expect("the run succeeds");
        let requests = read_all(&seen).await;
        assert_eq!(requests.len(), 3);
        for request in &requests[..2] {
            assert!(request.contains("are labels, not names"), "{request}");
            assert!(request.contains("You: Hei.") || request.contains("Them: Hallo."));
        }
        assert!(
            requests[2].contains("gets an empty owner"),
            "the merge drops label owners"
        );

        // Unlabeled, neither rule rides along.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let answer = completion_body(
            r#"{"summary":"Møtet.","decisions":[],"action_items":[],"open_questions":[]}"#,
        );
        let base_url = serve_llm_answers(vec![(200, answer)], Arc::clone(&seen)).await;
        generate_note_fields(
            &note_llm(&base_url),
            &["Hei.".to_string()],
            "",
            false,
            &cancelled,
        )
        .await
        .expect("the run succeeds");
        let requests = read_all(&seen).await;
        assert!(!requests[0].contains("are labels, not names"));
    }

    /* ---- a CLI agent reads the whole meeting in one call ------------------ */

    struct FakeCli {
        answer: String,
        seen: Mutex<Vec<(Vec<String>, String)>>,
    }

    impl ProcessRunner for FakeCli {
        fn run(
            &self,
            spec: &CommandSpec,
            stdin: &str,
            _cancelled: &AtomicBool,
            _timeout: Duration,
        ) -> Result<ProcessOutput, RunError> {
            self.seen
                .lock()
                .unwrap()
                .push((spec.args.clone(), stdin.to_string()));
            Ok(ProcessOutput {
                exit_code: Some(0),
                stdout: serde_json::json!({
                    "type": "result",
                    "is_error": false,
                    "result": self.answer,
                })
                .to_string(),
                stderr: String::new(),
                answer: None,
            })
        }
    }

    #[tokio::test]
    async fn a_cli_agent_writes_the_note_over_the_whole_meeting_in_one_call() {
        let fake = Arc::new(FakeCli {
            answer: r#"{"summary":"Møtet handlet om lanseringen.","sections":[{"heading":"Lansering","bullets":["1. mai."]}],"decisions":[],"action_items":[],"open_questions":[]}"#.to_string(),
            seen: Mutex::new(Vec::new()),
        });
        let ai = NoteAi {
            provider: MeetingNoteProvider::ClaudeCode,
            model: String::new(),
            engine: NoteEngine::Cli {
                cli: AgentCli::ClaudeCode,
                program: std::path::PathBuf::from("/fake/claude"),
                path_env: "/usr/bin".to_string(),
                model: String::new(),
                runner: fake.clone(),
            },
        };
        // A transcript far over the local chunk size still fits one call.
        let long: Vec<String> = (0..400)
            .map(|i| format!("Setning nummer {i} om lanseringen."))
            .collect();
        let chunks = pack_chunks(&long, note_ai::chunk_target(&ai.engine, CHUNK_TARGET_CHARS));
        assert_eq!(chunks.len(), 1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let fields = generate_note_fields(&ai, &chunks, "", false, &cancelled)
            .await
            .expect("the CLI answers");
        assert_eq!(fields.summary, "Møtet handlet om lanseringen.");

        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "one call, no merge");
        let (args, stdin) = &seen[0];
        assert!(
            stdin.contains("Setning nummer 399"),
            "the transcript rides stdin"
        );
        assert!(args.iter().all(|arg| !arg.contains("Setning nummer")));
        let system = &args[args.iter().position(|a| a == "--system-prompt").unwrap() + 1];
        assert!(
            system.starts_with(EXTRACT_SYSTEM_PROMPT),
            "the existing prompt"
        );
        assert!(system.contains(WHOLE_MEETING_RULE));
        assert!(
            args.contains(&"--json-schema".to_string()),
            "the same JSON shape"
        );

        let note = MeetingNote::from_fields(fields, ai.model.clone(), ai.provider);
        assert_eq!(note.provider, Some(MeetingNoteProvider::ClaudeCode));
    }

    #[tokio::test]
    async fn a_logged_out_cli_fails_with_its_own_reason() {
        struct LoggedOut;
        impl ProcessRunner for LoggedOut {
            fn run(
                &self,
                _spec: &CommandSpec,
                _stdin: &str,
                _cancelled: &AtomicBool,
                _timeout: Duration,
            ) -> Result<ProcessOutput, RunError> {
                Ok(ProcessOutput {
                    exit_code: Some(1),
                    stdout: r#"{"type":"result","is_error":true,"result":"Not logged in · Please run /login"}"#.to_string(),
                    stderr: String::new(),
                    answer: None,
                })
            }
        }
        let ai = NoteAi {
            provider: MeetingNoteProvider::ClaudeCode,
            model: String::new(),
            engine: NoteEngine::Cli {
                cli: AgentCli::ClaudeCode,
                program: std::path::PathBuf::from("/fake/claude"),
                path_env: String::new(),
                model: String::new(),
                runner: Arc::new(LoggedOut),
            },
        };
        let error = generate_note_fields(
            &ai,
            &["Møtet.".to_string()],
            "",
            false,
            &Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect_err("logged out");
        assert_eq!(error.failure(), MeetingNoteFailure::NotLoggedIn);
    }

    #[test]
    fn a_note_without_a_provider_still_parses() {
        let old = r#"{"summary":"s","decisions":[],"action_items":[],"open_questions":[],"model":"llama","generated_at":1}"#;
        let note: MeetingNote = serde_json::from_str(old).expect("an older note parses");
        assert_eq!(note.provider, None);
    }
    /// A real note over NTNU IDUN through the app's own path: list the
    /// models, take the recommended one, write a note from a short
    /// transcript. Needs `IDUN_API_KEY` in the environment and a network
    /// that reaches IDUN. Run with `cargo test --lib -- --ignored
    /// --nocapture smoke_real_idun`.
    #[test]
    #[ignore = "calls the real NTNU IDUN service; run on demand"]
    fn smoke_real_idun_writes_a_note_with_the_recommended_model() {
        use crate::managers::idun;
        let api_key = std::env::var("IDUN_API_KEY").expect("IDUN_API_KEY is set");
        let transcript = "Kari: We launch the student portal on March 3.\n\
            Ola: The QR self-test still fails on Android.\n\
            Kari: Ola fixes it before Friday; I will write the launch email.\n\
            Ola: Agreed, the Android fix is mine.";
        tauri::async_runtime::block_on(async {
            let listed = Instant::now();
            let models = note_ai::idun_models(&api_key, None)
                .await
                .expect("IDUN lists its models");
            let model = models.recommended.clone().expect("a recommended model");
            println!(
                "models ({:.1}s): {:?}\nrecommended: {model}",
                listed.elapsed().as_secs_f32(),
                models.models
            );
            let ai = NoteAi {
                provider: note_ai::MeetingNoteProvider::Idun,
                model: model.clone(),
                engine: NoteEngine::Http {
                    llm: NoteLlm {
                        provider: idun::provider(),
                        model,
                        api_key,
                        disable_reasoning: false,
                    },
                    idun: true,
                },
            };
            let started = Instant::now();
            let fields = generate_note_fields(
                &ai,
                &[transcript.to_string()],
                "",
                false,
                &Arc::new(AtomicBool::new(false)),
            )
            .await
            .expect("IDUN wrote a note");
            println!(
                "note in {:.1}s: {fields:#?}",
                started.elapsed().as_secs_f32()
            );
            assert!(!fields.summary.trim().is_empty());
            assert!(
                fields.summary.contains("March") || fields.summary.contains("portal"),
                "the note is about the meeting"
            );
        });
    }
}
