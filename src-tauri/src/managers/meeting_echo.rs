//! Echo removal for a two-track meeting: without headphones the mic hears the
//! far end's voice from the speakers, so the same words land on both tracks.
//! The system track is the clean copy, so only the mic's copy is ever
//! dropped, and only when two independent layers agree:
//!
//! 1. **Audio.** A 10 ms loudness envelope of each track (built before the
//!    samples go to the transcriber; the raw audio is not kept). Their voice
//!    on the mic makes the mic's envelope follow the system's, a little late.
//!    The lag is found by cross-correlating the two envelopes over ±2 s
//!    (the stored offset between the tracks is only roughly right), first
//!    over the whole meeting and then per five-minute piece, so the slow
//!    drift between two audio clocks over a long meeting is followed. At the
//!    tracked lag, 2 s windows say whether the mic followed their track, and
//!    each mic line is judged on its own span: did the mic follow, and was
//!    it no louder than the leak usually is (the user's own voice over theirs
//!    is much louder than the leak).
//! 2. **Words.** The mic line must also be a near copy of what they said at
//!    that moment (word overlap with their time-overlapping lines).
//!
//! With headphones there is no leak, the audio layer finds no echo, and
//! nothing is touched: a short reply that repeats their words is then the
//! user's own. A line the user said over the far end (double-talk) is far
//! louder than the leak and stays. A line that is only partly echo is kept
//! whole: trimming it would need word timings the segments do not carry.
//!
//! Ported from Yogurt (MIT, Copyright (c) 2026 Frigade): `asr/echoDetect.ts`
//! (envelope windows, the per-line verdict and its constants) and
//! `asr/echo.ts` (the word match and its thresholds). Offline, both tracks
//! are complete, so the lag is estimated from the whole recording instead of
//! Yogurt's live one-sided 0-300 ms search.
//!
//! Every threshold below is Yogurt's, tuned on their capture chain, or a new
//! one picked on synthetic signals. **None is tuned for FlowState yet**:
//! that needs one real call recorded through speakers and one through
//! headphones.

use std::collections::HashMap;

use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
use crate::managers::transcription::TranscriptSegment;

// ---- Audio layer --------------------------------------------------------
// Untuned pending a real speaker-vs-headphones recording.

/// One envelope block.
const BLOCK_MS: i64 = 10;
const BLOCK_SAMPLES: usize = (WHISPER_SAMPLE_RATE as usize / 1000) * BLOCK_MS as usize;
/// A verdict window: 2 s (echoDetect.ts WINDOW_BLOCKS).
const WINDOW_BLOCKS: i64 = 200;
/// The lag search for the whole meeting: ±2 s around the stored offset,
/// which can be a few hundred ms off either way (device start-up).
const MAX_LAG_BLOCKS: i64 = 200;
/// A piece of the meeting with its own lag, so clock drift (up to ~0.5 s
/// over two hours between two devices) is followed: 5 min.
const PIECE_BLOCKS: i64 = 30_000;
/// A piece's lag is searched this far either side of the meeting's lag.
const MAX_DRIFT_BLOCKS: i64 = 100;
/// A piece (or the meeting) gives a lag only with this much of their speech
/// in it: 15 s.
const PIECE_MIN_SPEAKING: usize = 1_500;
/// ... and only when the log envelopes correlate at least this well at the
/// peak. On synthetic tracks independent speech peaked at 0.07 and a leak
/// at 2% of their level (with the user taking turns) at 0.37.
const LAG_PEAK_CORR: f64 = 0.2;
/// Their track is speaking in a block from this level up; the mic shows
/// something from this level up (echoDetect.ts THEM_LOUD, ME_SOME). The
/// mic's level is also the floor under the log envelopes.
const THEM_LOUD: f32 = 0.004;
const ME_SOME: f32 = 0.0006;
/// A window or a line where the mic follows their track at least this well
/// (Pearson, linear envelopes) is correlated (echoDetect.ts CORRELATED).
const CORRELATED: f64 = 0.6;
/// A window is judged only with this many blocks of their speech in it.
const WINDOW_MIN_SPEAKING: usize = 20;
/// Echo in the meeting: at least this many windows with both sides
/// active, and this share of them correlated at the tracked lag
/// (echoDetect.ts MIN_ACTIVE, MIN_RATE).
const MIN_ACTIVE: usize = 10;
const MIN_RATE: f64 = 0.4;
/// A line is judged on its own audio only with this many blocks of their
/// speech inside it (echoDetect.ts LINE_MIN_SPEAKING).
const LINE_MIN_SPEAKING: usize = 20;
/// The lag may move this many blocks around the tracked one inside a window
/// or a line (echoDetect.ts LAG_SLACK).
const LAG_SLACK: i64 = 2;
/// The mic over a whole line may be this many times the leak's usual level
/// and still be judged by its words (echoDetect.ts LOUD_RATIO).
const LOUD_RATIO: f64 = 2.0;
/// Nothing on the mic but their voice (echoDetect.ts PURE_*).
const PURE_CORR: f64 = 0.8;
const PURE_RATIO: f64 = 1.5;
const PURE_COVER: f64 = 0.4;

// ---- Word layer ----------------------------------------------------------
// echo.ts constants, untuned pending a real speaker-vs-headphones recording.

/// Their lines within this distance of a mic line can be its source.
const WORD_WINDOW_MS: i64 = 1_500;
/// A long line (8+ words) is a copy at this share of its words in theirs.
const THRESHOLD: f64 = 0.6;
const LONG_TOKENS: usize = 8;
/// 6 or 7 words need more.
const MID_THRESHOLD: f64 = 0.8;
const MID_TOKENS: usize = 6;
/// 3 to 5 words: nearly whole.
const SHORT_THRESHOLD: f64 = 0.95;
/// Against several of their lines joined.
const JOINED_THRESHOLD: f64 = 0.75;
/// Shorter lines are never compared by words.
const MIN_TOKENS: usize = 3;
/// A mic line that starts later than this after their line ended is the
/// user's own read-back, not the speakers' tail.
const TAIL_MS: i64 = 500;
/// A line the audio calls pure still needs this many shared words.
const PURE_SHARED: usize = 3;

/// The user's own short replies, English (echo.ts ACK) and Norwegian: a
/// line of nothing else is never dropped, however well it fits theirs.
#[rustfmt::skip]
const ACK: &[&str] = &[
    // English, from echo.ts.
    "yeah", "yes", "yep", "yup", "no", "nope", "right", "okay", "ok", "sure", "exactly", "true",
    "agreed", "fine", "great", "good", "thanks", "thank", "you", "please", "sorry", "absolutely",
    "definitely", "indeed", "correct", "cool", "perfect", "hi", "hello", "bye", "alright", "well",
    "so", "and", "but", "i", "me", "too", "also",
    // Norwegian.
    "ja", "jo", "joa", "jepp", "japp", "nei", "neida", "jada", "okei", "oki", "greit", "akkurat",
    "nettopp", "riktig", "rett", "stemmer", "sant", "enig", "klart", "selvfølgelig", "absolutt",
    "definitivt", "fint", "flott", "bra", "supert", "perfekt", "kult", "takk", "tusen", "hei",
    "hallo", "ha", "hade", "morn", "snakkes", "unnskyld", "beklager", "så", "og", "men", "jeg",
    "meg", "du", "deg", "også", "det", "er", "nemlig", "mhm", "mm",
];

/// Sounds that are not words (echo.ts FILLER, plus Norwegian ones).
fn is_filler(word: &str) -> bool {
    fn run(word: &str, head: &str, tail: char) -> bool {
        word.strip_prefix(head)
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c == tail))
    }
    run(word, "u", 'm')
        || run(word, "u", 'h')
        || run(word, "h", 'm')
        || run(word, "m", 'm')
        || matches!(
            word,
            "mhm" | "erm" | "ah" | "oh" | "eh" | "huh" | "ehm" | "øh" | "øhm" | "æh" | "æhm"
        )
}

fn is_ack(word: &str) -> bool {
    ACK.contains(&word)
}

/// A track's loudness: the RMS of each 10 ms block of 16 kHz mono audio.
/// A two-hour track is 720k values (2.9 MB).
pub fn envelope(pcm: &[f32]) -> Vec<f32> {
    pcm.chunks(BLOCK_SAMPLES)
        .map(|block| {
            let energy: f32 = block.iter().map(|s| s * s).sum();
            (energy / block.len() as f32).sqrt()
        })
        .collect()
}

/// What a mic line's own audio says (echoDetect.ts `over`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Moment {
    /// The mic followed their track over the line.
    correlated: bool,
    /// The mic was no louder than the leak usually is.
    loud: bool,
    /// Nothing on the mic but their voice from the speakers.
    pure: bool,
}

/// The audio layer's findings for one meeting.
pub struct EchoEvidence {
    mic: Vec<f32>,
    sys: Vec<f32>,
    /// Where the system envelope's first block sits on the meeting's
    /// timeline, in blocks.
    sys_shift: i64,
    /// Reliable pieces: (centre on the meeting timeline, lag), in blocks.
    /// The mic's copy of their block `j` sits at `j + lag`.
    track: Vec<(i64, i64)>,
    /// Per window of their track: the mic followed it.
    correlated: Vec<bool>,
    /// The leak's usual level on the mic, as a share of their track's.
    gain: f64,
    active: usize,
    correlated_windows: usize,
    /// The meeting-wide lag, when the whole recording gave one.
    global_lag: Option<i64>,
}

/// What [`remove_echo`] did, for the log. No transcript text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EchoReport {
    pub examined: usize,
    pub removed: usize,
    /// The meeting-wide lag of the mic's copy behind their track, in ms.
    pub lag_ms: Option<i64>,
    /// The audio layer heard echo in this meeting.
    pub heard: bool,
    pub active_windows: usize,
    pub correlated_windows: usize,
}

impl EchoEvidence {
    /// Compare the two envelopes. `sys_offset_ms` is where the system
    /// track's first frame sits on the meeting's (the mic's) timeline.
    pub fn analyze(mic: Vec<f32>, sys: Vec<f32>, sys_offset_ms: i64) -> Self {
        let mut ev = EchoEvidence {
            mic,
            sys,
            sys_shift: sys_offset_ms.div_euclid(BLOCK_MS),
            track: Vec::new(),
            correlated: Vec::new(),
            gain: 0.0,
            active: 0,
            correlated_windows: 0,
            global_lag: None,
        };
        let start = ev.sys_shift;
        let end = ev.sys_shift + ev.sys.len() as i64;
        let floor = f64::from(ME_SOME);
        let mic_log: Vec<f64> = ev
            .mic
            .iter()
            .map(|&v| (f64::from(v) + floor).ln())
            .collect();
        let Some((global, global_corr)) = ev.lag_peak(&mic_log, start, end, 0, MAX_LAG_BLOCKS)
        else {
            return ev;
        };
        if global_corr >= LAG_PEAK_CORR {
            ev.global_lag = Some(global);
        }
        // Each piece finds its own lag near the meeting's: the meeting-wide
        // peak is smeared by drift, but sits within it.
        let mut from = start;
        while from < end {
            let to = (from + PIECE_BLOCKS).min(end);
            if let Some((lag, corr)) = ev.lag_peak(&mic_log, from, to, global, MAX_DRIFT_BLOCKS) {
                if corr >= LAG_PEAK_CORR {
                    ev.track.push(((from + to) / 2, lag));
                }
            }
            from = to;
        }
        if ev.track.is_empty() {
            return ev;
        }
        ev.judge_windows();
        ev
    }

    /// Their track's level at block `j` of the meeting's timeline.
    fn sys_at(&self, j: i64) -> f32 {
        usize::try_from(j - self.sys_shift)
            .ok()
            .and_then(|i| self.sys.get(i))
            .copied()
            .unwrap_or(0.0)
    }

    fn mic_at(&self, i: i64) -> f32 {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.mic.get(i))
            .copied()
            .unwrap_or(0.0)
    }

    /// The lag (blocks, within `centre ± radius`) at which the mic's log
    /// envelope best follows their track's over their speech in
    /// `[from, to)`, and that correlation. The log keeps the user's loud
    /// words over theirs (double-talk) from swamping the faint leak. `None`
    /// with too little of their speech.
    fn lag_peak(
        &self,
        mic_log: &[f64],
        from: i64,
        to: i64,
        centre: i64,
        radius: i64,
    ) -> Option<(i64, f64)> {
        let floor = f64::from(ME_SOME);
        let silent = floor.ln();
        let speaking: Vec<i64> = (from..to)
            .filter(|&j| self.sys_at(j) >= THEM_LOUD)
            .collect();
        if speaking.len() < PIECE_MIN_SPEAKING {
            return None;
        }
        let x: Vec<f64> = speaking
            .iter()
            .map(|&j| (f64::from(self.sys_at(j)) + floor).ln())
            .collect();
        let mut best: Option<(i64, f64)> = None;
        for lag in centre - radius..=centre + radius {
            let y: Vec<f64> = speaking
                .iter()
                .map(|&j| {
                    usize::try_from(j + lag)
                        .ok()
                        .and_then(|i| mic_log.get(i))
                        .copied()
                        .unwrap_or(silent)
                })
                .collect();
            let c = pearson(&x, &y);
            if best.map_or(true, |(_, b)| c > b) {
                best = Some((lag, c));
            }
        }
        best
    }

    /// The tracked lag around block `j` of the meeting: the pieces' lags,
    /// linear between their centres and flat beyond the outer ones.
    fn lag_at(&self, j: i64) -> Option<i64> {
        let (first, last) = (self.track.first()?, self.track.last()?);
        if j <= first.0 {
            return Some(first.1);
        }
        if j >= last.0 {
            return Some(last.1);
        }
        let k = self.track.partition_point(|&(c, _)| c <= j);
        let ((c0, l0), (c1, l1)) = (self.track[k - 1], self.track[k]);
        let t = (j - c0) as f64 / (c1 - c0) as f64;
        Some((l0 as f64 + t * (l1 - l0) as f64).round() as i64)
    }

    /// The 2 s windows of their track (echoDetect.ts `check`): active when
    /// both sides carry sound, correlated when the mic follows their speech
    /// at the tracked lag. Then the leak's usual level.
    fn judge_windows(&mut self) {
        let windows = (self.sys.len() as i64 + WINDOW_BLOCKS - 1) / WINDOW_BLOCKS;
        let mut correlated = vec![false; windows as usize];
        let mut ratios = Vec::new();
        for (w, flag) in correlated.iter_mut().enumerate() {
            let from = self.sys_shift + w as i64 * WINDOW_BLOCKS;
            let to = from + WINDOW_BLOCKS;
            let Some(lag) = self.lag_at((from + to) / 2) else {
                continue;
            };
            let them: Vec<f32> = (from..to).map(|j| self.sys_at(j)).collect();
            let mic_mean = mean((from..to).map(|j| self.mic_at(j + lag)));
            if mean(them.iter().copied()) < f64::from(THEM_LOUD) || mic_mean < f64::from(ME_SOME) {
                continue;
            }
            self.active += 1;
            let speaking: Vec<i64> = (from..to)
                .filter(|&j| self.sys_at(j) >= THEM_LOUD)
                .collect();
            if speaking.len() < WINDOW_MIN_SPEAKING {
                continue;
            }
            let (corr, best) = self.best_near(&speaking, lag);
            if corr >= CORRELATED {
                *flag = true;
                self.correlated_windows += 1;
                let t = mean(speaking.iter().map(|&j| self.sys_at(j)));
                let m = mean(speaking.iter().map(|&j| self.mic_at(j + best)));
                ratios.push(m / t);
            }
        }
        self.correlated = correlated;
        ratios.sort_by(f64::total_cmp);
        self.gain = ratios.get(ratios.len() / 2).copied().unwrap_or(0.0);
    }

    /// The best linear correlation of the mic with their blocks `js` within
    /// `lag ± LAG_SLACK`, and the lag it was found at.
    fn best_near(&self, js: &[i64], lag: i64) -> (f64, i64) {
        let x: Vec<f64> = js.iter().map(|&j| f64::from(self.sys_at(j))).collect();
        let mut best = (f64::MIN, lag);
        for l in lag - LAG_SLACK..=lag + LAG_SLACK {
            let y: Vec<f64> = js.iter().map(|&j| f64::from(self.mic_at(j + l))).collect();
            let c = pearson(&x, &y);
            if c > best.0 {
                best = (c, l);
            }
        }
        best
    }

    /// Echo heard in this meeting: enough active windows, and a steady
    /// share of them correlated at the tracked lag.
    pub fn heard(&self) -> bool {
        self.active >= MIN_ACTIVE && self.correlated_windows as f64 / self.active as f64 >= MIN_RATE
    }

    /// The window of their track holding the source of the mic's moment
    /// `mic_ms` was correlated.
    fn correlated_at(&self, mic_ms: i64, lag: i64) -> bool {
        let j = mic_ms.div_euclid(BLOCK_MS) - lag - self.sys_shift;
        j >= 0
            && self
                .correlated
                .get((j / WINDOW_BLOCKS) as usize)
                .copied()
                .unwrap_or(false)
    }

    /// A mic line judged on its own span (echoDetect.ts `over`), the
    /// pauses included: the user's own words in them pull the correlation
    /// down and the level up, as they should.
    fn over(&self, t0_ms: i64, t1_ms: i64, lag: i64) -> Moment {
        let a = t0_ms.div_euclid(BLOCK_MS) - lag;
        let b = (t1_ms + BLOCK_MS - 1).div_euclid(BLOCK_MS) - lag;
        let speaking = (a..b).filter(|&j| self.sys_at(j) >= THEM_LOUD).count();
        if speaking < LINE_MIN_SPEAKING || self.gain <= 0.0 {
            return Moment::default();
        }
        let span: Vec<i64> = (a..b).collect();
        let (corr, best) = self.best_near(&span, lag);
        let them = mean(span.iter().map(|&j| self.sys_at(j)));
        let mic = mean(span.iter().map(|&j| self.mic_at(j + best)));
        let ratio = mic / them;
        let cover = speaking as f64 / span.len().max(1) as f64;
        Moment {
            correlated: corr >= CORRELATED,
            loud: ratio <= LOUD_RATIO * self.gain,
            pure: corr >= PURE_CORR && ratio <= PURE_RATIO * self.gain && cover >= PURE_COVER,
        }
    }
}

fn mean(xs: impl Iterator<Item = f32>) -> f64 {
    let (sum, n) = xs.fold((0.0, 0usize), |(s, n), x| (s + f64::from(x), n + 1));
    if n == 0 {
        0.0
    } else {
        sum / n as f64
    }
}

fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    if n == 0 {
        return 0.0;
    }
    let ma = a[..n].iter().sum::<f64>() / n as f64;
    let mb = b[..n].iter().sum::<f64>() / n as f64;
    let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
    for i in 0..n {
        let (x, y) = (a[i] - ma, b[i] - mb);
        cov += x * y;
        va += x * x;
        vb += y * y;
    }
    if va > 0.0 && vb > 0.0 {
        cov / (va * vb).sqrt()
    } else {
        0.0
    }
}

// ---- Word layer ----------------------------------------------------------

/// Words, lowercased, without punctuation (echo.ts `tokens`). Text without
/// spaces (Japanese, Chinese) is compared by character.
fn tokens(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    for word in lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if word.chars().any(is_cjk) {
            out.extend(word.chars().map(String::from));
        } else {
            out.push(word.to_string());
        }
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF // Hiragana, Katakana
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF)
    // Han
}

/// How many of `a`'s words `b` has too, each counted as often as it appears
/// in both (echo.ts `sharedTokens`).
fn shared(a: &[String], b: &[String]) -> usize {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for w in b {
        *left.entry(w).or_default() += 1;
    }
    a.iter()
        .filter(|w| match left.get_mut(w.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        })
        .count()
}

/// Share of the shorter text's words the other has too (echo.ts
/// `tokenOverlap`).
fn overlap(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    shared(a, b) as f64 / a.len().min(b.len()) as f64
}

/// One of their lines, moved to where its copy would sit on the mic.
struct Theirs {
    t0_ms: i64,
    t1_ms: i64,
    words: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Confidence {
    High,
    Uncertain,
}

/// Is this mic line a copy of what they said around the same time (echo.ts
/// `echoMatch`)? `moment` is the line's own audio, `in_window` whether a
/// window holding it was correlated.
fn echo_match(
    t0_ms: i64,
    t1_ms: i64,
    mine: &[String],
    them: &[Theirs],
    moment: Moment,
    in_window: bool,
) -> Option<Confidence> {
    if !(moment.correlated || in_window) || !moment.loud {
        return None;
    }
    // Not in echo.ts: a line of nothing but short replies is the user's own
    // at any length ("ja ja, det stemmer"); dropping is permanent here.
    if mine.is_empty() || mine.iter().all(|w| is_ack(w)) {
        return None;
    }
    let overlaps = |o: &Theirs| o.t0_ms < t1_ms && o.t1_ms > t0_ms;
    if moment.pure
        && mine.len() >= MIN_TOKENS
        && them.iter().any(|o| {
            overlaps(o)
                && shared(mine, &o.words) >= PURE_SHARED
                && overlap(mine, &o.words) >= THRESHOLD
        })
    {
        return Some(Confidence::High);
    }
    let near: Vec<&Theirs> = them
        .iter()
        .filter(|o| {
            t0_ms <= o.t1_ms + WORD_WINDOW_MS
                && t1_ms >= o.t0_ms - WORD_WINDOW_MS
                && t0_ms < o.t1_ms + TAIL_MS
        })
        .collect();
    if mine.len() < MIN_TOKENS {
        if mine.iter().all(|w| is_filler(w)) {
            return (!near.is_empty()).then_some(Confidence::Uncertain);
        }
        let scrap = them
            .iter()
            .filter(|o| t0_ms < o.t1_ms + 300 && t1_ms > o.t0_ms - 300)
            .any(|o| mine.iter().all(|w| o.words.contains(w)));
        return scrap.then_some(Confidence::Uncertain);
    }
    let comparable = |o: &&&Theirs| o.words.len() >= MIN_TOKENS;
    if mine.len() < MID_TOKENS {
        let hit = near
            .iter()
            .filter(comparable)
            .any(|o| overlap(mine, &o.words) >= SHORT_THRESHOLD);
        return hit.then_some(Confidence::High);
    }
    let needed = if mine.len() < LONG_TOKENS {
        MID_THRESHOLD
    } else {
        THRESHOLD
    };
    let best = near
        .iter()
        .filter(comparable)
        .map(|o| overlap(mine, &o.words))
        .fold(0.0, f64::max);
    if best >= needed {
        return Some(if best >= MID_THRESHOLD {
            Confidence::High
        } else {
            Confidence::Uncertain
        });
    }
    if mine.len() >= LONG_TOKENS && near.len() > 1 {
        let joined: Vec<String> = near.iter().flat_map(|o| o.words.iter().cloned()).collect();
        let j = overlap(mine, &joined);
        if j >= JOINED_THRESHOLD {
            return Some(if j >= SHORT_THRESHOLD {
                Confidence::High
            } else {
                Confidence::Uncertain
            });
        }
    }
    None
}

/// The mic segments without the far end's echo on them. A mic segment goes
/// only when the meeting's audio heard echo, the segment's own span sounds
/// like the leak, and its words are a confident copy of their lines at that
/// moment. Uncertain matches stay, since a dropped line cannot be recovered
/// in the UI. The system segments are only read. The kept mic segments are
/// untouched, so their diarized speakers and the meeting's speaker names
/// still fit them.
pub fn remove_echo(
    mic: Vec<TranscriptSegment>,
    system: &[TranscriptSegment],
    evidence: &EchoEvidence,
) -> (Vec<TranscriptSegment>, EchoReport) {
    let mut report = EchoReport {
        examined: mic.len(),
        removed: 0,
        lag_ms: evidence.global_lag.map(|lag| lag * BLOCK_MS),
        heard: evidence.heard(),
        active_windows: evidence.active,
        correlated_windows: evidence.correlated_windows,
    };
    if !report.heard || system.is_empty() {
        return (mic, report);
    }
    let theirs: Vec<(i64, i64, Vec<String>)> = system
        .iter()
        .map(|s| (s.t0_ms, s.t1_ms, tokens(&s.text)))
        .collect();
    let kept: Vec<TranscriptSegment> = mic
        .into_iter()
        .filter(|m| {
            let mid = (m.t0_ms + m.t1_ms) / 2;
            let Some(lag) = evidence.lag_at(mid.div_euclid(BLOCK_MS)) else {
                return true;
            };
            let shift = lag * BLOCK_MS;
            let them: Vec<Theirs> = theirs
                .iter()
                .filter(|(t0, t1, _)| {
                    t0 + shift <= m.t1_ms + WORD_WINDOW_MS && t1 + shift >= m.t0_ms - WORD_WINDOW_MS
                })
                .map(|(t0, t1, words)| Theirs {
                    t0_ms: t0 + shift,
                    t1_ms: t1 + shift,
                    words: words.clone(),
                })
                .collect();
            if them.is_empty() {
                return true;
            }
            let in_window = [m.t0_ms, mid, m.t1_ms]
                .iter()
                .any(|&ms| evidence.correlated_at(ms, lag));
            let moment = evidence.over(m.t0_ms, m.t1_ms, lag);
            let mine = tokens(&m.text);
            echo_match(m.t0_ms, m.t1_ms, &mine, &them, moment, in_window) != Some(Confidence::High)
        })
        .collect();
    report.removed = report.examined - kept.len();
    (kept, report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator (xorshift), so the signals are the
    /// same on every run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }
        fn range(&mut self, lo: usize, hi: usize) -> usize {
            lo + (self.next() * (hi - lo) as f32) as usize
        }
    }

    const NOISE: f32 = 0.0002;

    /// A speech-shaped loudness envelope: talk spurts of syllables (rise
    /// and fall over 80-250 ms) with pauses of 0.3 s up to `max_pause`
    /// blocks between them.
    fn speech(rng: &mut Rng, blocks: usize, level: f32, max_pause: usize) -> Vec<f32> {
        let mut env = Vec::with_capacity(blocks);
        while env.len() < blocks {
            let spurt = rng.range(100, 400);
            let end = env.len() + spurt;
            while env.len() < end {
                let len = rng.range(8, 25);
                let peak = level * (0.4 + 0.6 * rng.next());
                for k in 0..len {
                    let x = k as f32 / len as f32;
                    env.push(peak * (1.0 - (2.0 * x - 1.0).abs()).max(0.05));
                }
                for _ in 0..rng.range(0, 5) {
                    env.push(level * 0.03);
                }
            }
            for _ in 0..rng.range(30, max_pause) {
                env.push(NOISE);
            }
        }
        env.truncate(blocks);
        env
    }

    /// A conversation: the far end and the user take turns of 1-6 s, with
    /// gaps of up to a second and now and then half a second of overlap.
    /// Their envelopes, user's level `user_level`.
    fn conversation(rng: &mut Rng, blocks: usize, user_level: f32) -> (Vec<f32>, Vec<f32>) {
        let (mut sys, mut user) = (vec![NOISE; blocks], vec![0.0; blocks]);
        let mut at = 0usize;
        let mut far = true;
        while at < blocks {
            let len = rng.range(100, 600).min(blocks - at);
            let turn = speech(rng, len, if far { 0.08 } else { user_level }, 31);
            let out = if far { &mut sys } else { &mut user };
            out[at..at + len].copy_from_slice(&turn);
            at += len;
            // A gap, or the next speaker cutting in up to 0.5 s early.
            let gap = rng.range(0, 150) as i64 - 50;
            at = (at as i64 + gap).max(0) as usize;
            far = !far;
        }
        (sys, user)
    }

    /// What a mic hears: the parts, summed as uncorrelated signals.
    fn mix(parts: &[&[f32]]) -> Vec<f32> {
        let n = parts.iter().map(|p| p.len()).max().unwrap_or(0);
        (0..n)
            .map(|i| {
                let e: f32 = parts.iter().map(|p| p.get(i).map_or(0.0, |v| v * v)).sum();
                (e + NOISE * NOISE).sqrt()
            })
            .collect()
    }

    /// Their track as the mic hears it through the speakers: `gain` times
    /// their level, `delay(i)` blocks late, on the meeting's timeline
    /// (their track starts at `shift` blocks).
    fn leak(
        sys: &[f32],
        shift: i64,
        gain: f32,
        len: usize,
        delay: impl Fn(usize) -> i64,
    ) -> Vec<f32> {
        (0..len)
            .map(|i| {
                let j = i as i64 - delay(i) - shift;
                usize::try_from(j)
                    .ok()
                    .and_then(|j| sys.get(j))
                    .map_or(0.0, |v| v * gain)
            })
            .collect()
    }

    fn seg(t0_ms: i64, t1_ms: i64, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            t0_ms,
            t1_ms,
            text: text.to_string(),
            speaker_id: Some(1),
            track: None,
        }
    }

    /// A stretch of their speech where a line of theirs can sit: the first
    /// run of at least `len` blocks with their voice in most of it, at or
    /// after `from`.
    fn busy_stretch(sys: &[f32], from: usize, len: usize) -> usize {
        (from..sys.len() - len)
            .find(|&i| sys[i..i + len].iter().filter(|&&v| v >= THEM_LOUD).count() * 10 >= len * 8)
            .expect("their track has a busy stretch")
    }

    const LINE: &str = "vi må sende rapporten til kunden før fredag klokka tolv";

    #[test]
    fn envelope_of_a_tone_is_its_rms() {
        let tone: Vec<f32> = (0..16_000)
            .map(|i| 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / 16_000.0).sin())
            .collect();
        let env = envelope(&tone);
        assert_eq!(env.len(), 100);
        assert!(env.iter().all(|v| (v - 0.5 / 2f32.sqrt()).abs() < 0.02));
    }

    /// A meeting through speakers: their track (starting 3 s into the
    /// meeting, the stored offset 120 ms off) leaks onto the mic at 0.3x,
    /// 80 ms late, while the two sides take turns.
    #[test]
    fn a_delayed_quieter_copy_of_their_voice_is_removed_from_the_mic() {
        let (sys, user) = conversation(&mut Rng(7), 18_000, 0.1);
        let true_shift = 300 + 12; // blocks: 3 s offset, 120 ms off
        let len = 18_400;
        let echo = leak(&sys, true_shift, 0.3, len, |_| 8);
        let mut user_on_mic = vec![0.0; true_shift as usize];
        user_on_mic.extend_from_slice(&user);
        let mic = mix(&[&echo, &user_on_mic]);
        let ev = EchoEvidence::analyze(mic, sys.clone(), 3_000);
        assert!(
            ev.heard(),
            "{} of {} windows",
            ev.correlated_windows,
            ev.active
        );
        assert_eq!(
            ev.global_lag,
            Some(20),
            "80 ms acoustic + 120 ms offset error"
        );

        // Their line on the meeting timeline, and its echo on the mic a
        // little later, cut at slightly different places by the model.
        let at = busy_stretch(&sys, 1_000, 300) as i64;
        let their_t0 = (at + 300) * BLOCK_MS;
        let their = seg(their_t0, their_t0 + 3_000, LINE);
        let copy = seg(
            their_t0 + 200,
            their_t0 + 3_150,
            "Vi må sende rapporten til kunden før fredag, klokka tolv.",
        );
        // Diarization took the leak for a second voice on the mic.
        let mut copy = copy;
        copy.speaker_id = Some(2);
        let own = seg(their_t0 + 30_000, their_t0 + 32_000, "det tar jeg på meg");
        let (kept, report) = remove_echo(vec![copy, own.clone()], &[their], &ev);
        assert_eq!(kept, vec![own]);
        assert_eq!(report.removed, 1);
        assert_eq!(report.lag_ms, Some(200));
        // With the echo gone the mic is one voice again, so the user's line
        // reads "You" rather than a room's "S1".
        let mut kept = kept;
        kept[0].track = Some(crate::managers::transcription::SegmentTrack::Mic);
        assert_eq!(
            crate::managers::speaker_labels::segment_labels(&kept, None),
            vec![Some("You".to_string())]
        );
    }

    /// Headphones: both sides talk, nothing leaks. Even a mic line that
    /// repeats their words is the user's own and stays.
    #[test]
    fn independent_speech_on_both_tracks_is_never_removed() {
        for seed in 1..6u64 {
            // Taking turns, and both talking all the time.
            let talks = [
                conversation(&mut Rng(seed), 18_000, 0.1),
                (
                    speech(&mut Rng(seed + 10), 18_000, 0.08, 150),
                    speech(&mut Rng(seed + 20), 18_000, 0.1, 150),
                ),
            ];
            for (sys, user) in talks {
                let ev = EchoEvidence::analyze(mix(&[&user]), sys.clone(), 0);
                assert!(!ev.heard(), "seed {seed}");
                let at = busy_stretch(&sys, 1_000, 300) as i64;
                let their = seg(at * BLOCK_MS, at * BLOCK_MS + 3_000, LINE);
                let mine = seg(at * BLOCK_MS + 100, at * BLOCK_MS + 3_100, LINE);
                let (kept, report) = remove_echo(vec![mine], &[their], &ev);
                assert_eq!(kept.len(), 1);
                assert_eq!(report.removed, 0);
                assert!(!report.heard);
            }
        }
    }

    /// Speakers, so echo is heard, but in one stretch the user talks over
    /// them, far louder than the leak, and partly repeats their words. The
    /// user's line stays; a pure echo line elsewhere goes.
    #[test]
    fn the_users_own_words_over_the_far_end_are_kept() {
        let mut rng = Rng(11);
        let sys = speech(&mut rng, 24_000, 0.08, 120);
        let len = sys.len();
        let echo = leak(&sys, 0, 0.25, len, |_| 6);
        let talk_at = busy_stretch(&sys, 12_000, 400);
        let mut user = vec![0.0; len];
        let own = speech(&mut Rng(12), 400, 0.15, 31);
        user[talk_at + 6..talk_at + 406].copy_from_slice(&own);
        let mic = mix(&[&echo, &user]);
        let ev = EchoEvidence::analyze(mic, sys.clone(), 0);
        assert!(ev.heard());

        let t = talk_at as i64 * BLOCK_MS;
        let their_over = seg(t, t + 4_000, LINE);
        let mine_over = seg(
            t + 60,
            t + 4_060,
            "vi må sende rapporten til kunden før fredag, ja",
        );
        let echo_at = busy_stretch(&sys, 2_000, 300) as i64 * BLOCK_MS;
        let their_echoed = seg(
            echo_at,
            echo_at + 3_000,
            "kan du dele skjermen din med oss alle nå",
        );
        let echoed = seg(
            echo_at + 60,
            echo_at + 3_060,
            "kan du dele skjermen din med oss alle nå",
        );
        let (kept, report) = remove_echo(
            vec![echoed, mine_over.clone()],
            &[their_echoed, their_over],
            &ev,
        );
        assert_eq!(kept, vec![mine_over]);
        assert_eq!(report.removed, 1);
    }

    /// Two clocks drift: over 30 minutes the leak's lag slides from 50 ms
    /// to 450 ms. The lag is followed, and an echo near the end still goes.
    #[test]
    fn the_lag_is_followed_as_it_drifts_over_a_long_meeting() {
        let len = 180_000; // 30 min
        let sys = speech(&mut Rng(21), len, 0.08, 120);
        let delay = |i: usize| 5 + (i as i64 * 40) / len as i64;
        let echo = leak(&sys, 0, 0.3, len, delay);
        let mic = mix(&[&echo]);
        let ev = EchoEvidence::analyze(mic, sys.clone(), 0);
        assert!(ev.heard());
        for probe in [15_000usize, 90_000, 165_000] {
            let got = ev.lag_at(probe as i64).unwrap();
            assert!(
                (got - delay(probe)).abs() <= LAG_SLACK,
                "{probe}: {got} vs {}",
                delay(probe)
            );
        }
        let at = busy_stretch(&sys, 170_000, 300);
        let t = at as i64 * BLOCK_MS;
        let lag_ms = delay(at) * BLOCK_MS;
        let their = seg(t, t + 3_000, LINE);
        let copy = seg(t + lag_ms, t + lag_ms + 3_000, LINE);
        let (kept, _) = remove_echo(vec![copy], &[their], &ev);
        assert!(kept.is_empty());
    }

    /// Short Norwegian replies are the user's own, even when their track
    /// says the same words at the same moment through the speakers.
    #[test]
    fn norwegian_acknowledgements_are_never_removed() {
        let sys = speech(&mut Rng(31), 18_000, 0.08, 120);
        let echo = leak(&sys, 0, 0.3, sys.len(), |_| 8);
        let ev = EchoEvidence::analyze(mix(&[&echo]), sys.clone(), 0);
        assert!(ev.heard());
        let at = busy_stretch(&sys, 3_000, 300) as i64 * BLOCK_MS;
        for text in [
            "Ja, akkurat.",
            "ja ja, det stemmer",
            "Nei.",
            "Mhm.",
            "ok, greit, takk",
        ] {
            let their = seg(at, at + 2_000, text);
            let mine = seg(at + 80, at + 2_080, text);
            let (kept, _) = remove_echo(vec![mine], &[their], &ev);
            assert_eq!(kept.len(), 1, "{text}");
        }
    }

    #[test]
    fn tokens_are_lowercased_words_and_cjk_characters() {
        assert_eq!(
            tokens("Ja, akkurat! Så bra."),
            ["ja", "akkurat", "så", "bra"]
        );
        assert_eq!(tokens("会議です"), ["会", "議", "で", "す"]);
        assert!(is_filler("ehm") && is_filler("mmm") && is_filler("uhh") && !is_filler("men"));
    }

    fn theirs(t0: i64, t1: i64, text: &str) -> Theirs {
        Theirs {
            t0_ms: t0,
            t1_ms: t1,
            words: tokens(text),
        }
    }

    const ECHO: Moment = Moment {
        correlated: true,
        loud: true,
        pure: false,
    };

    #[test]
    fn word_thresholds_follow_echo_ts() {
        let them = [theirs(
            0,
            3_000,
            "we should send the report to the client before friday",
        )];
        // 8+ words at >= 80%: confident.
        let long = tokens("we should send the report to the client before monday");
        assert_eq!(
            echo_match(100, 3_000, &long, &them, ECHO, false),
            Some(Confidence::High)
        );
        // 10 words at 60%: only uncertain, which is kept.
        let partial = tokens("we should send the report to our team next week");
        assert_eq!(
            echo_match(100, 3_000, &partial, &them, ECHO, false),
            Some(Confidence::Uncertain)
        );
        // A read-back starting after the speakers' tail is the user's own.
        let read_back = tokens("we should send the report to the client before friday");
        assert_eq!(
            echo_match(3_600, 6_000, &read_back, &them, ECHO, false),
            None
        );
        // The audio says the mic was far louder than the leak: kept.
        let loud = Moment {
            loud: false,
            ..ECHO
        };
        assert_eq!(echo_match(100, 3_000, &long, &them, loud, true), None);
        // 3-5 words need a near-whole match.
        let short = tokens("send the report");
        assert_eq!(
            echo_match(100, 3_000, &short, &them, ECHO, false),
            Some(Confidence::High)
        );
        let short_own = tokens("send me the slides");
        assert_eq!(echo_match(100, 3_000, &short_own, &them, ECHO, false), None);
    }

    #[test]
    fn nothing_happens_without_system_segments_or_mic_segments() {
        let sys = speech(&mut Rng(41), 6_000, 0.08, 120);
        let echo = leak(&sys, 0, 0.3, sys.len(), |_| 8);
        let ev = EchoEvidence::analyze(mix(&[&echo]), sys, 0);
        let mine = vec![seg(1_000, 3_000, LINE)];
        assert_eq!(remove_echo(mine.clone(), &[], &ev).0, mine);
        let (kept, report) = remove_echo(Vec::new(), &[seg(1_000, 3_000, LINE)], &ev);
        assert!(kept.is_empty());
        assert_eq!(report.examined, 0);
    }

    #[test]
    fn an_empty_or_silent_track_gives_no_evidence() {
        let ev = EchoEvidence::analyze(vec![NOISE; 5_000], Vec::new(), 0);
        assert!(!ev.heard());
        assert_eq!(ev.global_lag, None);
        let ev = EchoEvidence::analyze(Vec::new(), vec![0.05; 5_000], 0);
        assert!(!ev.heard());
    }
}
