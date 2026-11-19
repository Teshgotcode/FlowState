//! A meeting's recording keeps every frame (its silences included), so its
//! segments sit on the wall clock beside the system track. Decoding those
//! silences would cost minutes of model time on a long meeting and invite the
//! phrases whisper invents over quiet audio. So the background job decodes
//! only the speech, cut out with the same smoothed VAD a recording uses, and
//! a [`SpeechMap`] puts the segments back on the recording's timeline.

use anyhow::Result;

use super::TranscriptSegment;
use crate::audio_toolkit::constants;
use crate::audio_toolkit::vad::{VadFrame, VoiceActivityDetector};

const SAMPLES_PER_MS: i64 = constants::WHISPER_SAMPLE_RATE as i64 / 1000;

/// One run of kept speech: `len` samples that start at `kept` in the speech
/// audio and at `at` in the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    kept: usize,
    at: usize,
    len: usize,
}

/// Where each stretch of the speech-only audio sits in the recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpeechMap {
    spans: Vec<Span>,
}

/// The speech in `audio` as `vad` keeps it, joined without the silences,
/// and the map back to `audio`'s timeline. A trailing partial frame (under
/// one VAD frame, ~32 ms) is left out.
pub fn keep_speech(
    vad: &mut dyn VoiceActivityDetector,
    audio: &[f32],
) -> Result<(Vec<f32>, SpeechMap)> {
    let frame_samples = vad.frame_samples();
    let mut speech = Vec::new();
    let mut map = SpeechMap::default();
    for (i, frame) in audio.chunks_exact(frame_samples).enumerate() {
        let VadFrame::Speech(kept) = vad.push_frame(frame)? else {
            continue;
        };
        // A smoothed detector hands back its pre-roll with the frame that
        // starts speech: always the audio just before, ending with this frame.
        let end = (i + 1) * frame_samples;
        let at = end - kept.len();
        match map.spans.last_mut() {
            Some(last) if last.at + last.len == at => last.len += kept.len(),
            _ => map.spans.push(Span {
                kept: speech.len(),
                at,
                len: kept.len(),
            }),
        }
        speech.extend_from_slice(kept);
    }
    Ok((speech, map))
}

impl SpeechMap {
    /// The recording time of `ms` into the speech audio. A time on the seam
    /// between two runs belongs to the later run when it starts a segment
    /// and to the earlier one when it ends a segment, so no segment grows
    /// across a silence it does not contain.
    fn restore_ms(&self, ms: i64, ends_segment: bool) -> i64 {
        if self.spans.is_empty() {
            return ms;
        }
        let sample = (ms.max(0) * SAMPLES_PER_MS) as usize;
        let index = self.spans.partition_point(|span| {
            let end = span.kept + span.len;
            if ends_segment {
                end < sample
            } else {
                end <= sample
            }
        });
        let span = self.spans[index.min(self.spans.len() - 1)];
        let into = sample.saturating_sub(span.kept).min(span.len);
        ((span.at + into) as i64) / SAMPLES_PER_MS
    }

    /// Move segments timed on the speech audio onto the recording's timeline.
    pub fn restore(&self, segments: &mut [TranscriptSegment]) {
        for segment in segments {
            segment.t0_ms = self.restore_ms(segment.t0_ms, false);
            // A zero-length segment on a seam would otherwise end in the
            // earlier run, before it starts in the later one.
            segment.t1_ms = self.restore_ms(segment.t1_ms, true).max(segment.t0_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_toolkit::vad::SmoothedVad;

    /// 1 ms frames: a frame whose first sample is positive is speech.
    struct SignVad;

    impl VoiceActivityDetector for SignVad {
        fn push_frame<'a>(&'a mut self, frame: &'a [f32]) -> Result<VadFrame<'a>> {
            Ok(if frame[0] > 0.0 {
                VadFrame::Speech(frame)
            } else {
                VadFrame::Noise
            })
        }

        fn frame_samples(&self) -> usize {
            SAMPLES_PER_MS as usize
        }
    }

    /// Audio of `ms` milliseconds, speech in the given millisecond ranges.
    fn audio(ms: usize, speech: &[(usize, usize)]) -> Vec<f32> {
        let per_ms = SAMPLES_PER_MS as usize;
        (0..ms * per_ms)
            .map(|i| {
                let at = i / per_ms;
                if speech.iter().any(|&(start, end)| at >= start && at < end) {
                    1.0
                } else {
                    0.0
                }
            })
            .collect()
    }

    fn segment(t0_ms: i64, t1_ms: i64) -> TranscriptSegment {
        TranscriptSegment {
            t0_ms,
            t1_ms,
            text: String::new(),
            speaker_id: None,
            track: None,
        }
    }

    #[test]
    fn only_the_speech_is_kept_and_its_segments_go_back_to_the_wall_clock() {
        // A minute of meeting: speech at 1-3 s and at 50-52 s, silence between.
        let recording = audio(60_000, &[(1_000, 3_000), (50_000, 52_000)]);
        let (speech, map) = keep_speech(&mut SignVad, &recording).unwrap();
        assert_eq!(speech.len(), 4_000 * SAMPLES_PER_MS as usize);
        assert!(speech.iter().all(|&s| s > 0.0), "no silence is decoded");

        // Segments the model times on the 4 s of speech it was given.
        let mut segments = vec![segment(0, 2_000), segment(2_000, 3_500)];
        map.restore(&mut segments);
        assert_eq!(
            segments,
            vec![segment(1_000, 3_000), segment(50_000, 51_500)]
        );
    }

    #[test]
    fn a_segment_spanning_a_seam_covers_the_silence_between() {
        let recording = audio(10_000, &[(0, 1_000), (5_000, 6_000)]);
        let (_, map) = keep_speech(&mut SignVad, &recording).unwrap();
        let mut segments = vec![segment(500, 1_500)];
        map.restore(&mut segments);
        assert_eq!(segments, vec![segment(500, 5_500)]);
    }

    #[test]
    fn a_smoothed_detectors_pre_roll_lands_where_it_was_recorded() {
        // Two frames of pre-roll, one of hangover, onset after one frame.
        let mut vad = SmoothedVad::new(Box::new(SignVad), 2, 1, 1);
        let recording = audio(20, &[(10, 12)]);
        let (speech, map) = keep_speech(&mut vad, &recording).unwrap();
        // 8-12 ms (pre-roll + speech) and 12-13 ms (hangover).
        assert_eq!(speech.len(), 5 * SAMPLES_PER_MS as usize);
        let mut segments = vec![segment(0, 5)];
        map.restore(&mut segments);
        assert_eq!(segments, vec![segment(8, 13)]);
    }

    #[test]
    fn a_zero_length_segment_on_a_seam_never_ends_before_it_starts() {
        let recording = audio(10_000, &[(0, 1_000), (5_000, 6_000)]);
        let (_, map) = keep_speech(&mut SignVad, &recording).unwrap();
        let mut segments = vec![segment(1_000, 1_000)];
        map.restore(&mut segments);
        assert_eq!(segments, vec![segment(5_000, 5_000)]);
    }

    #[test]
    fn audio_without_speech_keeps_nothing_and_maps_nothing() {
        let (speech, map) = keep_speech(&mut SignVad, &audio(5_000, &[])).unwrap();
        assert!(speech.is_empty());
        let mut segments = vec![segment(10, 20)];
        map.restore(&mut segments);
        assert_eq!(segments, vec![segment(10, 20)]);
    }
}
