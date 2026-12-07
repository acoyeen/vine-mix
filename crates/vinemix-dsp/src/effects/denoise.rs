//! Denoiser: RNNoise v0.2 on 10 ms blocks, blended with the original by the
//! node's Mix.
//!
//! The network adds a fixed 1440-frame latency. The dry path is delayed to
//! match, so Mix and graph Bypass stay aligned.

use vinemix_denoise::RnNoise;
use vinemix_model::config::DenoiserSettings;
use vinemix_rt::Frame;

use crate::util::{clean, frame, Smooth};

const BLOCK: usize = 480;
pub const LATENCY: usize = 1440;

/// Engine-processed and delayed-dry frames for one input frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Processed {
    pub wet: Frame,
    pub dry: Frame,
}

pub struct Denoise {
    active: [Box<RnNoise>; 2],
    pristine: [Box<RnNoise>; 2],
    input: [[f32; BLOCK]; 2],
    output: [[f32; BLOCK]; 2],
    dry: Box<[Frame; LATENCY]>,
    position: usize,
    dry_position: usize,
    mix: Smooth,
}

fn mix(a: Frame, b: Frame, amount: f64) -> Frame {
    if amount == 0.0 {
        return a;
    }
    if amount == 1.0 {
        return b;
    }
    frame(
        f64::from(a.left) + (f64::from(b.left) - f64::from(a.left)) * amount,
        f64::from(a.right) + (f64::from(b.right) - f64::from(a.right)) * amount,
    )
}

impl Denoise {
    pub fn new() -> Self {
        assert_eq!(RnNoise::FRAME_SIZE, BLOCK, "Unexpected RNNoise frame size.");
        Self {
            active: [RnNoise::new(), RnNoise::new()],
            pristine: [RnNoise::new(), RnNoise::new()],
            input: [[0.0; BLOCK]; 2],
            output: [[0.0; BLOCK]; 2],
            dry: Box::new([Frame::SILENT; LATENCY]),
            position: 0,
            dry_position: 0,
            mix: Smooth::default(),
        }
    }

    pub fn configure(&mut self, setting: &DenoiserSettings) {
        self.mix.set(setting.rnnoise_mix);
    }

    pub fn reset(&mut self) {
        for channel in 0..2 {
            self.active[channel].copy_state_from(&self.pristine[channel]);
        }
        self.input = [[0.0; BLOCK]; 2];
        self.output = [[0.0; BLOCK]; 2];
        self.dry.fill(Frame::SILENT);
        self.position = 0;
        self.dry_position = 0;
        self.mix = Smooth::default();
    }

    pub fn inherit(&mut self, old: &Self) {
        for channel in 0..2 {
            self.active[channel].copy_state_from(&old.active[channel]);
        }
        self.input = old.input;
        self.output = old.output;
        self.dry.copy_from_slice(&old.dry[..]);
        self.position = old.position;
        self.dry_position = old.dry_position;
        self.mix = old.mix;
    }

    pub fn process(&mut self, sample: Frame) -> Processed {
        let strength = self.mix.next();
        let delayed = self.dry[self.dry_position];
        self.dry[self.dry_position] = sample;
        self.dry_position = (self.dry_position + 1) % LATENCY;
        let cleaned =
            Frame::new(self.output[0][self.position] / 32768.0, self.output[1][self.position] / 32768.0);
        self.input[0][self.position] = (clean(f64::from(sample.left)).clamp(-1.0, 1.0) * 32768.0) as f32;
        self.input[1][self.position] = (clean(f64::from(sample.right)).clamp(-1.0, 1.0) * 32768.0) as f32;
        self.position += 1;
        if self.position == BLOCK {
            self.position = 0;
            for channel in 0..2 {
                self.active[channel].process_frame(&mut self.output[channel], &self.input[channel]);
            }
        }
        Processed { wet: mix(delayed, cleaned, strength), dry: delayed }
    }
}

impl Default for Denoise {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Denoise {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Denoise").field("position", &self.position).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(n: usize) -> Frame {
        let t = n as f32;
        let voice = (t * 0.021).sin() * 0.3 * ((t * 0.0004).sin() * 0.5 + 0.5);
        let noise = ((n as u32).wrapping_mul(2_654_435_761) >> 16) as f32 / 65_536.0 - 0.5;
        Frame::new(voice + noise * 0.02, voice * 0.9 + noise * 0.02)
    }

    #[test]
    fn mix_blends_the_aligned_original_with_the_denoised_signal() {
        let run = |amount: f64| {
            let mut denoise = Denoise::new();
            denoise.configure(&DenoiserSettings { rnnoise_mix: amount });
            (0..LATENCY * 4).map(|n| denoise.process(signal(n))).collect::<Vec<_>>()
        };
        let (original, half, full) = (run(0.0), run(0.5), run(1.0));
        for (n, frames) in original.iter().enumerate() {
            let expected = if n < LATENCY { Frame::SILENT } else { signal(n - LATENCY) };
            assert_eq!(frames.dry, expected, "dry frame {n} is the input delayed by the node latency");
            assert_eq!(frames.wet, frames.dry, "Mix 0 passes the delayed original");
        }
        assert!(full.iter().skip(LATENCY).any(|f| f.wet != f.dry), "Mix 100% is the denoised signal");
        for ((a, b), c) in original.iter().zip(&half).zip(&full) {
            assert_eq!(b.wet, mix(a.wet, c.wet, 0.5));
        }
    }
}
