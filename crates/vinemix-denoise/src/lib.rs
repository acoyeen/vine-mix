//! Noise suppression for VineMix, entirely in Rust: [`RnNoise`], RNNoise
//! v0.2 with the upstream `0b50c45` model.
//!
//! It is a faithful port of the pinned C library the 0.5 engine linked,
//! verified sample-for-sample against it by the reference tests in
//! `vinemix-oracle`. All state is allocated by the constructor; processing
//! and state copies never allocate.

// The port keeps the C library's literal constants (twiddles, 2*pi, 1/sqrt 2)
// so its output stays bit-exact with the reference.
#![allow(clippy::approx_constant, clippy::excessive_precision)]

pub mod rnnoise;

pub use rnnoise::{Kernel, RnNoise};