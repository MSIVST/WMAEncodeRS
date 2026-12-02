//! WMAEncodeRS library surface.
//!
//! Exposes the modules so the binary and the fuzz harnesses can share them.
//! All `unsafe` is confined to the COM/FFI modules (encoder/decode/xwma/
//! xwma_decode); everything else is unsafe-free and the crate enforces it:
#![deny(unsafe_code)]

pub mod decode;
pub mod encoder;
pub mod params;
pub mod util;
pub mod wav;
pub mod xwma;
pub mod xwma_decode;

/// XMA2 container support and packet inspection.
#[cfg(feature = "xma")]
pub mod xma2;
#[cfg(feature = "xma")]
pub mod xma2_decode;
