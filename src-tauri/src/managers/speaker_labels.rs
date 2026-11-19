//! Who said a transcript segment, as one short label: what the note and the
//! ask put in front of a line, and what the CLI/MCP reader returns beside
//! it. The transcript window derives the same label in
//! `transcriptExport.ts` (localized there; the prompts keep it English).
//!
//! Precedence: the name the user gave the voice, then the track ("You" for
//! the microphone, "Them" for the system audio), then the diarized number
//! ("S2"). A mic track on which diarization told several voices apart is a
//! room of people, not just the user, so its segments keep their numbers
//! instead of all reading "You".

use crate::managers::transcription::{SegmentTrack, TranscriptSegment};

/// The microphone side of a two-track meeting: the user. English on
/// purpose; prompts are never translated.
pub const YOU: &str = "You";
/// The system-audio side of a two-track meeting: everyone heard through the
/// call.
pub const THEM: &str = "Them";

/// One label per segment, from its track and diarized speaker plus the
/// meeting's `speaker_names` (S1 is index 0). `None` where nothing is known,
/// which is every segment of a mic-only meeting that was never diarized.
pub fn labels_for(
    segments: &[(Option<SegmentTrack>, Option<u8>)],
    names: Option<&[Option<String>]>,
) -> Vec<Option<String>> {
    let mut mic_voices: Vec<u8> = segments
        .iter()
        .filter(|(track, _)| *track == Some(SegmentTrack::Mic))
        .filter_map(|(_, speaker)| *speaker)
        .collect();
    mic_voices.sort_unstable();
    mic_voices.dedup();
    let room = mic_voices.len() > 1;

    segments
        .iter()
        .map(|&(track, speaker)| {
            let named = speaker.and_then(|id| {
                names
                    .and_then(|names| names.get(usize::from(id).checked_sub(1)?))
                    .and_then(|name| name.as_deref())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
            });
            let numbered = speaker.map(|id| format!("S{id}"));
            match track {
                // The far end is never diarized; a stray number there would
                // be the mic's voice, so the track wins.
                Some(SegmentTrack::System) => Some(THEM.to_string()),
                Some(SegmentTrack::Mic) if room => named.or(numbered),
                Some(SegmentTrack::Mic) => named.or_else(|| Some(YOU.to_string())),
                None => named.or(numbered),
            }
        })
        .collect()
}

/// [`labels_for`] over an entry's own segments.
pub fn segment_labels(
    segments: &[TranscriptSegment],
    names: Option<&[Option<String>]>,
) -> Vec<Option<String>> {
    let keys: Vec<_> = segments
        .iter()
        .map(|segment| (segment.track, segment.speaker_id))
        .collect();
    labels_for(&keys, names)
}

/// A two-track meeting whose mic produced no timed segments (a model
/// without timestamps): the segments hold only the far end, and the user's
/// words live in the entry's text alone. Readers then use that text, so the
/// user's half is not silently missing.
pub fn mic_side_missing(segments: &[TranscriptSegment]) -> bool {
    segments.iter().any(|segment| segment.track.is_some())
        && !segments
            .iter()
            .any(|segment| segment.track == Some(SegmentTrack::Mic))
}

#[cfg(test)]
mod tests {
    use super::*;
    use SegmentTrack::{Mic, System};

    fn names(list: &[Option<&str>]) -> Vec<Option<String>> {
        list.iter().map(|name| name.map(str::to_string)).collect()
    }

    fn label_list(
        keys: &[(Option<SegmentTrack>, Option<u8>)],
        names: Option<&[Option<String>]>,
    ) -> Vec<Option<String>> {
        labels_for(keys, names)
    }

    #[test]
    fn a_two_track_meeting_reads_you_and_them() {
        let keys = [
            (Some(Mic), None),
            (Some(System), None),
            (Some(Mic), Some(1)),
        ];
        assert_eq!(
            label_list(&keys, None),
            names(&[Some("You"), Some("Them"), Some("You")])
        );
    }

    #[test]
    fn a_name_the_user_gave_beats_the_track_and_the_number() {
        let given = names(&[Some(" Kari "), None]);
        let keys = [(Some(Mic), Some(1)), (None, Some(1)), (None, Some(2))];
        assert_eq!(
            label_list(&keys, Some(&given)),
            names(&[Some("Kari"), Some("Kari"), Some("S2")])
        );
    }

    #[test]
    fn several_voices_on_the_mic_keep_their_numbers() {
        let keys = [
            (Some(Mic), Some(1)),
            (Some(Mic), Some(2)),
            (Some(System), None),
            (Some(Mic), None),
        ];
        assert_eq!(
            label_list(&keys, None),
            names(&[Some("S1"), Some("S2"), Some("Them"), None])
        );
    }

    #[test]
    fn the_far_end_stays_them_whatever_number_it_carries() {
        let given = names(&[Some("Kari")]);
        assert_eq!(
            label_list(&[(Some(System), Some(1))], Some(&given)),
            names(&[Some("Them")])
        );
    }

    #[test]
    fn a_mic_only_meeting_without_speakers_has_no_labels() {
        assert_eq!(
            label_list(&[(None, None), (None, None)], None),
            names(&[None, None])
        );
    }

    #[test]
    fn a_far_end_without_the_mic_side_is_spotted() {
        let segment = |track| TranscriptSegment {
            t0_ms: 0,
            t1_ms: 1,
            text: String::new(),
            speaker_id: None,
            track,
        };
        assert!(mic_side_missing(&[segment(Some(System))]));
        assert!(!mic_side_missing(&[
            segment(Some(System)),
            segment(Some(Mic))
        ]));
        assert!(!mic_side_missing(&[segment(None)]));
        assert!(!mic_side_missing(&[]));
    }

    #[test]
    fn stored_segments_without_a_track_read_unchanged() {
        let old: TranscriptSegment =
            serde_json::from_str(r#"{"t0_ms":0,"t1_ms":900,"text":"Hei.","speaker_id":2}"#)
                .expect("an old segment parses");
        assert_eq!(old.track, None);
        assert_eq!(old.speaker_id, Some(2));
        // An unlabeled segment writes no track field at all.
        let json = serde_json::to_string(&old).unwrap();
        assert!(!json.contains("track"), "{json}");

        let mut far = old;
        far.track = Some(System);
        let json = serde_json::to_string(&far).unwrap();
        assert!(json.contains(r#""track":"system""#), "{json}");
    }
}
