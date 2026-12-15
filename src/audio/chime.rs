//! Device loopback cannot exclude a process. Briefly attenuate the notification
//! frequencies in that path only, before encoding either desktop or mixed audio.
use super::{Clock, TICKS};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const NOTES: [(f32, f32, f32); 2] = [(0.0, 659.25, 0.18), (0.10, 987.77, 0.20)];
static FILTER_UNTIL: AtomicU64 = AtomicU64::new(0);

pub(crate) fn played() {
    if let Ok(clock) = Clock::new() {
        // Include output startup latency after PlaySound returns. The mixer
        // trails playback by 80 ms, so it can fade in before the first note.
        FILTER_UNTIL.store(clock.origin + TICKS / 2, Ordering::Relaxed);
    }
}

pub(super) struct ChimeFilter {
    bands: [Notch; 2],
    wet: f32,
}

impl Default for ChimeFilter {
    fn default() -> Self {
        Self {
            bands: NOTES.map(|(_, hz, _)| Notch::new(hz)),
            wet: 0.0,
        }
    }
}

impl ChimeFilter {
    pub(super) fn process(&mut self, frames: &mut [[f32; 2]], timestamp: u64) {
        self.apply(frames, timestamp < FILTER_UNTIL.load(Ordering::Relaxed));
    }

    fn apply(&mut self, frames: &mut [[f32; 2]], active: bool) {
        if !active && self.wet == 0.0 {
            return;
        }
        // 5 ms crossfade avoids a step when the filter enters or leaves.
        let delta = if active { 1.0 } else { -1.0 } / 240.0;
        for frame in frames {
            self.wet = (self.wet + delta).clamp(0.0, 1.0);
            if self.wet == 0.0 {
                *self = Self::default();
                return;
            }
            let mut filtered = *frame;
            for band in &mut self.bands {
                band.process(&mut filtered);
            }
            for (sample, value) in frame.iter_mut().zip(filtered) {
                *sample += self.wet * (value - *sample);
            }
        }
    }
}

// Two cascaded biquad notches per note to attenuate the envelope as well as
// the steady tone. Each channel carries its own state across mixer blocks.
struct Notch {
    b0: f32,
    b1: f32,
    a2: f32,
    state: [[[f32; 2]; 2]; 2],
}

impl Notch {
    fn new(hz: f32) -> Self {
        let omega = std::f32::consts::TAU * hz / 48_000.0;
        let alpha = omega.sin() * 65.0 / hz;
        let b0 = 1.0 / (1.0 + alpha);
        Self {
            b0,
            b1: -2.0 * omega.cos() * b0,
            a2: (1.0 - alpha) * b0,
            state: Default::default(),
        }
    }

    fn process(&mut self, frame: &mut [f32; 2]) {
        for stage in &mut self.state {
            for (sample, [z1, z2]) in frame.iter_mut().zip(stage) {
                let out = self.b0 * *sample + *z1;
                *z1 = self.b1 * (*sample - out) + *z2;
                *z2 = self.b0 * *sample - self.a2 * out;
                *sample = out;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_fallback_attenuates_real_chime_and_keeps_other_audio() {
        let wave = crate::feedback::chime(1.0);
        let mut frames: Vec<_> = wave[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .map(|(i, bytes)| {
                let note = i16::from_le_bytes(*bytes) as f32 / 32768.0;
                let game = (std::f32::consts::TAU * 200.0 * i as f32 / 48_000.0).sin() * 0.1;
                [note, game]
            })
            .collect();
        let energy = |frames: &[[f32; 2]], channel: usize| {
            frames.iter().map(|s| s[channel].powi(2)).sum::<f32>()
        };
        let before = frames.clone();
        let mut filter = ChimeFilter::default();
        filter.apply(&mut frames, false);
        assert_eq!(frames, before);
        for block in frames.chunks_mut(1024) {
            filter.apply(block, true);
        }
        let residual = energy(&frames, 0) / energy(&before, 0);
        assert!(residual < 0.001, "Residual chime power {residual}");
        assert!(energy(&frames, 1) > energy(&before, 1) * 0.95);
        filter.apply(&mut [[0.0; 2]; 1024], false);
        let mut clean = before.clone();
        filter.apply(&mut clean, false);
        assert_eq!(clean, before);
    }
}
