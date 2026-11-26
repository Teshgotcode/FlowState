//! `--transcribe-meeting`: the meeting job's audio pipeline without the
//! history entry, for tuning the echo check and the You/Them merge on audio
//! that did not come from a live call. It calls the job's own functions in
//! the job's order (speech map, chunked transcribe, restore, envelopes,
//! echo removal, merge, labels); only the database and diarization are left
//! out.

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tauri::{AppHandle, Manager};

use crate::audio_toolkit::read_wav_samples;
use crate::cli::CliArgs;
use crate::managers::meeting_echo::{envelope, remove_echo, EchoEvidence};
use crate::managers::speaker_labels::segment_labels;
use crate::managers::transcription::{
    ChunkControl, TranscriptSegment, Transcription, TranscriptionManager,
};
use crate::managers::transcription_jobs::merge_transcripts;
use crate::settings::get_settings;

struct Always;

impl ChunkControl for Always {
    fn proceed(&self) -> bool {
        true
    }
    fn progress(&self, _done: usize, _total: usize) {}
}

/// One track as the job decodes it: its speech only, back on the track's
/// own timeline.
fn decode_track(
    tm: &TranscriptionManager,
    samples: Vec<f32>,
) -> anyhow::Result<(Transcription, Vec<f32>)> {
    let env = envelope(&samples);
    let (samples, map) = tm.meeting_speech(samples);
    let mut out = tm
        .transcribe_in_chunks(samples, &Always, true)?
        .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
    if let Some(map) = &map {
        map.restore(&mut out.segments);
    }
    Ok((out, env))
}

fn rows(segments: &[TranscriptSegment]) -> Vec<serde_json::Value> {
    segments
        .iter()
        .map(|s| json!({"t0": s.t0_ms, "t1": s.t1_ms, "text": s.text}))
        .collect()
}

fn load(path: &Path) -> Result<Vec<f32>, i32> {
    read_wav_samples(path).map_err(|e| {
        eprintln!("error: cannot read {}: {e}", path.display());
        2
    })
}

pub fn run(app: &AppHandle, args: &CliArgs) -> i32 {
    let (Some(mic_path), Some(sys_path)) = (&args.transcribe_meeting, &args.system_wav) else {
        return 2;
    };
    let (mic, sys) = match (load(mic_path), load(sys_path)) {
        (Ok(m), Ok(s)) => (m, s),
        (Err(code), _) | (_, Err(code)) => return code,
    };
    let tm = app.state::<Arc<TranscriptionManager>>();
    let model_id = args
        .model
        .clone()
        .unwrap_or_else(|| get_settings(app).selected_model);
    if let Err(e) = tm.load_model_with_device(&model_id, args.device_index) {
        eprintln!("error: load_model('{model_id}') failed: {e}");
        return 1;
    }
    let result = (|| -> anyhow::Result<serde_json::Value> {
        let (mic_out, mic_env) = decode_track(&tm, mic)?;
        let (sys_out, sys_env) = decode_track(&tm, sys)?;
        let evidence = EchoEvidence::analyze(mic_env, sys_env, 0);
        let (kept, report) = remove_echo(mic_out.segments.clone(), &sys_out.segments, &evidence);
        let (_, merged) = merge_transcripts(
            kept.clone(),
            sys_out.segments.clone(),
            true,
            &mic_out.text,
            &sys_out.text,
        );
        let labels = segment_labels(&merged, None);
        let merged: Vec<_> = merged
            .iter()
            .zip(labels)
            .map(|(s, l)| json!({"t0": s.t0_ms, "t1": s.t1_ms, "label": l, "text": s.text}))
            .collect();
        Ok(json!({
            "model": model_id,
            "mic_raw": rows(&mic_out.segments),
            "system": rows(&sys_out.segments),
            "echo": {
                "examined": report.examined, "removed": report.removed,
                "lag_ms": report.lag_ms, "heard": report.heard,
                "windows": format!("{}/{}", report.correlated_windows, report.active_windows),
            },
            "mic_kept": rows(&kept),
            "merged": merged,
        }))
    })();
    match result {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    }
}
