//! The render side of the engine, packaged so a device callback can own it.
//!
//! The ring exists because the DSP and the device live on different threads: the producer renders
//! blocks into a buffer, the callback drains it, and a callback that finds the buffer short pads
//! silence into the mix. This module is the other arrangement — mixer, transport and command queue in
//! one value, moved into the callback, which renders exactly the frames the device asks for. There is
//! no buffer to run dry, so the only failure left is a mix that takes longer than the device's period
//! (a real xrun) rather than a design that inserts silence.
//!
//! The callback may not block on a lock and the producer may not touch the mixer, so commands and
//! queries arrive over a channel and are applied between blocks.

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use protocol::{Command, CommandResponse, DeckId, Shared};

use crate::mixer::output::map_block;
use crate::mixer::{Feed, Mixer};
use crate::pipeline::Meters;
use crate::sync::SyncGroup;
use crate::BLOCK_SIZE;

/// How many queued operations one block applies. A burst — a controller flooding CCs, a script —
/// must not stretch a block's render past its deadline: the rest wait for the next block.
const OPS_PER_BLOCK: usize = 64;

/// Something the render side has to do between blocks: a command to apply, or a query to answer.
pub enum Op {
    Command {
        command: Command,
        /// Where the answer goes, when the caller expects one. Sent from the callback, which is why
        /// every front-end command that wants an answer carries a channel rather than a lock.
        reply: Option<Sender<CommandResponse>>,
    },
    Query {
        query: Query,
        reply: Sender<QueryResponse>,
    },
}

/// A query the render side alone can answer, because it needs the mixer.
pub enum Query {
    /// The PCM a deck is playing, for out-of-band analysis.
    DeckSource(DeckId),
    /// How many channels the mixer owns — the deck-id range a front-end should accept.
    ChannelCount,
    /// The last block's peaks. The device-side half (overruns, latency) is filled in by whoever
    /// owns the sink, because the mixer no longer knows about devices.
    Meters,
}

pub enum QueryResponse {
    Source(Option<Shared>),
    Count(usize),
    Meters(Meters),
}

/// The mixer, its transport, and the queue feeding it: what a device callback needs to render.
pub struct Engine {
    mixer: Mixer,
    sync: SyncGroup,
    ops: Receiver<Op>,
    sample_rate: u32,
    /// One rendered block, not yet consumed by the device: stereo, `BLOCK_SIZE` frames each side.
    left: Vec<f32>,
    right: Vec<f32>,
    /// Frames of that block already handed out, and how many it holds.
    cursor: usize,
    filled: usize,
    /// Destinations whose device is not the clock: each rendered block is published into one of these.
    feeds: Vec<Feed>,
}

impl Engine {
    pub fn new(
        mixer: Mixer,
        sync: SyncGroup,
        ops: Receiver<Op>,
        sample_rate: u32,
    ) -> Self {
        Self {
            mixer,
            sync,
            ops,
            sample_rate,
            left: vec![0.0; BLOCK_SIZE],
            right: vec![0.0; BLOCK_SIZE],
            cursor: 0,
            filled: 0,
            feeds: Vec::new(),
        }
    }

    /// Takes the follower destinations' rings: what this callback publishes into besides its own device.
    pub fn add_feeds(&mut self, feeds: Vec<Feed>) {
        self.feeds = feeds;
    }

    /// Gives the mixer back, for a caller that decided not to render inline after all.
    #[cfg(test)]
    pub fn into_parts(self) -> (Mixer, SyncGroup) {
        (self.mixer, self.sync)
    }

    /// Fills one device callback's buffer.
    ///
    /// `out` is interleaved at `channels` per frame; the block is rendered on demand, so any chunk
    /// length works and a chunk that spans a block boundary is served by two renders. This is the
    /// whole point: the device asks, the mix is computed, nothing can be short.
    pub fn fill(&mut self, out: &mut [f32], channels: usize, pair: (u16, u16), gain: f32) {
        let channels = channels.max(1);
        let frames = out.len() / channels;
        let mut done = 0;
        while done < frames {
            if self.cursor >= self.filled {
                self.render_block();
                if self.filled == 0 {
                    // Nothing to render (a mixer with no channels): leave the rest as the device
                    // gave it rather than spinning.
                    break;
                }
            }
            let take = (self.filled - self.cursor).min(frames - done);
            let src = self.cursor..self.cursor + take;
            map_block(
                &mut out[done * channels..(done + take) * channels],
                &self.left[src.clone()],
                &self.right[src],
                channels,
                pair,
                gain,
            );
            self.cursor += take;
            done += take;
        }
    }

    /// Applies what is queued, then renders one block into [`Self::left`]/[`Self::right`].
    fn render_block(&mut self) {
        self.apply_ops();
        self.sync.prepare(&mut self.mixer);
        let ctx = self.mixer.make_ctx(self.sample_rate);
        self.mixer.process(&ctx);
        let sum = &self.mixer.master().sum;
        let frames = sum.frames().min(BLOCK_SIZE);
        self.left[..frames].copy_from_slice(&sum.l[..frames]);
        self.right[..frames].copy_from_slice(&sum.r[..frames]);
        for feed in &mut self.feeds {
            feed.publish(&self.left[..frames], &self.right[..frames]);
        }
        self.cursor = 0;
        self.filled = frames;
    }

    /// Drains the queue, up to [`OPS_PER_BLOCK`] operations.
    fn apply_ops(&mut self) {
        for _ in 0..OPS_PER_BLOCK {
            match self.ops.try_recv() {
                Ok(Op::Command { command, reply }) => {
                    let response = crate::pipeline::route_engine(&mut self.mixer, &mut self.sync, command)
                        .unwrap_or(CommandResponse::Ok);
                    if let Some(reply) = reply {
                        let _ = reply.send(response);
                    }
                }
                Ok(Op::Query { query, reply }) => {
                    let response = self.answer(query);
                    let _ = reply.send(response);
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn answer(&self, query: Query) -> QueryResponse {
        match query {
            Query::DeckSource(deck_id) => QueryResponse::Source(
                self.mixer
                    .deck(deck_id as usize)
                    .filter(|deck| deck.total_frames() > 0)
                    .map(crate::Deck::source),
            ),
            Query::ChannelCount => QueryResponse::Count(self.mixer.channel_count()),
            Query::Meters => {
                let channels = self.mixer.channel_count();
                QueryResponse::Meters(Meters {
                    master_peak: self.mixer.master_peak(),
                    cue_peak: self.mixer.cue_peak(),
                    master_reduction_db: self.mixer.master_reduction_db(),
                    // Filled in by the sink's owner: the mixer no longer knows about devices.
                    overruns: 0,
                    latency_frames: 0,
                    deck_peaks: (0..channels)
                        .map(|index| self.mixer.channel(index).map_or(0.0, |channel| channel.peak()))
                        .collect(),
                    channels: (0..channels)
                        .filter_map(|index| self.mixer.channel(index))
                        .map(|channel| {
                            let (flow, deck, crossfader, cue_send, gain) = channel.levels();
                            crate::pipeline::ChannelLevels {
                                flow,
                                deck,
                                crossfader,
                                cue_send,
                                gain,
                            }
                        })
                        .collect(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::Deck;
    use std::sync::Arc;

    use crate::mixer::{silent_test_channel, MixerConfig};
    use crate::CHANNELS;
    use crate::SAMPLE_RATE;

    /// A mixer with one channel, one deck of a constant ramp, and nothing queued.
    fn engine(config: MixerConfig) -> Engine {
        let mixer = Mixer::new(config, SAMPLE_RATE).expect("the test topology builds");
        let (_tx, rx) = crossbeam_channel::unbounded();
        let mut engine = Engine::new(mixer, SyncGroup::default(), rx, SAMPLE_RATE);
        engine.left = vec![0.0; BLOCK_SIZE];
        engine
    }

    fn playing(config: MixerConfig) -> Engine {
        let mut engine = engine(config);
        let deck = Deck::new(ramp(32));
        deck.play();
        engine
            .mixer
            .channel_mut(0)
            .expect("one channel")
            .replace_deck(deck);
        engine
    }

    fn ramp(frames: usize) -> Shared {
        let mut samples = Vec::with_capacity(frames * CHANNELS);
        for i in 0..frames {
            let value = (i as f32 / frames as f32) * 2.0 - 1.0;
            samples.extend_from_slice(&[value; CHANNELS]);
        }
        Arc::new(crate::media::PcmPool::from_decoded(crate::media::DecodedAudio {
            pcm: samples,
            total_frames: frames as u64,
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS,
        })) as Shared
    }

    /// The property the inline path exists for: a callback of *any* length is fully filled, from one
    /// render or several, with nothing left silent. With a ring this is the case that pads.
    #[test]
    fn an_odd_chunk_length_is_rendered_not_padded() {
        let mut engine = playing(silent_test_channel());
        // 1000 frames is not a multiple of the 256-frame block: three blocks plus a remainder.
        let mut out = vec![f32::NAN; 1000 * CHANNELS];
        engine.fill(&mut out, CHANNELS, (0, 1), 1.0);
        assert!(
            out.iter().all(|sample| sample.is_finite()),
            "every frame was written"
        );
        // ...and the next callback continues where that one stopped, rather than starting over.
        let mut next = vec![f32::NAN; 300 * CHANNELS];
        engine.fill(&mut next, CHANNELS, (0, 1), 1.0);
        assert!(next.iter().all(|sample| sample.is_finite()));
        assert_ne!(
            out[out.len() - 1],
            next[0],
            "the last frame of one callback is not repeated as the first of the next"
        );
    }

    /// A quiet mix is still finite zeros rather than whatever the device handed us.
    #[test]
    fn silence_is_written_when_nothing_is_playing() {
        let mut engine = engine(silent_test_channel());
        let mut out = vec![f32::NAN; 512 * CHANNELS];
        engine.fill(&mut out, CHANNELS, (0, 1), 1.0);
        assert!(out.iter().all(|sample| *sample == 0.0), "an idle deck is silence");
    }

    /// Commands are applied between blocks and answered on the caller's channel.
    #[test]
    fn a_queued_command_is_applied_and_answered() {
        let engine = engine(silent_test_channel());
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let (ops_tx, ops_rx) = crossbeam_channel::unbounded();
        // Rebuild with the queue we control.
        let (mixer, sync) = engine.into_parts();
        let mut engine = Engine::new(mixer, sync, ops_rx, SAMPLE_RATE);
        ops_tx
            .send(Op::Command {
                command: Command::SetFader {
                    target: protocol::FaderTarget::Master,
                    value: -0.5,
                },
                reply: Some(reply_tx),
            })
            .expect("the queue is open");
        let mut out = vec![0.0; 256 * CHANNELS];
        engine.fill(&mut out, CHANNELS, (0, 1), 1.0);
        assert_eq!(engine.mixer.master().fader.target(), -0.5);
        assert!(matches!(reply_rx.try_recv(), Ok(CommandResponse::Ok)));
    }

    /// A query is answered from inside the callback, with the meter fields the sink still owns left
    /// for it to fill.
    #[test]
    fn a_queued_query_is_answered_from_the_render_side() {
        let engine = playing(silent_test_channel());
        let (ops_tx, ops_rx) = crossbeam_channel::unbounded();
        let (mixer, sync) = engine.into_parts();
        let mut engine = Engine::new(mixer, sync, ops_rx, SAMPLE_RATE);
        let (reply_tx, reply_rx) = crossbeam_channel::unbounded();
        ops_tx
            .send(Op::Query {
                query: Query::Meters,
                reply: reply_tx,
            })
            .expect("the queue is open");
        let mut out = vec![0.0; 256 * CHANNELS];
        engine.fill(&mut out, CHANNELS, (0, 1), 1.0);
        match reply_rx.try_recv() {
            Ok(QueryResponse::Meters(meters)) => {
                assert!(meters.deck_peaks.len() == 1, "one channel");
                assert_eq!(meters.latency_frames, 0, "the sink fills that in");
            }
            other => panic!("expected meters, got {other:?}", other = other.is_ok()),
        }
    }
}
