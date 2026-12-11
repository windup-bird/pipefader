//! [`Output`]: one sound-card stream plus the ring buffer that feeds it.
//!
//! This is the only module in the crate that names a cpal type, which is what keeps the rest of the
//! engine device-agnostic: the mixer produces blocks, an `Output` decides how they reach hardware.
//! Each output owns its own ring and its own stream, so "main + headphones" is two of these and
//! neither can starve the other.
//!
//! The pull model matters for correctness. The producer thread writes one block per tick into a ring
//! sized for a handful of blocks; the cpal callback drains it at the device clock. If the ring fills
//! (device slower than us) new samples are dropped, if it empties the callback pads with silence.
//! Either way neither side ever waits on the other, which is the whole reason a scratch buffer is
//! pre-allocated outside the callback: real-time code may not call `malloc`.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use protocol::{OutputRole, OutputState, OutputStatus};

use super::bus::Bus;
use super::config::{MixerConfig, OutputConfig};
use crate::ringbuf::{fill_with_silence_on_underrun, push_samples, AudioRingBuffer};
use crate::{CHANNELS, OUTPUT_RING_CAPACITY};

/// Identifies one output. Stable for the life of a `Mixer`; `MixerConfig` assigns them.
pub type OutputId = u8;

/// Per-destination buffer sizes, from the live config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputTuning {
    /// Ring *capacity* in frames: the most a device callback may take in one go. Bigger = more slack
    /// for a slow device.
    ///
    /// Not a latency setting any more — [`Self::target_frames`] is. A ring only has to be as big as
    /// one device callback plus a block, so this is a ceiling rather than the number a listener
    /// hears.
    pub ring_frames: usize,
    /// Device buffer in frames, handed to cpal as BufferSize::Fixed; None keeps the backend's
    /// default. This is the latency a listener pays: the clock device renders inside its own callback,
    /// so what is left is the device's buffer plus the FIFO a follower keeps.
    pub device_buffer_frames: Option<usize>,
}

impl Default for OutputTuning {
    fn default() -> Self {
        Self {
            ring_frames: OUTPUT_RING_CAPACITY,
            device_buffer_frames: None,
        }
    }
}

/// Why an output could not be opened.
#[derive(Clone, Debug, PartialEq)]
pub enum OutputError {
    /// The host has no output device at all.
    NoDevice,
    /// The device exists but offers no format this module can feed.
    UnsupportedFormat(String),
    /// cpal refused to build or start the stream.
    Stream(String),
}

impl OutputError {
    pub fn message(&self) -> String {
        match self {
            OutputError::NoDevice => "no output device".into(),
            OutputError::UnsupportedFormat(what) => {
                format!("device offers no usable format (engine wants {what})")
            }
            OutputError::Stream(what) => format!("stream: {what}"),
        }
    }
}

impl std::fmt::Display for OutputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for OutputError {}

/// What a device's callbacks look like, shared between the audio callback and the producer thread.
///
/// The size matters beyond diagnostics: cpal's ALSA backend hands the callback *all* the PCM
/// buffer's free space, so a ring smaller than one callback underruns on every callback and the
/// padded silence makes the mix crawl.
#[derive(Debug, Default)]
struct CallbackStats {
    /// Callbacks that were short of ring.
    starved: AtomicU64,
    /// Samples that had to be padded with silence.
    padded: AtomicU64,
    /// Playback delay the device last reported, in frames: how long after a callback fires the
    /// chunk it is handed reaches the DAC. Written by the callback, read by the producer.
    latency: AtomicUsize,
    /// The chunk the device asked for in its *first* callback, in frames, or `0` before it has run.
    ///
    /// That one is special: it happens against an empty device buffer, so it is what the device's
    /// own buffer can hold — an upper bound on every later callback, and the only size information
    /// available before the stream has been playing for a while. It is too big to size the *ring*
    /// from (ALSA's default asks for the whole 100 ms PCM buffer, then settles to a 25 ms period) but
    /// exactly right as a floor for the water level, which needs to hold at most one callback.
    /// Set by the first block the producer writes. Before that the stream is still starting — there
    /// is nothing in the ring for a callback to run out of.
    started: AtomicBool,
}

impl CallbackStats {


    /// Records one callback: the chunk it asked for, and the delay the device itself reported for
    /// it. The delay is the only latency figure in the engine that is *measured* rather than sized:
    /// ALSA derives it from the PCM's own queued frames, WASAPI from the endpoint buffer's free
    /// space (cpal's own estimate), AAudio from the stream timestamp. A backend that reports
    /// playback before the callback (or nothing at all) leaves the previous value in place.
    fn latency(&self, info: &cpal::OutputCallbackInfo, sample_rate: u32) {
        if let Some(frames) = playback_delay_frames(&info.timestamp(), sample_rate) {
            self.latency.store(frames, Ordering::Relaxed);
        }
    }

    fn padded(&self, samples: usize) {
        // Padding before the producer's first block is the start of the stream, not a dropout: the
        // device asks for whatever its buffer has room for while the ring still holds nothing but
        // the prefill. Counting it would leave a permanent `underruns N` on every destination whose
        // cushion is smaller than the device's first chunk — on the counter the latency work is
        // verified with, where "not growing" is the thing being read.
        if samples > 0 && self.started.load(Ordering::Relaxed) {
            self.starved.fetch_add(1, Ordering::Relaxed);
            self.padded.fetch_add(samples as u64, Ordering::Relaxed);
        }
    }
}

/// How long after a callback the data it writes is played, in frames.
///
/// This is the documented meaning of [`cpal::OutputStreamTimestamp::playback`] ("the predicted
/// instant that data written will be delivered to the device for playback"), so it needs no
/// platform knowledge here. `None` when the backend reports playback at or before the callback, and
/// when it has no clock — the caller keeps the previous measurement rather than reporting zero.
fn playback_delay_frames(
    timestamp: &cpal::OutputStreamTimestamp,
    sample_rate: u32,
) -> Option<usize> {
    let delay = timestamp.playback.duration_since(&timestamp.callback)?;
    Some(frames_of(delay, sample_rate))
}

/// A duration in frames at the engine rate, rounded down.
fn frames_of(delay: std::time::Duration, sample_rate: u32) -> usize {
    (delay.as_secs_f64() * f64::from(sample_rate.max(1))) as usize
}

/// Maps a stereo block onto interleaved device frames: channel pair, per-destination trim, and the
/// mono fallback.
///
/// Shared by the ring path ([`Output::write`]) and the inline one
/// ([`Engine::fill`](crate::engine::Engine::fill)), so a destination sounds the same whichever of the
/// two is feeding it.
pub(crate) fn map_block(
    out: &mut [f32],
    left: &[f32],
    right: &[f32],
    channels: usize,
    pair: (u16, u16),
    gain: f32,
) {
    let channels = channels.max(1);
    let frames = left.len().min(right.len()).min(out.len() / channels);
    out[..frames * channels].fill(0.0);
    let (l, r) = (pair.0 as usize, pair.1 as usize);
    for i in 0..frames {
        let base = i * channels;
        match (l < channels, r < channels) {
            (true, true) => {
                out[base + l] = left[i] * gain;
                out[base + r] = right[i] * gain;
            }
            // A mono destination gets the sum, not the left channel: a cue on a 1ch device must
            // still tell you what is happening on both sides.
            _ => out[base] = (left[i] + right[i]) * 0.5 * gain,
        }
    }
}



/// What a FIFO does about a clock difference, one frame at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nudge {
    /// Inside the dead band: publish the block as it is.
    None,
    /// The follower holds more than its target: drop this block's first frame.
    Drop,
    /// The follower holds less than its target: repeat this block's last frame.
    Hold,
}

/// Decides how a follower is nudged towards its target level.
///
/// Two devices never run at exactly the same rate, so a fixed buffer either fills or empties. One
/// frame per block is 20 microseconds at 48 kHz — inaudible — and the dead band of `slack` frames
/// keeps that from happening on every block. Outside the band the level is pulled back by one frame
/// per block, which is far more authority than any pair of sound cards needs (100 ppm of skew is
/// 0.026 frames per block).
pub fn drift_nudge(level: usize, target: usize, slack: usize) -> Nudge {
    if level > target.saturating_add(slack) {
        Nudge::Drop
    } else if level.saturating_add(slack) < target {
        Nudge::Hold
    } else {
        Nudge::None
    }
}

/// Counters only the clock thread writes, for the log and for tests.
#[derive(Debug, Default)]
pub struct FeedCounters {
    /// Blocks whose tail did not fit: the level was above the ring (the nudge should prevent it).
    pub dropped: u64,
    /// One-frame corrections made, which is the drift being held.
    pub nudges: u64,
}

/// The producer end of a follower destination's ring, handed to the clock device's callback.
///
/// A destination whose device is not the clock cannot render: its callback pulls on another thread,
/// at another clock rate. So the clock's callback publishes a copy into this ring and the follower
/// drains it, kept at a couple of chunks by [`drift_nudge`] — a few milliseconds of extra latency
/// instead of a whole ring, and the two devices stay in step.
pub struct Feed {
    /// The destination this feeds, for the log.
    name: String,
    producer: Producer<f32>,
    channels: usize,
    pair: (u16, u16),
    gain: f32,
    capacity_frames: usize,
    /// Frames kept queued, the level the nudge aims at.
    target_frames: usize,
    /// Half the dead band.
    slack: usize,
    /// One block plus one frame — the extra frame is what a [`Nudge::Hold`] repeats.
    frame: Vec<f32>,
    /// Frames queued, published for `output list` (the follower's callback is the reader).
    queue: Arc<AtomicUsize>,
    counters: FeedCounters,
}

impl Feed {
    /// Publishes one rendered block, nudging the level towards the target.
    ///
    /// Called on the clock device's callback thread, which may not wait: a full ring drops the tail,
    /// which is why the level is pulled down before it gets there.
    pub fn publish(&mut self, left: &[f32], right: &[f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 || self.channels == 0 {
            return;
        }
        let level = self.level_frames();
        self.queue.store(level, Ordering::Relaxed);
        let (start, extra) = match drift_nudge(level, self.target_frames, self.slack) {
            Nudge::None => (0, 0),
            Nudge::Drop => {
                self.counters.nudges += 1;
                (1.min(frames - 1), 0)
            }
            Nudge::Hold => {
                self.counters.nudges += 1;
                (0, 1)
            }
        };
        let take = frames - start;
        map_block(
            &mut self.frame[..take * self.channels],
            &left[start..],
            &right[start..],
            self.channels,
            self.pair,
            self.gain,
        );
        if extra > 0 {
            // Repeat the last frame: one frame of stolen phase, which is the price of a clock that
            // is not ours.
            let last = (take - 1) * self.channels;
            let (head, tail) = self.frame.split_at_mut(take * self.channels);
            tail[..self.channels].copy_from_slice(&head[last..last + self.channels]);
        }
        let len = (take + extra) * self.channels;
        let written = push_samples(&mut self.producer, &self.frame[..len]);
        if written < len {
            self.counters.dropped += 1;
        }
    }

    /// Frames queued for the follower, from this end of the ring.
    pub fn level_frames(&self) -> usize {
        let free = self.producer.slots() / self.channels.max(1);
        self.capacity_frames.saturating_sub(free)
    }

    /// The destination this feed is for.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Frames this feed keeps queued.
    pub fn target_frames(&self) -> usize {
        self.target_frames
    }

    /// Blocks whose tail was dropped, and the one-frame corrections made.
    pub fn counters(&self) -> &FeedCounters {
        &self.counters
    }
}

/// One hardware destination: a cpal stream, its ring, and the channel mapping into it.
///
/// `_stream` is a field and never read: dropping it stops the sound card, which is exactly the
/// lifetime rule the mixer relies on — an `Output` in the vec is an output that is playing.
pub struct Output {
    pub id: OutputId,
    pub name: String,
    /// Whether this destination carries the mix or the cue (from the config, so a refresh can keep
    /// reporting it).
    pub role: OutputRole,
    /// `(left, right)` device channel indices this output writes to. `(0, 1)` on any stereo card;
    /// a 4-channel interface can carry main on `(0, 1)` and cue on `(2, 3)`.
    pub channels: (u16, u16),
    /// Frames per block, from the mixer, so the scratch buffers are sized once.
    block_frames: usize,
    producer: Option<Producer<f32>>,
    /// Some(_) only while the stream is live; a sink output has `None` and discards writes.
    _stream: Option<cpal::Stream>,
    /// Device-shaped staging buffer for [`Output::write`], sized at construction so a write never
    /// allocates.
    frame: Vec<f32>,
    device_channels: usize,
    /// Whether audio reaches a device, and if not, why. Writes are counted and dropped for every
    /// non-live state.
    state: OutputState,
    /// The cpal device name this output's stream lives on, `None` when none was found. Two outputs
    /// on the same device are the mixer's business to detect — the server (PipeWire's graph,
    /// ALSA's dmix) sums two streams with no limiter in sight.
    device: Option<String>,
    /// Output trim from [`OutputConfig::gain`] — the field existed but was never applied, so
    /// two destinations could not differ in level no matter what the config said.
    gain: f32,
    /// Producer-side overruns: blocks whose tail could not fit in the ring and was dropped.
    /// With the pipeline's room-gated production this stays at zero; a non-zero value means the
    /// device drained slower than the mixer produced.
    overruns: u64,
    writes: u64,
    /// What the device's callbacks look like, written from the audio thread (see [`CallbackStats`]).
    callback: Arc<CallbackStats>,
    /// This output's ring capacity in frames, so a callback can be compared with it.
    ring_frames: usize,
    /// Frames queued for this destination, written by its callback and read by the producer side. For
    /// a follower this is the FIFO the clock device feeds; for the clock itself it stays 0.
    queue: Arc<AtomicUsize>,
    /// Frames of audio the ring is kept at, or `None` to fill it to capacity. Raised at runtime when
    /// True when the device's callback renders the mix itself ([`Sink::adopt_inline`]): there is no
    /// ring, nothing to write, and no way to run dry.
    inline: bool,
}

impl Output {
    /// Opens `cfg` against the default output device.
    ///
    /// No device at all is not an error: a headless machine (or a CI container) gets a sink output
    /// that accepts and discards audio, so the engine stays runnable and testable everywhere. A
    /// device that exists but cannot be fed is an error, because then the user should hear something
    /// and will not.
    pub fn open(
        cfg: &OutputConfig,
        sample_rate: u32,
        block_frames: usize,
    ) -> Result<Self, OutputError> {
        Self::open_with(
            cfg,
            sample_rate,
            block_frames,
            crate::mixer::OutputTuning::default(),
        )
    }

    /// As [`Output::open`], with the ring and prefill sizes spelled out (they come from the live
    /// config: how much slack a machine's device needs is a property of that machine).
    pub fn open_with(
        cfg: &OutputConfig,
        sample_rate: u32,
        block_frames: usize,
        tuning: OutputTuning,
    ) -> Result<Self, OutputError> {
        let host = cpal::default_host();
        // The config's own rate allow-list is checked first: it is a mistake in the file, and it is
        // worth reporting as such whether or not a device happens to be plugged in.
        if !cfg.allows_engine_rate(sample_rate) {
            eprintln!(
                "[audio] {}: the engine runs at {sample_rate}Hz, which its `sample_rates` does not \
                 allow ({}); disabling it",
                cfg.name,
                describe_rates(&cfg.sample_rates)
            );
            return Ok(Self::placeholder(
                cfg,
                block_frames,
                OutputState::Disabled,
                None,
            ));
        }
        // A named device that is not there, or a device that cannot take the rate we need, are
        // *states*, not errors: the engine keeps running with the destination unrouted and a
        // `output refresh` retries it. Only a device that claims to work and then fails to build a
        // stream is an error.
        let found = match resolve_device(&host, cfg.device.as_deref()) {
            DeviceLookup::Default(None) => {
                eprintln!(
                    "[audio] {}: no output device, writing to a silent sink",
                    cfg.name
                );
                return Ok(Self::placeholder(
                    cfg,
                    block_frames,
                    OutputState::Sink,
                    None,
                ));
            }
            DeviceLookup::Named { device: None, seen } => {
                // The usual cause is not "unplugged": cpal's ALSA enumeration only lists PCMs it
                // can open right now, so a card the sound server (PipeWire/PulseAudio) currently
                // holds is absent from the list rather than reported as busy. Saying so is what
                // turns "no sound and no reason" into an actionable line.
                eprintln!(
                    "[audio] {}: no output device matches `{}` ({} device(s) visible; it may be \
                     unplugged or held by the sound server — a `default`/`pipewire` destination goes \
                     through the server instead); `output refresh` retries",
                    cfg.name,
                    cfg.device.as_deref().unwrap_or_default(),
                    seen
                );
                return Ok(Self::placeholder(
                    cfg,
                    block_frames,
                    OutputState::Missing,
                    None,
                ));
            }
            DeviceLookup::Default(Some(device))
            | DeviceLookup::Named {
                device: Some(device),
                ..
            } => device,
        };
        let device_name = found.name().unwrap_or_else(|_| "audio device".into());

        // The device has to offer the engine's rate, in a format we can actually write. Refused
        // rather than papered over: a device pinned to 48k while the engine produces 44.1k plays
        // every track 8.8% slow, which is worse than silence because it sounds intentional. A
        // device that is 24-bit-only (many USB DJ controllers) is refused *here*, with the reason,
        // instead of being handed a format `build_stream` cannot feed and turning into a sink later.
        let Some(config) = preferred_config(&found, sample_rate, cfg.wanted_device_channels())
        else {
            eprintln!(
                "[audio] {}: {device_name} {}; disabling it",
                cfg.name,
                unsupported_message(&found, sample_rate)
            );
            return Ok(Self::placeholder(
                cfg,
                block_frames,
                OutputState::Disabled,
                Some(device_name),
            ));
        };
        let (device_channels, format) = (config.channels() as usize, config.sample_format());
        eprintln!(
            "[audio] {}: {device_name} @ {}/{device_channels}ch/{format:?}",
            cfg.name,
            config.sample_rate().0
        );
        let mapping = cfg.channel_pair(device_channels);
        let mut output = Self {
            id: cfg.id,
            name: cfg.name.clone(),
            role: cfg.role,
            channels: mapping,
            block_frames,
            producer: None,
            _stream: None,
            frame: vec![0.0; block_frames * device_channels.max(1)],
            device_channels: device_channels.max(1),
            state: OutputState::Live,
            device: Some(device_name.clone()),
            gain: cfg.gain_or_unity(),
            overruns: 0,
            writes: 0,
            callback: Arc::new(CallbackStats::default()),
            ring_frames: 0,
            queue: Arc::new(AtomicUsize::new(0)),
            inline: false,
        };

        let ring_frames = tuning.ring_frames.max(block_frames);
        output.ring_frames = ring_frames;
        let ring_channels = output.device_channels.max(1);
        // The latency hint is a *preference*. Some paths (ALSA's `dmix`/`plug` behind
        // `sysdefault`/`default`, which is how a USB DJ controller is usually reached) reject a
        // fixed buffer outright, and failing the build for that would turn a working device into a
        // silent sink. So the fixed request is retried once with the backend's own default — which
        // needs a fresh ring, because the failed attempt's callback took the consumer with it.
        let mut device_buffer_frames = tuning.device_buffer_frames;
        let stream = loop {
            let (producer, consumer) =
                AudioRingBuffer::with_channels(ring_frames, ring_channels).split();
            output.producer = Some(producer);
            match build_stream(
                &found,
                &config,
                consumer,
                &cfg.name,
                device_buffer_frames,
                Arc::clone(&output.callback),
                Arc::clone(&output.queue),
                output.device_channels,
            ) {
                Ok(stream) => break stream,
                Err(err) if device_buffer_frames.is_some() => {
                    eprintln!(
                        "[audio] {}: fixed device buffer rejected ({err}); using the backend's \
                         default instead",
                        cfg.name
                    );
                    device_buffer_frames = None;
                }
                Err(err) => return Err(err),
            }
        };
        output._stream = Some(stream);
        Ok(output)
    }

    /// An output that accepts audio and throws it away — the headless case, and the default for
    /// tests that only care about the mix.
    pub fn sink(cfg: &OutputConfig, block_frames: usize) -> Self {
        Self::placeholder(cfg, block_frames, OutputState::Sink, None)
    }

    /// A destination that takes audio and keeps nothing: the headless case, a device that is not
    /// there, or one that cannot take the engine's rate. The three are told apart by `state`.
    pub fn placeholder(
        cfg: &OutputConfig,
        block_frames: usize,
        state: OutputState,
        device: Option<String>,
    ) -> Self {
        Self {
            id: cfg.id,
            name: cfg.name.clone(),
            role: cfg.role,
            channels: (0, 1),
            block_frames,
            producer: None,
            _stream: None,
            frame: vec![0.0; block_frames],
            device_channels: CHANNELS,
            state,
            device,
            gain: cfg.gain_or_unity(),
            overruns: 0,
            writes: 0,
            callback: Arc::new(CallbackStats::default()),
            ring_frames: 0,
            queue: Arc::new(AtomicUsize::new(0)),
            inline: false,
        }
    }

    /// A named sink with the default mapping, for tests and for "no output configured".
    pub fn null(id: OutputId, block_frames: usize) -> Self {
        Self::sink(&OutputConfig::master(id, "null"), block_frames)
    }

    /// Whether a device is actually being fed.
    pub fn is_live(&self) -> bool {
        self.state.is_live()
    }

    /// Why this output is not live, or `Live`.
    pub fn state(&self) -> OutputState {
        self.state
    }

    /// What a front-end reports for this destination.
    pub fn status(&self) -> OutputStatus {
        OutputStatus {
            name: self.name.clone(),
            role: self.role,
            state: self.state,
            device: self.device.clone(),
            channels: self.channels,
            gain: self.gain,
            writes: self.writes,
            overruns: self.overruns,
            starved: self.starved_callbacks(),
            padded: self.padded_samples(),
            ring_frames: self.ring_frames,
            fill_frames: self.fill_frames(),
            latency_frames: self.latency_frames(),
        }
    }

    pub fn role(&self) -> OutputRole {
        self.role
    }

    /// The cpal device name this output's stream lives on, or `None` for a sink.
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// The trim applied on write, from [`OutputConfig::gain`].
    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// Blocks written since construction. Together with [`Output::overruns`] this says whether a
    /// device is keeping up.
    pub fn writes(&self) -> u64 {
        self.writes
    }



    /// Producer-side overruns since construction: writes whose whole block could not fit in the
    /// ring. Each event is counted once, regardless of how many samples were dropped. Callback-side
    /// underruns (silence padding) are *not* counted anywhere today — a padded gap and a genuinely
    /// silent block look identical from the consumer side, so this counter is the honest half of the
    /// story.
    pub fn overruns(&self) -> u64 {
        self.overruns
    }


    /// Callbacks that ran out of ring and were padded with silence. A non-zero, growing count means
    /// the mix is gapped: the ring is too small for the device's chunk, or the producer is late.
    pub fn starved_callbacks(&self) -> u64 {
        self.callback.starved.load(Ordering::Relaxed)
    }

    /// Samples of padding the device has been given, across every starved callback.
    pub fn padded_samples(&self) -> u64 {
        self.callback.padded.load(Ordering::Relaxed)
    }

    /// The ring this output was built with, in frames.
    pub fn ring_frames(&self) -> usize {
        self.ring_frames
    }

    /// Audio sitting in the ring waiting for the device, in frames.
    ///
    /// Read from the producer side, which is the half that knows: `ring_frames` minus what is still
    /// free. `0` for a sink, which keeps nothing.
    pub fn fill_frames(&self) -> usize {
        self.queue.load(Ordering::Relaxed)
    }

    /// The device's own playback delay, in frames, as last measured by a callback. `0` before the
    /// first callback (or on a backend that reports no usable timestamp).
    pub fn device_latency_frames(&self) -> usize {
        self.callback.latency.load(Ordering::Relaxed)
    }

    /// What a sample handed to this destination *now* would be heard after, in frames: the ring's
    /// fill plus the device's playback delay. This is the number the latency work is judged by, so
    /// it is measured end to end rather than derived from the configuration. `0` for anything that
    /// is not feeding a device.
    pub fn latency_frames(&self) -> usize {
        if !self.is_live() {
            return 0;
        }
        self.fill_frames() + self.device_latency_frames()
    }

    /// Hands one block to the device.
    ///
    /// `bus` is stereo; it is expanded to the device's channel count at [`Output::channels`], which
    /// is why this takes the bus rather than samples — the mapping is the output's business.
    pub fn write(&mut self, bus: &Bus) {
        if !self.state.is_live() || self.producer.is_none() {
            self.writes += 1;
            return;
        }
        let frames = bus.frames().min(self.block_frames);
        if frames == 0 {
            return;
        }
        // De-interleave -> remap -> trim -> interleave into the device-shaped frame buffer, then
        // one push. The trim is the output's own gain, applied here because it is per-destination
        // (a quiet pair of speakers, a hot headphone amp), not per-signal.
        let len = frames * self.device_channels;
        map_block(
            &mut self.frame[..len],
            &bus.l[..frames],
            &bus.r[..frames],
            self.device_channels,
            self.channels,
            self.gain,
        );
        // From here on the stream has started: a callback that pads is losing audio, not waiting for
        // the producer's first block (see [`CallbackStats::padded`]).
        self.callback.started.store(true, Ordering::Relaxed);
        if let Some(producer) = self.producer.as_mut() {
            let written = push_samples(producer, &self.frame[..len]);
            if written < len {
                self.overruns += 1;
            }
        }
        self.writes += 1;
    }

    /// The scratch block size this output was built for.
    pub fn block_frames(&self) -> usize {
        self.block_frames
    }

    /// Replaces this destination's stream with one whose callback *renders* the mix itself.
    ///
    /// The ring and its stream go first: the same PCM cannot be opened twice, so the old stream has
    /// to be dropped before the new one is asked for. That makes this a startup step (a device that
    /// refuses the reopen would take the mixer with it, since the engine has already moved into the
    /// callback) rather than something to retry in the audio loop.
    fn go_inline(
        &mut self,
        sample_rate: u32,
        tuning: OutputTuning,
        engine: crate::engine::Engine,
    ) -> Result<(), String> {
        let Some(name) = self.device.clone() else {
            return Err("this destination has no device to render into".to_owned());
        };
        let host = cpal::default_host();
        let device = match resolve_device(&host, Some(&name)) {
            DeviceLookup::Named {
                device: Some(device),
                ..
            } => device,
            _ => return Err(format!("{name} is not there any more")),
        };
        let Some(config) = preferred_config(&device, sample_rate, self.device_channels) else {
            return Err(format!("{name} no longer offers the engine's format"));
        };
        self.producer = None;
        self._stream = None;
        let stream = build_inline_stream(
            &device,
            &config,
            engine,
            &self.name,
            tuning.device_buffer_frames,
            Arc::clone(&self.callback),
            self.device_channels,
            self.channels,
            self.gain,
        )?;
        self._stream = Some(stream);
        self.inline = true;
        self.ring_frames = 0;
        eprintln!(
            "[audio] {}: rendering in the device callback — no ring, so nothing to pad",
            self.name
        );
        Ok(())
    }
}

/// What a device pattern resolved to.
enum DeviceLookup {
    /// No pattern was configured: the host's default device, if it has one.
    Default(Option<cpal::Device>),
    /// A pattern was configured: the matching device, or nothing plus how many were visible (the
    /// reason a "missing" device deserves a better line than "not found").
    Named {
        device: Option<cpal::Device>,
        seen: usize,
    },
}

/// How many times a named device is looked for before it is called missing, and the pause between
/// tries. Three attempts means two pauses — 10 ms in the worst case, well inside the output ring's
/// slack — and covers the sound server releasing a card it has just suspended.
const DEVICE_LOOKUP_ATTEMPTS: usize = 3;
const DEVICE_LOOKUP_PAUSE: std::time::Duration = std::time::Duration::from_millis(5);

/// Resolves a `device` pattern against the host's outputs: an all-digit pattern is an **index** into
/// the enumeration, anything else is a **case-insensitive name substring** (first match wins).
/// No pattern means the system default device.
///
/// The enumeration is the only place a device name comes from, so `output list` and the resolution
/// agree by construction. Two details matter more than they look:
///
/// * The **names are collected first, with every device dropped as it is read**. cpal's ALSA backend
///   opens a PCM pair per device while iterating, and holding all of them alive truncates its own
///   list: an alias early in the hint order (`samplerate`, `speex`, `upmix`, … all slave to the same
///   card) keeps the card's `hw` PCM, so the real entries for that card (`sysdefault:CARD=…`,
///   `front:CARD=…`) then fail to open and are silently skipped. Resolving a device by name used to
///   fail precisely for the destinations the list had just shown.
/// * The lookup is retried briefly because the same enumeration drops PCMs another client holds: a
///   card the sound server has just suspended stays absent for a moment, and without the retry a
///   correctly configured destination would boot into silence.
fn resolve_device(host: &cpal::Host, pattern: Option<&str>) -> DeviceLookup {
    let Some(pattern) = pattern.map(str::trim).filter(|p| !p.is_empty()) else {
        return DeviceLookup::Default(host.default_output_device());
    };
    let mut seen = 0;
    for attempt in 0..DEVICE_LOOKUP_ATTEMPTS {
        let names = output_device_names(host);
        seen = names.len();
        if let Some(index) = match_device(&names, pattern) {
            return DeviceLookup::Named {
                device: open_device_at(host, index),
                seen,
            };
        }
        if attempt + 1 < DEVICE_LOOKUP_ATTEMPTS {
            std::thread::sleep(DEVICE_LOOKUP_PAUSE);
        }
    }
    DeviceLookup::Named { device: None, seen }
}

/// The host's output device names, in enumeration order, **without keeping any device open**.
fn output_device_names(host: &cpal::Host) -> Vec<String> {
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    devices.filter_map(|device| device.name().ok()).collect()
}

/// Opens the `index`-th device of [`output_device_names`]' list, dropping every device before it
/// before the target is opened (see [`resolve_device`] for why that is not optional).
fn open_device_at(host: &cpal::Host, index: usize) -> Option<cpal::Device> {
    let devices = host.output_devices().ok()?;
    // The same `name()` filter as the snapshot, so the two enumerations cannot disagree on an index.
    devices
        .filter(|device| device.name().is_ok())
        // `nth` drops each skipped device before asking for the next one.
        .nth(index)
}

/// Which device a pattern names, given the names in enumeration order: all digits is an index,
/// anything else a case-insensitive substring (first match wins). Pure, so the rule is testable
/// without a sound card.
fn match_device(names: &[String], pattern: &str) -> Option<usize> {
    let pattern = pattern.trim();
    if let Ok(index) = pattern.parse::<usize>() {
        return (index < names.len()).then_some(index);
    }
    let needle = pattern.to_ascii_lowercase();
    names
        .iter()
        .position(|name| name.to_ascii_lowercase().contains(&needle))
}

/// One host output device, as a front-end reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The PCM name the host uses (`sysdefault:CARD=III`, `hw:3,0`, `USB Headset`).
    pub name: String,
    /// The card's own description, when the host has one (`Numark Party Mix III`). A USB interface
    /// is usually named after its card *id* in the PCM name, which is exactly what a user cannot
    /// recognise in a list.
    pub description: String,
    /// Whether this is the host's default output.
    pub is_default: bool,
    /// The rate span the device advertises (`44100Hz..192000Hz`), or a note when it will not say.
    pub rates: String,
    /// Whether the device accepts the rate the caller asked about.
    pub accepts: Option<bool>,
    /// The widest channel count any config of this device offers. A 4-channel interface can carry
    /// the master on one stereo pair and the cue on another, so the front-end needs this to offer
    /// the choice.
    pub channels: u16,
}

/// Enumerates the host's output devices with the rates each one accepts.
///
/// No stream is opened: this is what lets the controller guide answer "will this device take the
/// engine's rate?" before a session exists. Empty when the host has no outputs at all (a container
/// or a headless machine), which is a normal answer rather than an error.
pub fn output_devices(wanted_rate: Option<u32>) -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let default = host
        .default_output_device()
        .map(|device| device_name(&device));
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    let mut out: Vec<DeviceInfo> = devices
        .map(|device| {
            let name = device_name(&device);
            let channels = device
                .supported_output_configs()
                .map(|configs| configs.map(|config| config.channels()).max().unwrap_or(0))
                .unwrap_or(0);
            let accepts = wanted_rate.map(|rate| {
                device
                    .supported_output_configs()
                    .map(|ranges| {
                        // Same predicate the stream build uses: a rate is only "accepted" if it can
                        // be fed in a format we can write. A 24-bit-only PCM must not show `✓` and
                        // then disable itself.
                        ranges.into_iter().any(|range| {
                            playable_format(range.sample_format())
                                && range.min_sample_rate().0 <= rate
                                && range.max_sample_rate().0 >= rate
                        })
                    })
                    .unwrap_or(false)
            });
            let description = card_description(&name);
            DeviceInfo {
                is_default: default.as_deref() == Some(name.as_str()),
                rates: describe_device_rates(&device),
                name,
                description,
                accepts,
                channels,
            }
        })
        .collect();
    out.truncate(64);
    out
}

/// The short card description behind a PCM name, on Linux only.
///
/// ALSA names a USB interface after its card id (`sysdefault:CARD=III`), so the list would otherwise
/// show `III` where the user is looking for "Party Mix". `/proc/asound/cards` has the long name; on
/// any other platform (and for PCMs that do not name a card) this returns an empty string and the
/// front-end simply shows the PCM name alone.
fn card_description(pcm_name: &str) -> String {
    let Some((_, after)) = pcm_name.split_once("CARD=") else {
        return String::new();
    };
    let card_id = after.split(',').next().unwrap_or(after);
    let Ok(text) = std::fs::read_to_string("/proc/asound/cards") else {
        return String::new();
    };
    // Each card is two lines: ` 2 [III            ]: USB-Audio - Numark Party Mix III` then an
    // indented detail line. The id sits in the brackets *before* the colon.
    for line in text.lines() {
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        let Some((_, bracketed)) = head.split_once('[') else {
            continue;
        };
        let id = bracketed.split(']').next().unwrap_or("").trim();
        if id != card_id {
            continue;
        }
        let Some((_, description)) = rest.split_once(" - ") else {
            continue;
        };
        return description.trim().to_owned();
    }
    String::new()
}

/// A device's name, or a stand-in when the backend will not say.
fn device_name(device: &cpal::Device) -> String {
    device.name().unwrap_or_else(|_| "audio device".into())
}

/// `[44100]` / `[44100, 48000]` / `any` — for a warning that has to be readable.
fn describe_rates(rates: &[u32]) -> String {
    if rates.is_empty() {
        return "defaults to the engine's rate".to_owned();
    }
    rates
        .iter()
        .map(|rate| format!("{rate}Hz"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What rates a device offers, for the "it cannot take ours" warning.
fn describe_device_rates(device: &cpal::Device) -> String {
    let Ok(ranges) = device.supported_output_configs() else {
        return "nothing it will tell us".into();
    };
    let mut seen: Vec<u32> = Vec::new();
    for range in ranges {
        for rate in [range.min_sample_rate().0, range.max_sample_rate().0] {
            if !seen.contains(&rate) {
                seen.push(rate);
            }
        }
    }
    seen.sort_unstable();
    seen.iter()
        .map(|rate| format!("{rate}Hz"))
        .collect::<Vec<_>>()
        .join("..")
}

/// Asks the device for `sample_rate` with at least `wanted_channels`, preferring native f32 and
/// the smallest channel count that can hold the configured mapping.
///
/// Unlike the old version this does **not** fall back to the device's default config: a device that
/// cannot run at the engine's rate is refused (and the output disabled), because a silent fallback
/// to another rate plays everything at the wrong speed.
///
/// The format filter is not cosmetic. cpal enumerates I8/U8/I32/U32/F64 too, `build_stream` feeds
/// only F32/I16/U16, and picking an unplayable format used to turn a working device into a silent
/// sink with no message. A 24-bit-only interface (S24_3LE) is exactly this case when it is opened
/// through a raw `hw:` PCM instead of ALSA's `plug`/`sysdefault` layer.
fn preferred_config(
    device: &cpal::Device,
    sample_rate: u32,
    wanted_channels: usize,
) -> Option<cpal::SupportedStreamConfig> {
    let ranges = device.supported_output_configs().ok()?;
    let wanted = wanted_channels.max(CHANNELS) as u16;
    ranges
        .filter(|range| {
            range.channels() >= wanted
                && playable_format(range.sample_format())
                && range.min_sample_rate().0 <= sample_rate
                && range.max_sample_rate().0 >= sample_rate
        })
        // Smallest channel count first (a 4-channel cue should not open 8 channels just because the
        // card offers them), then native f32, which avoids a per-sample quantisation step.
        .min_by_key(|range| {
            (
                range.channels(),
                u8::from(range.sample_format() != cpal::SampleFormat::F32),
            )
        })
        .map(|range| range.with_sample_rate(cpal::SampleRate(sample_rate)))
}

/// The sample formats [`build_stream`] can feed.
fn playable_format(format: cpal::SampleFormat) -> bool {
    matches!(
        format,
        cpal::SampleFormat::F32 | cpal::SampleFormat::I16 | cpal::SampleFormat::U16
    )
}

/// Why [`preferred_config`] found nothing, in the device's own terms: the rate, the channels or the
/// format. Silence with a reason beats a silent sink.
fn unsupported_message(device: &cpal::Device, sample_rate: u32) -> String {
    let Ok(ranges) = device.supported_output_configs() else {
        return format!("will not say what it accepts (engine wants {sample_rate}Hz)");
    };
    let mut formats: Vec<String> = Vec::new();
    let mut rate_ok = false;
    for range in ranges {
        if range.min_sample_rate().0 <= sample_rate && range.max_sample_rate().0 >= sample_rate {
            rate_ok = true;
            let format = format!("{:?}", range.sample_format());
            if !formats.contains(&format) {
                formats.push(format);
            }
        }
    }
    if rate_ok {
        format!(
            "offers {sample_rate}Hz only in formats we cannot play ({}); open it through a \
             `sysdefault`/`plug` PCM or the sound server",
            formats.join(", ")
        )
    } else {
        format!(
            "does not accept {sample_rate}Hz (offers {})",
            describe_device_rates(device)
        )
    }
}

/// Clamps a requested device buffer to the range the backend advertises, so a value that is too
/// small or too large becomes the nearest legal one instead of a stream-build failure.
fn clamp_device_buffer(requested: usize, supported: &cpal::SupportedBufferSize) -> u32 {
    let frames = match supported {
        cpal::SupportedBufferSize::Range { min, max } => {
            requested.clamp(*min as usize, *max as usize)
        }
        cpal::SupportedBufferSize::Unknown => requested,
    };
    frames.min(u32::MAX as usize) as u32
}



/// Builds and starts the stream. The consumer is moved into the callback, which is why the ring's two
/// ends are owned rather than shared.
///
/// `callback_frames` is written by the audio callback with the size of the chunk the device asked
/// for. cpal's ALSA backend passes ALSA's `avail_frames` — everything the PCM buffer has room for —
/// so this is the device's own period/buffer, and a ring smaller than it starves on every callback.
#[allow(clippy::too_many_arguments)]
fn build_stream(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    mut consumer: Consumer<f32>,
    name: &str,
    device_buffer_frames: Option<usize>,
    callback: Arc<CallbackStats>,
    queue: Arc<AtomicUsize>,
    channels: usize,
) -> Result<cpal::Stream, OutputError> {
    let mut stream_config = config.config();
    if let Some(requested) = device_buffer_frames {
        let frames = clamp_device_buffer(requested, config.buffer_size());
        stream_config.buffer_size = cpal::BufferSize::Fixed(frames);
        eprintln!("[audio] {name}: device buffer {frames} frames (fixed)");
    }
    let name = name.to_owned();
    let on_error = move |err: cpal::StreamError| eprintln!("[audio] {name}: stream error: {err}");
    // Each callback records its own size: the ring-growth check reads the maximum, so a device that
    // asks for its whole PCM buffer once (the first callback after `play`) is sized for. The same
    // pass records the device's playback delay, which is what `output list` and the TUI report.
    let channels = channels.max(1);
    let sample_rate = config.sample_rate().0;
    let built = match config.sample_format() {
        cpal::SampleFormat::F32 => {
            let stats = Arc::clone(&callback);
            device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    stats.latency(info, sample_rate);
                    queue.store(consumer.slots() / channels, Ordering::Relaxed);
                    let padded = fill_with_silence_on_underrun(&mut consumer, data);
                    stats.padded(padded);
                },
                on_error,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            // Sized here, outside the real-time callback.
            let mut scratch: Vec<f32> = vec![0.0; data_capacity(config)];
            let stats = Arc::clone(&callback);
            device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], info: &cpal::OutputCallbackInfo| {
                    stats.latency(info, sample_rate);
                    queue.store(consumer.slots() / channels, Ordering::Relaxed);
                    grow(&mut scratch, data.len());
                    let (buffer, _) = scratch.split_at_mut(data.len());
                    let padded = fill_with_silence_on_underrun(&mut consumer, buffer);
                    stats.padded(padded);
                    for (out, sample) in data.iter_mut().zip(&*buffer) {
                        *out = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
                    }
                },
                on_error,
                None,
            )
        }
        cpal::SampleFormat::U16 => {
            let mut scratch: Vec<f32> = vec![0.0; data_capacity(config)];
            let stats = Arc::clone(&callback);
            device.build_output_stream(
                &stream_config,
                move |data: &mut [u16], info: &cpal::OutputCallbackInfo| {
                    stats.latency(info, sample_rate);
                    queue.store(consumer.slots() / channels, Ordering::Relaxed);
                    grow(&mut scratch, data.len());
                    let (buffer, _) = scratch.split_at_mut(data.len());
                    let padded = fill_with_silence_on_underrun(&mut consumer, buffer);
                    stats.padded(padded);
                    for (out, sample) in data.iter_mut().zip(&*buffer) {
                        *out = ((sample.clamp(-1.0, 1.0) + 1.0) * 0.5 * f32::from(u16::MAX)) as u16;
                    }
                },
                on_error,
                None,
            )
        }
        format => {
            return Err(OutputError::UnsupportedFormat(format!("{format:?}")));
        }
    };
    let stream = built.map_err(|err| OutputError::Stream(err.to_string()))?;
    stream
        .play()
        .map_err(|err| OutputError::Stream(err.to_string()))?;
    Ok(stream)
}

/// Room for a generous callback buffer: the whole output ring, so `grow` is a cold path.
fn data_capacity(_config: &cpal::SupportedStreamConfig) -> usize {
    OUTPUT_RING_CAPACITY * CHANNELS * 8
}

/// The render side as a device callback holds it.
///
/// The thread belongs to cpal, so this is the only place that can promote it — and it must, because
/// an inline callback *is* the engine now: running it at ordinary priority would trade the ring's
/// jitter margin for nothing.
struct InlineRenderer {
    engine: crate::engine::Engine,
    priority: Option<crate::rt::Priority>,
    stats: Arc<CallbackStats>,
    sample_rate: u32,
    channels: usize,
    pair: (u16, u16),
    gain: f32,
}

impl InlineRenderer {
    fn run(&mut self, data: &mut [f32], info: &cpal::OutputCallbackInfo) {
        if self.priority.is_none() {
            match crate::rt::promote_current_thread() {
                Ok(priority) => {
                    eprintln!("[audio] device callback: {}", priority.label());
                    self.priority = Some(priority);
                }
                Err(reason) => eprintln!(
                    "[audio] device callback: no real-time priority ({reason}); a busy machine can \
                     now miss a period"
                ),
            }
        }
        self.stats.latency(info, self.sample_rate);
        self.engine.fill(data, self.channels, self.pair, self.gain);
    }
}

/// Builds the stream whose callback *renders* the mix, for the one destination that plays.
///
/// Same device, same format, same trim — only instead of copying from a ring, the callback asks the
/// engine for exactly the frames it needs. This is what removes the padding failure mode: a callback
/// cannot run out of audio that it renders itself.
#[allow(clippy::too_many_arguments)]
fn build_inline_stream(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    engine: crate::engine::Engine,
    name: &str,
    device_buffer_frames: Option<usize>,
    callback: Arc<CallbackStats>,
    channels: usize,
    pair: (u16, u16),
    gain: f32,
) -> Result<cpal::Stream, String> {
    let mut stream_config = config.config();
    if let Some(requested) = device_buffer_frames {
        let frames = clamp_device_buffer(requested, config.buffer_size());
        stream_config.buffer_size = cpal::BufferSize::Fixed(frames);
        eprintln!("[audio] {name}: device buffer {frames} frames (fixed)");
    }
    let label = name.to_owned();
    let on_error = move |err: cpal::StreamError| eprintln!("[audio] {label}: stream error: {err}");
    let channels = channels.max(1);
    let sample_rate = config.sample_rate().0;
    if !playable_format(config.sample_format()) {
        return Err(format!("{:?} cannot be fed", config.sample_format()));
    }
    let renderer = InlineRenderer {
        engine,
        priority: None,
        stats: callback,
        sample_rate,
        channels,
        pair,
        gain,
    };
    let built = match config.sample_format() {
        cpal::SampleFormat::F32 => {
            let mut renderer = renderer;
            device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    renderer.run(data, info);
                },
                on_error,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            // Sized here, outside the real-time callback.
            let mut scratch: Vec<f32> = vec![0.0; data_capacity(config)];
            let mut renderer = renderer;
            device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], info: &cpal::OutputCallbackInfo| {
                    grow(&mut scratch, data.len());
                    let (buffer, _) = scratch.split_at_mut(data.len());
                    renderer.run(buffer, info);
                    for (out, sample) in data.iter_mut().zip(&*buffer) {
                        *out = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
                    }
                },
                on_error,
                None,
            )
        }
        cpal::SampleFormat::U16 => {
            let mut scratch: Vec<f32> = vec![0.0; data_capacity(config)];
            let mut renderer = renderer;
            device.build_output_stream(
                &stream_config,
                move |data: &mut [u16], info: &cpal::OutputCallbackInfo| {
                    grow(&mut scratch, data.len());
                    let (buffer, _) = scratch.split_at_mut(data.len());
                    renderer.run(buffer, info);
                    for (out, sample) in data.iter_mut().zip(&*buffer) {
                        *out = ((sample.clamp(-1.0, 1.0) + 1.0) * 0.5 * f32::from(u16::MAX)) as u16;
                    }
                },
                on_error,
                None,
            )
        }
        format => return Err(format!("{format:?} cannot be fed")),
    };
    let stream = built.map_err(|err| err.to_string())?;
    stream.play().map_err(|err| err.to_string())?;
    Ok(stream)
}

fn grow(scratch: &mut Vec<f32>, needed: usize) {
    if scratch.len() < needed {
        scratch.resize(needed, 0.0);
    }
}

/// The set of outputs a mixer drives. Kept as a plain `Vec` so indices in `MixerConfig` (which is
/// what `MasterBus::outputs` and `CueBus::outputs` name) are just positions here.
#[derive(Default)]
pub struct Outputs {
    items: Vec<Output>,
}

impl Outputs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, output: Output) -> OutputId {
        self.items.push(output);
        (self.items.len() - 1) as OutputId
    }

    pub fn get(&self, index: usize) -> Option<&Output> {
        self.items.get(index)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut Output> {
        self.items.get_mut(index)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Output> {
        self.items.iter()
    }


    /// Every destination's binding, for `output list`.
    pub fn statuses(&self) -> Vec<OutputStatus> {
        self.items.iter().map(Output::status).collect()
    }

    /// The largest measured latency across the live destinations, in frames.
    ///
    /// The worst one is the honest answer for the mix as a whole: a cue that arrives a buffer later
    /// than the master is still late. `0` when nothing is live or nothing has been measured yet.
    pub fn latency_frames(&self) -> usize {
        self.items
            .iter()
            .map(Output::latency_frames)
            .max()
            .unwrap_or(0)
    }

    /// Total blocks accepted, across every output — a liveness check for tests.
    pub fn writes(&self) -> u64 {
        self.items.iter().map(Output::writes).sum()
    }

    /// Mutable access to the outputs, for a caller renumbering or swapping them.
    pub(crate) fn items_mut(&mut self) -> std::slice::IterMut<'_, Output> {
        self.items.iter_mut()
    }

}

/// Which destinations each bus feeds, by index into [`Outputs`].
///
/// The routing is the mixer's decision (a `master` destination carries the mix, a `cue` one the
/// monitor); the devices are the sink's. Keeping the two apart is what lets the DSP live in whichever
/// thread renders it without dragging the streams along — the callback-rendering step this is the
/// prerequisite for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Routes {
    pub master: Vec<usize>,
    pub cue: Vec<usize>,
}

impl Routes {
    /// The routing a config implies on its own, before any device has been looked at.
    ///
    /// The devices can narrow it later (a duplicate stream is dropped, and a config whose only live
    /// destination is a cue gets everything routed to it), which is why [`Sink::open`] may return
    /// something different. This is the answer for a mixer built without a sink: unit tests, and the
    /// headless case.
    pub fn from_config(outputs: &[OutputConfig]) -> Self {
        let mut routes = Self::default();
        for (index, output) in outputs.iter().enumerate() {
            match output.role {
                OutputRole::Master => routes.master.push(index),
                OutputRole::Cue => routes.cue.push(index),
            }
        }
        routes
    }
}

/// The device half of the engine: every destination, its ring, and its stream.
///
/// Split from [`Mixer`](super::Mixer) on purpose. The mixer is pure DSP — it renders two buses and
/// knows only *indices* of destinations; this owns the streams and decides how a bus reaches them.
/// A thread that renders into a device (the eventual callback path) needs only the mixer, and a
/// thread that owns the devices needs only this — today both live on the producer thread.
pub struct Sink {
    outputs: Outputs,
    /// The destinations this sink was opened from, kept so a ring can be reopened (a device that
    /// asked for a bigger callback) without the caller passing the config again.
    configs: Vec<OutputConfig>,
    /// Buffer sizes, kept so a reload/refresh opens the same kind of ring, and so a water level the
    /// device asked for survives it.
    tuning: OutputTuning,
    sample_rate: u32,
    block_frames: usize,
    /// Set once a device asked for more than the ring cap: the engine stops trying to grow and the
    /// log says so instead of reopening a stream on every block.
    ring_capped: bool,
}

impl Sink {
    /// Opens every destination `cfg` names, and reports the routing the devices allow.
    ///
    /// A single output failing is logged and downgraded to a sink rather than aborting the engine:
    /// losing the headphones should not stop a performance. Two outputs on the same device channel
    /// pair are resolved here too (see [`build_outputs`]) — that is a property of the devices, which
    /// is why it is this half that answers it.
    pub fn open(
        cfg: &MixerConfig,
        sample_rate: u32,
        block_frames: usize,
        tuning: OutputTuning,
    ) -> (Self, Routes) {
        let routed = build_outputs(cfg, sample_rate, block_frames, tuning);
        let sink = Self {
            outputs: routed.outputs,
            configs: cfg.outputs.clone(),
            tuning,
            sample_rate,
            block_frames,
            ring_capped: false,
        };
        (sink, routed.routes)
    }

    /// Every destination's binding, for `output list`.
    pub fn statuses(&self) -> Vec<OutputStatus> {
        self.outputs.statuses()
    }

    /// Re-binds every destination to its device and swaps the streams in, reporting what the devices
    /// now allow as routing.
    ///
    /// Every output is reopened, not just the unavailable ones: that is what makes a *changed*
    /// device take effect (a different card now matching the same pattern, a rate the device started
    /// reporting). The old streams are dropped first: opening the replacement while the old one still
    /// holds the same device channel pair would fail on ALSA.
    pub fn refresh(&mut self, cfg: &MixerConfig) -> (Vec<OutputStatus>, Routes) {
        let routed = build_outputs(cfg, self.sample_rate, self.block_frames, self.tuning);
        self.outputs = routed.outputs;
        self.configs = cfg.outputs.clone();
        self.ring_capped = false;
        (self.outputs.statuses(), routed.routes)
    }

    /// Hands both buses to the destinations that feed them.
    ///
    /// The mixer renders; this decides where the render lands. Called right after
    /// [`Mixer::process`](super::Mixer::process) — the pair is one "block out".
    pub fn deliver(&mut self, mixer: &super::Mixer) {
        let (master_route, cue_route) = mixer.routes();
        for index in master_route {
            if let Some(output) = self.outputs.get_mut(*index) {
                output.write(&mixer.master().sum);
            }
        }
        // A cue is private: it reaches only the outputs its route names, never the main mix.
        for index in cue_route {
            if let Some(output) = self.outputs.get_mut(*index) {
                output.write(&mixer.cue().mix);
            }
        }
    }


    /// How many destinations are actually feeding a device.
    pub fn live_count(&self) -> usize {
        self.outputs.iter().filter(|output| output.is_live()).count()
    }

    /// The first destination that is feeding a device.
    pub fn first_live(&self) -> Option<usize> {
        self.outputs.iter().position(Output::is_live)
    }

    /// Hands the clock device's callback one producer end per other live destination.
    ///
    /// After this, those destinations are *followers*: their rings are fed by the clock's callback, a
    /// couple of chunks deep and nudged one frame at a time, instead of by a thread that renders. The
    /// empty answer is the single-device case — nothing to follow.
    pub fn take_feeds(&mut self, clock: usize) -> Vec<Feed> {
        let block = self.block_frames;
        let mut feeds = Vec::new();
        for index in 0..self.outputs.len() {
            if index == clock {
                continue;
            }
            let Some(output) = self.outputs.get_mut(index) else {
                continue;
            };
            if !output.is_live() || output.inline {
                continue;
            }
            let Some(producer) = output.producer.take() else {
                continue;
            };
            let channels = output.device_channels.max(1);
            let queue = Arc::clone(&output.queue);
            let capacity = output.ring_frames.max(block);
            // Two chunks queued, one chunk of dead band: enough that a late clock block cannot empty
            // the ring, shallow enough that a cue does not lag the mix.
            let target = (2 * block).min(capacity);
            feeds.push(Feed {
                name: output.name.clone(),
                producer,
                channels,
                pair: output.channels,
                gain: output.gain,
                capacity_frames: capacity,
                queue: Arc::clone(&queue),
                target_frames: target,
                slack: block,
                frame: vec![0.0; (block + 1) * channels],
                counters: FeedCounters::default(),
            });
        }
        feeds
    }
    /// True when the mix is rendered by a device callback rather than by a producer thread.
    pub fn is_inline(&self) -> bool {
        self.outputs.iter().any(|output| output.inline)
    }

    /// Hands the mix to `index`'s own callback and drops that destination's ring.
    ///
    /// The callback then renders exactly the frames the device asks for, so there is nothing to run
    /// dry and nothing to pad. The engine moves into the callback, which is why this is a one-way
    /// step: a device that refuses the reopened stream is a startup error rather than a silent
    /// downgrade, because the mixer has already left for the callback by then.
    pub(crate) fn adopt_inline(
        &mut self,
        index: usize,
        sample_rate: u32,
        engine: crate::engine::Engine,
    ) -> Result<(), String> {
        let tuning = self.tuning;
        let output = self
            .outputs
            .get_mut(index)
            .ok_or_else(|| format!("no destination {index}"))?;
        output.go_inline(sample_rate, tuning, engine)
    }


    /// Total overruns across every destination: writes whose block did not fit in the ring.
    pub fn overruns(&self) -> u64 {
        self.outputs.iter().map(Output::overruns).sum()
    }

    /// The largest measured latency across the live destinations, in frames.
    pub fn latency_frames(&self) -> usize {
        self.outputs.latency_frames()
    }

    /// The destinations, for a caller that wants to look at them without going through `Sink`.
    pub fn outputs(&self) -> &Outputs {
        &self.outputs
    }


}

/// What opening a config's destinations produced: the devices, and the routing they allow.
struct Routed {
    outputs: Outputs,
    routes: Routes,
}

/// Opens every destination a config names and works out which bus feeds which.
///
/// Split out of the constructors because `output refresh` needs exactly this again, without touching
/// the channels: the destinations are the part of a topology that can change under the engine's feet
/// (a device that is not plugged in yet, a rate a card refuses), while the signal path is not.
fn build_outputs(
    cfg: &MixerConfig,
    sample_rate: u32,
    block_frames: usize,
    tuning: OutputTuning,
) -> Routed {
    let mut opened: Vec<Output> = Vec::with_capacity(cfg.outputs.len());
    for output_cfg in &cfg.outputs {
        // `Output::open` only fails when a device claimed to work and then would not build a stream;
        // everything else (no device, a device that is not there, a rate it refuses) comes back as a
        // placeholder with a state, and the engine keeps running.
        match Output::open_with(output_cfg, sample_rate, block_frames, tuning) {
            Ok(output) => opened.push(output),
            Err(err) => {
                eprintln!("[audio] {}: {err}; continuing without it", output_cfg.name);
                opened.push(Output::sink(output_cfg, block_frames));
            }
        }
    }
    // One live stream per device *channel pair*. Two logical outputs on the same pair would be
    // summed by the server outside the limiter, so the later one is downgraded to a sink. A
    // multi-channel interface may still carry main on `(0, 1)` and cue on `(2, 3)`: the pairs are
    // disjoint, and each stream writes silence to the channels it does not own.
    let mut duplicate = vec![false; opened.len()];
    {
        let mut streams_on_device =
            std::collections::HashMap::<String, Vec<(usize, (u16, u16))>>::new();
        for (index, output) in opened.iter().enumerate() {
            // A disabled/missing/sink destination owns no channel, so it must not reserve one.
            if !output.is_live() {
                continue;
            }
            let Some(device) = output.device() else {
                continue;
            };
            let pair = output.channels;
            let clash = streams_on_device.get(device).and_then(|streams| {
                streams
                    .iter()
                    .find(|(_, existing)| channel_pairs_overlap(pair, *existing))
                    .copied()
            });
            if let Some((first, _)) = clash {
                eprintln!(
                    "[audio] {}: `{}` is already on {device} channels {}-{}; dropping this stream \
                     so the server does not sum two buses outside the limiter \
                     (give this output its own `device` or a disjoint `channels` pair)",
                    cfg.outputs[index].name,
                    cfg.outputs[first].name,
                    pair.0,
                    pair.1
                );
                duplicate[index] = true;
            } else {
                streams_on_device
                    .entry(device.to_owned())
                    .or_default()
                    .push((index, pair));
            }
        }
    }
    for (index, taken) in duplicate.iter().enumerate() {
        if *taken {
            // Replacing the element drops the cpal stream on the spot, freeing the device slot the
            // duplicate needlessly held.
            opened[index] = Output::sink(&cfg.outputs[index], block_frames);
        }
    }
    let mut outputs = Outputs::new();
    for output in opened {
        outputs.push(output);
    }
    // Ids are positional: a config (or a TOML file that omitted them) cannot make two outputs share
    // an id, and a dropped duplicate does not leave a hole in the numbering.
    for (index, output) in outputs.items_mut().enumerate() {
        output.id = index as OutputId;
    }
    // Route by role, skipping the duplicates: a `cue` output gets the cue bus, everything else the
    // mix.
    let mut routes = Routes::default();
    for (index, output_cfg) in cfg.outputs.iter().enumerate() {
        if duplicate[index] {
            continue;
        }
        match output_cfg.role {
            OutputRole::Master => routes.master.push(index),
            OutputRole::Cue => routes.cue.push(index),
        }
    }
    let any_live = outputs.iter().any(Output::is_live);
    if routes.master.is_empty() && any_live {
        // A config that named only a cue (or whose masters all failed to open) still needs to be
        // audible somewhere.
        routes.master.extend(0..outputs.len());
        routes.cue.clear();
    }
    Routed { outputs, routes }
}

/// Whether two `(left, right)` device mappings touch at least one of the same channels.
///
/// The duplicate-output rule uses this instead of the device name alone: a 4-channel interface can
/// carry main on `(0, 1)` and cue on `(2, 3)` without the two streams overlapping.
pub(crate) fn channel_pairs_overlap(a: (u16, u16), b: (u16, u16)) -> bool {
    a.0 == b.0 || a.0 == b.1 || a.1 == b.0 || a.1 == b.1
}

impl Clone for Output {
    /// Only ever used to build fresh sinks in tests: a cpal stream is not cloneable, so this makes a
    /// disconnected sink with the same identity rather than pretending to share one.
    fn clone(&self) -> Self {
        Self::sink(
            &OutputConfig {
                id: self.id,
                name: self.name.clone(),
                device: self.device.clone(),
                channels: self.channels,
                role: self.role,
                sample_rates: Vec::new(),
                gain: self.gain,
            },
            self.block_frames,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BLOCK_SIZE, SAMPLE_RATE};

    fn bus(left: f32, right: f32) -> Bus {
        let mut b = Bus::new(BLOCK_SIZE);
        b.fill_from(left, right);
        b
    }

    #[test]
    fn a_sink_counts_writes_and_holds_nothing() {
        let mut out = Output::null(0, BLOCK_SIZE);
        assert!(!out.is_live());
        out.write(&bus(1.0, -1.0));
        out.write(&bus(1.0, -1.0));
        assert_eq!(out.writes(), 2);
        assert_eq!(out.overruns(), 0);
        // A short or empty bus must not panic; the sink just counts what it got.
        out.write(&Bus::new(0));
        out.write(&Bus::new(4));
        assert!(out.writes() >= 3);
        // A sink keeps nothing, so it has neither a watermark nor a latency to report — a front-end
        // must see zeroes rather than a made-up number. It also never holds the producer up.
        assert_eq!(out.fill_frames(), 0);
        assert_eq!(out.latency_frames(), 0);
        assert_eq!(out.status().ring_frames, 0);
    }

    /// The conversion a callback's timestamp goes through. Pinned because a wrong rate there would
    /// quietly report the latency at the wrong scale, which is worse than not reporting it.
    #[test]
    fn a_playback_delay_converts_to_frames_at_the_engine_rate() {
        assert_eq!(frames_of(std::time::Duration::from_millis(10), 48_000), 480);
        assert_eq!(frames_of(std::time::Duration::from_micros(2_900), 44_100), 127);
        assert_eq!(frames_of(std::time::Duration::ZERO, 48_000), 0);
    }

    /// Padding before the producer's first block is the stream starting, not a dropout; afterwards
    /// it is a real gap in the mix and is counted.
    #[test]
    fn padding_before_the_first_block_is_not_a_dropout() {
        let stats = CallbackStats::default();
        stats.padded(512);
        assert_eq!(stats.padded.load(Ordering::Relaxed), 0);
        assert_eq!(stats.starved.load(Ordering::Relaxed), 0);
        stats.started.store(true, Ordering::Relaxed);
        stats.padded(512);
        assert_eq!(stats.starved.load(Ordering::Relaxed), 1);
        assert_eq!(stats.padded.load(Ordering::Relaxed), 512);
    }





    #[test]
    fn outputs_are_addressed_by_position() {
        let mut set = Outputs::new();
        assert!(set.is_empty());
        assert_eq!(set.push(Output::null(0, BLOCK_SIZE)), 0);
        assert_eq!(set.push(Output::null(1, BLOCK_SIZE)), 1);
        assert_eq!(set.len(), 2);
        assert_eq!(set.get(1).unwrap().name, "null");
        assert!(set.get(2).is_none());
        // Nothing here feeds a device, so nothing has a latency to aggregate.
        assert_eq!(set.latency_frames(), 0);
        let empty = Outputs::new();
        assert_eq!(empty.latency_frames(), 0);
    }

    /// The drift controller is the whole point of the follower FIFO: a level inside the dead band is
    /// left alone, and outside it the level is pulled back one frame at a time — the correction that
    /// keeps two sound cards in step without ever dropping a block.
    #[test]
    fn the_drift_controller_pulls_the_level_back_one_frame() {
        // 100 ppm of skew is 0.026 frames per 256-frame block: most blocks need nothing at all.
        assert_eq!(drift_nudge(1024, 1024, 256), Nudge::None);
        assert_eq!(drift_nudge(1152, 1024, 256), Nudge::None, "inside the band");
        assert_eq!(drift_nudge(1281, 1024, 256), Nudge::Drop, "too far ahead");
        assert_eq!(drift_nudge(767, 1024, 256), Nudge::Hold, "too far behind");
        // The band is inclusive at both edges, so a level exactly on it is not corrected.
        assert_eq!(drift_nudge(1280, 1024, 256), Nudge::None);
        assert_eq!(drift_nudge(768, 1024, 256), Nudge::None);
    }
    /// A device pattern is a name substring, or an index when it is all digits. The rule is pure so
    /// it can be pinned without a sound card.
    #[test]
    fn device_patterns_resolve_by_index_or_name_substring() {
        let names = vec![
            "Built-in Audio Analog Stereo".to_owned(),
            "USB Headset".to_owned(),
            "Speakers (Realtek)".to_owned(),
        ];
        // An index picks that device, in enumeration order.
        assert_eq!(match_device(&names, "0"), Some(0));
        assert_eq!(match_device(&names, "2"), Some(2));
        assert_eq!(match_device(&names, "9"), None, "out of range is no match");
        // A substring matches case-insensitively, first hit wins.
        assert_eq!(match_device(&names, "usb"), Some(1));
        assert_eq!(match_device(&names, "REALTEK"), Some(2));
        assert_eq!(match_device(&names, "audio"), Some(0), "first match wins");
        assert_eq!(match_device(&names, "  usb  "), Some(1), "trimmed");
        assert_eq!(match_device(&names, "firewire"), None);
    }

    /// Every device the host lists must actually resolve. Resolving used to collect *all* devices
    /// first, which kept one ALSA PCM per alias open: `samplerate`/`speex`/`upmix`/`default` slave to
    /// the same card, so that card's real entries (`sysdefault:CARD=…`, `front:CARD=…`) failed to
    /// open and were silently dropped from the list being searched. The destination a user had just
    /// picked in `output` was then reported `missing` — and the engine played into a sink.
    #[test]
    fn every_listed_device_resolves_by_its_own_name() {
        let host = cpal::default_host();
        let names = output_device_names(&host);
        if names.len() < 2 {
            // A headless host (or one with a single PCM) has no ordering to disagree about.
            return;
        }
        let mut unresolved = Vec::new();
        let mut checked = 0;
        for (index, name) in names.iter().enumerate() {
            // Skip anything that has vanished from a fresh *names-only* snapshot: another client (the
            // sound server, a test holding a stream open) grabbing a device in the meantime is not
            // what this pins. The bug this test exists for truncated the list *while opening* the
            // devices, which does not affect this snapshot.
            if !output_device_names(&host)
                .iter()
                .any(|current| current == name)
            {
                continue;
            }
            checked += 1;
            match resolve_device(&host, Some(name)) {
                DeviceLookup::Named {
                    device: Some(_), ..
                } => {}
                DeviceLookup::Named { device: None, seen } => {
                    unresolved.push(format!("`{name}` (#{index}, {seen} visible)"))
                }
                DeviceLookup::Default(_) => unreachable!("a pattern never takes the default path"),
            }
        }
        assert!(
            unresolved.is_empty(),
            "{} of {} listed device(s) do not resolve: {}",
            unresolved.len(),
            checked,
            unresolved.join(", ")
        );
    }

    /// The formats [`build_stream`] can feed; the enumeration offers more than that.
    #[test]
    fn only_formats_the_stream_can_feed_are_accepted() {
        use cpal::SampleFormat as F;
        for format in [F::F32, F::I16, F::U16] {
            assert!(playable_format(format), "{format:?}");
        }
        for format in [F::I8, F::U8, F::I32, F::U32, F::F64] {
            assert!(!playable_format(format), "{format:?} cannot be fed");
        }
    }



    /// A destination that is configured but unavailable is a *state*, not a failed build: the mixer
    /// still comes up, the output is listed, and `refresh` reports it again.
    #[test]
    fn an_unavailable_destination_is_a_state_not_a_failure() {
        // A device pattern nothing will match.
        let ghost = OutputConfig {
            device: Some("pipefader-no-such-device".into()),
            ..OutputConfig::master(0, "ghost")
        };
        let out = Output::open(&ghost, SAMPLE_RATE, BLOCK_SIZE).expect("builds");
        assert_eq!(out.state(), OutputState::Missing);
        assert!(!out.is_live());
        assert_eq!(out.status().name, "ghost");

        // A rate the config does not allow: the engine rate has to be in `sample_rates`.
        let wrong_rate = OutputConfig {
            sample_rates: vec![48_000],
            ..OutputConfig::master(0, "48k-only")
        };
        let out = Output::open(&wrong_rate, SAMPLE_RATE, BLOCK_SIZE).expect("builds");
        assert_eq!(
            out.state(),
            OutputState::Disabled,
            "a rate mismatch disables the output"
        );
        assert!(wrong_rate.allows_engine_rate(48_000));
        assert!(!wrong_rate.allows_engine_rate(SAMPLE_RATE));
    }

    /// The engine rate is allowed by default; anything else is not.
    #[test]
    fn the_default_rate_allow_list_is_the_engine_rate() {
        let cfg = OutputConfig::master(0, "x");
        assert!(
            cfg.sample_rates.is_empty(),
            "the default is empty, not a literal 44.1k"
        );
        assert!(cfg.allows_engine_rate(SAMPLE_RATE));
        assert!(
            cfg.allows_engine_rate(48_000),
            "an empty list follows the engine's rate"
        );
    }

    #[test]
    fn a_requested_device_buffer_is_clamped_to_the_backend_range() {
        let range = cpal::SupportedBufferSize::Range {
            min: 128,
            max: 2048,
        };
        assert_eq!(clamp_device_buffer(512, &range), 512);
        assert_eq!(
            clamp_device_buffer(64, &range),
            128,
            "too small is raised to the minimum"
        );
        assert_eq!(
            clamp_device_buffer(9999, &range),
            2048,
            "too large is lowered to the maximum"
        );
        assert_eq!(
            clamp_device_buffer(512, &cpal::SupportedBufferSize::Unknown),
            512,
            "an unknown range accepts the request"
        );
    }

    /// The device may be absent (CI) or present (a real card). Either way `open` must not panic, and
    /// must never hand back an output that silently produces nothing while claiming to be live.
    #[test]
    fn open_either_succeeds_or_reports_a_real_failure() {
        let cfg = OutputConfig::master(0, "probe");
        match Output::open(&cfg, crate::SAMPLE_RATE, BLOCK_SIZE) {
            Ok(out) => {
                // A sink means "no device"; anything else means a started stream.
                assert_eq!(
                    !out.is_live(),
                    out._stream.is_none(),
                    "state/stream disagree"
                );
            }
            Err(err) => assert!(!err.message().is_empty()),
        }
    }
}

#[cfg(test)]
mod device_probe {
    use super::*;

    /// Prints what the host offers: `cargo test -p audio output_devices_probe --
    /// --ignored --nocapture`. A debugging aid for "my interface is not in the list".
    #[test]
    #[ignore]
    fn output_devices_probe() {
        let devices = output_devices(Some(hyper_mixx_rate()));
        println!("{} output device(s):", devices.len());
        for device in &devices {
            println!(
                "  {}{}  [{}]  accepts={:?}  channels={}  rates={}",
                device.name,
                if device.is_default { "  [default]" } else { "" },
                device.description,
                device.accepts,
                device.channels,
                device.rates
            );
        }
        let host = cpal::default_host();
        println!("host: {:?}", host.id());
        if let Ok(all) = host.output_devices() {
            let names: Vec<String> = all.map(|device| device_name(&device)).collect();
            println!("cpal sees {} device(s)", names.len());
        }
    }

    fn hyper_mixx_rate() -> u32 {
        44_100
    }
}
