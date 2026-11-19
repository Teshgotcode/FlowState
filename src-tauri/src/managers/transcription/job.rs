//! Background transcription, always chunked: chunks are the unit of
//! progress, of yielding to dictation, and of retry.

use anyhow::Result;
use log::{debug, info, warn};
use std::time::Instant;
use transcribe_cpp::Transcript;

use super::speech_map::{keep_speech, SpeechMap};
use super::{
    agreed_language, engine_error, offset_segments, post_process_transcription_text,
    real_time_factor, samples_to_ms, timed_segments, BatchContext, TranscriptSegment,
    Transcription, TranscriptionManager,
};
use crate::audio_toolkit::chunking::Chunker;
use crate::engine_supervisor::EngineError;
use crate::managers::audio::{create_detector, create_smoothed_detector};
use crate::settings::get_settings;

/// Tries per chunk when a dictation's cancel interrupts it.
const MAX_CHUNK_ATTEMPTS: usize = 3;

/// Audio handed to the chunker at a time: the first chunk is transcribed
/// without scoring the whole file first. Cuts match the whole-file plan (a
/// rare short blip at a feed boundary can nudge one within its pause).
const FEED_SAMPLES: usize = 60 * 16_000;

/// What a background transcription asks of whoever runs it.
pub trait ChunkControl {
    /// Called before each feed to the chunker and before each chunk is
    /// decoded. Blocks while dictation is using the engine; `false` stops the
    /// transcription.
    fn proceed(&self) -> bool;
    /// `done` of `total` samples are transcribed.
    fn progress(&self, done: usize, total: usize);
}

impl TranscriptionManager {
    /// A meeting track's audio for the background job: only its speech, as
    /// the recording-time VAD would have kept it, and the map that puts the
    /// segments back on the track's own timeline. A meeting's files keep
    /// every frame so the two tracks line up; their silences are not worth
    /// decoding, and whisper invents text over long quiet stretches. With
    /// VAD off in settings, or a VAD that fails to run, the whole track is
    /// decoded as it is and there is no map.
    pub fn meeting_speech(&self, audio: Vec<f32>) -> (Vec<f32>, Option<SpeechMap>) {
        let settings = get_settings(&self.app_handle);
        if !settings.vad_enabled {
            return (audio, None);
        }
        let kept = create_smoothed_detector(settings.vad_backend, &self.app_handle)
            .and_then(|mut vad| keep_speech(&mut vad, &audio));
        match kept {
            Ok((speech, map)) => {
                info!(
                    "Meeting audio: decoding {:.1}s of speech out of {:.1}s",
                    speech.len() as f64 / 16_000.0,
                    audio.len() as f64 / 16_000.0
                );
                (speech, Some(map))
            }
            Err(e) => {
                warn!("Meeting audio: VAD failed, decoding the whole track: {e:#}");
                (audio, None)
            }
        }
    }

    /// Transcribe `audio` chunk by chunk with the selected model, one
    /// paragraph per chunk. `None` if `control` stopped it.
    pub fn transcribe_in_chunks(
        &self,
        audio: Vec<f32>,
        control: &dyn ChunkControl,
        restrict_to_spoken: bool,
    ) -> Result<Option<Transcription>> {
        let started = Instant::now();
        let total = audio.len();
        if total == 0 {
            return Ok(Some(Transcription {
                text: String::new(),
                language: None,
                segments: Vec::new(),
            }));
        }

        self.touch_activity();
        self.initiate_model_load();
        // Read once: the model can't change until the job ends.
        let BatchContext {
            settings,
            active_model,
            setup,
            ..
        } = self.batch_context(&audio, restrict_to_spoken)?;

        let backend = settings.vad_backend;
        let app_handle = self.app_handle.clone();
        let mut chunker = Chunker::new(Box::new(move || create_detector(backend, &app_handle)));
        let mut pieces = audio.chunks(FEED_SAMPLES);

        let mut transcripts: Vec<Transcript> = Vec::new();
        let mut done = 0;
        control.progress(done, total);
        loop {
            // Scoring waits out dictation too, and stops on cancel.
            if !control.proceed() {
                return Ok(None);
            }
            let (chunks, last) = match pieces.next() {
                Some(piece) => (chunker.push(piece), false),
                None => (chunker.finish(), true),
            };
            for chunk in chunks {
                let len = chunk.len();
                // The chunk decodes on its own, so its reported segment times
                // count from its start in the whole audio; shift them onto the
                // recording's timeline so they survive the join below.
                let offset_ms = samples_to_ms(done);
                let mut attempts = 0;
                let mut transcript = loop {
                    if !control.proceed() {
                        return Ok(None);
                    }
                    attempts += 1;
                    // A fresh mark per chunk: a dictation's cancel stops only
                    // the chunk it caught, which is then tried again.
                    let mark = self.engine.cancel_mark();
                    match self.run_batch(mark, chunk.clone(), &setup.run_options, &active_model) {
                        Ok(transcript) => break transcript,
                        Err(EngineError::Cancelled) if attempts < MAX_CHUNK_ATTEMPTS => {
                            warn!("A background chunk was cancelled; trying it again");
                        }
                        Err(e) => return Err(engine_error(e)),
                    }
                };
                offset_segments(&mut transcript.segments, offset_ms);
                transcripts.push(transcript);
                done += len;
                control.progress(done, total);
            }
            if last {
                break;
            }
        }

        debug!("Transcribed {} chunks in the background", transcripts.len());
        let language = setup.spoken_language(agreed_language(&transcripts).as_deref());
        // The chunks' segments are already offset to the recording's timeline,
        // so they only line up in order.
        let segments: Vec<TranscriptSegment> = transcripts
            .iter()
            .flat_map(|transcript| timed_segments(&transcript.segments))
            .collect();
        let paragraphs: Vec<String> = transcripts
            .into_iter()
            .map(|t| {
                let output_language = setup.output_language(&settings, t.language);
                post_process_transcription_text(
                    t.text,
                    &settings,
                    setup.custom_words_prompted(),
                    &output_language,
                    &setup.languages,
                )
            })
            .filter(|p| !p.trim().is_empty())
            .collect();

        let elapsed_secs = started.elapsed().as_secs_f64();
        let audio_secs = total as f64 / 16_000.0;
        info!(
            "Background transcription of {:.1}s of audio in {} paragraphs took {:.1}s ({:.1}x real time)",
            audio_secs,
            paragraphs.len(),
            elapsed_secs,
            real_time_factor(audio_secs, elapsed_secs)
        );
        Ok(Some(Transcription {
            text: paragraphs.join("\n\n"),
            language: Some(language),
            segments,
        }))
    }
}
