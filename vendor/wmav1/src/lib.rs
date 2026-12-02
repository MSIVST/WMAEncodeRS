// SPDX-License-Identifier: LGPL-2.1-or-later

mod asf;
mod encoder;
mod mdct;
mod tables;
mod wav;

use encoder::{Config, Encoder};
use std::error::Error;
use std::io::Write;
use std::path::Path;

/// Encode a 16-bit PCM WAV as WMA1 in an ASF stream.
///
/// The caller owns the destination and handles incomplete output on error.
pub fn encode(input: &Path, mut writer: impl Write, bitrate: u32) -> Result<(), Box<dyn Error>> {
    let mut pcm = wav::Pcm::open(input)?;
    let mut encoder = Encoder::new(Config::new(pcm.sample_rate, pcm.channels, bitrate)?);
    let frame_len = encoder.config.frame_len;
    let frames = pcm.samples.div_ceil(frame_len as u64);

    let mut scratch = vec![0; frame_len * pcm.channels * 2];
    let mut samples = vec![vec![0.0; frame_len]; pcm.channels];
    // The first packet primes the lapped transform. A final zero input
    // frame emits the overlap that would otherwise be left at EOF.
    asf::header(&mut writer, &encoder.config, pcm.samples, frames + 1)?;
    let mut remaining = pcm.samples;
    for index in 0..=frames {
        let count = remaining.min(frame_len as u64) as usize;
        pcm.read_frame(&mut samples, count, &mut scratch)?;
        let payload = encoder.encode(&samples)?;
        asf::packet(&mut writer, payload, index, pcm.sample_rate, frame_len)?;
        remaining -= count as u64;
    }
    writer.flush()?;
    Ok(())
}
