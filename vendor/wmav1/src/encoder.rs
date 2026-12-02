// SPDX-License-Identifier: LGPL-2.1-or-later
// WMA1-only Rust port of the FFmpeg encoder and shared setup.
// Copyright (c) 2007 Michael Niedermayer
// Copyright (c) 2002-2007 The FFmpeg Project. See NOTICE.md.

use crate::mdct::Mdct;
use crate::tables::{Table, TABLES};

const CRITICAL_FREQS: [usize; 25] = [
    100, 200, 300, 400, 510, 630, 770, 920, 1080, 1270, 1480, 1720, 2000, 2320, 2700, 3150, 3700,
    4400, 5300, 6400, 7700, 9500, 12000, 15500, 24500,
];

pub struct Config {
    pub sample_rate: u32,
    pub channels: usize,
    pub bitrate: u32,
    pub frame_len: usize,
    pub block_align: usize,
    frame_bits: usize,
    bands: usize,
    noise_flags: usize,
    table_base: usize,
}

impl Config {
    pub fn new(sample_rate: u32, channels: usize, bitrate: u32) -> Result<Self, String> {
        if !(8_000..=48_000).contains(&sample_rate) || !(1..=2).contains(&channels) {
            return Err("WMA1 requires 8–48 kHz mono or stereo PCM".into());
        }
        if !(24_000..=320_000).contains(&bitrate) {
            return Err("WMA1 bitrate must be 24–320 kbps".into());
        }
        let frame_bits = match sample_rate {
            0..=16_000 => 9,
            16_001..=32_000 => 10,
            _ => 11,
        };
        let frame_len = 1 << frame_bits;
        let bps = bitrate as f32 / (sample_rate as f32 * channels as f32);
        let stereo_bps = if channels == 2 { bps * 1.6 } else { bps };
        // Some profiles signal high-band noise flags; this encoder sends
        // coefficients for those bands, so their flag bits are always zero.
        let high_ratio = match sample_rate {
            44100 if stereo_bps >= 0.61 => None,
            44100 => Some(0.4),
            22050 if stereo_bps >= 1.16 => None,
            22050 if stereo_bps >= 0.72 => Some(0.7),
            22050 => Some(0.6),
            16000 if bps > 0.5 => Some(0.5),
            16000 => Some(0.3),
            11025 => Some(0.7),
            8000 if bps <= 0.625 => Some(0.5),
            8000 if bps > 0.75 => None,
            8000 => Some(0.65),
            _ if bps >= 0.8 => Some(0.75),
            _ if bps >= 0.6 => Some(0.6),
            _ => Some(0.5),
        };
        let mut bands = 0;
        let mut noise_flags = 0;
        let mut previous = 0;
        let end_coef = frame_len - frame_len * 9 / 100;
        for freq in CRITICAL_FREQS {
            let end = ((frame_len * 2 * freq + sample_rate as usize / 2) / sample_rate as usize)
                .min(frame_len);
            bands += 1;
            if let Some(ratio) = high_ratio {
                let high_start = (frame_len as f64 * ratio + 0.5) as usize;
                if end.min(end_coef) > previous.max(high_start) {
                    noise_flags += 1;
                }
            }
            previous = end;
            if end == frame_len {
                break;
            }
        }
        let table_base = if sample_rate >= 32000 && stereo_bps < 0.72 {
            0
        } else if sample_rate >= 32000 && stereo_bps < 1.16 {
            2
        } else {
            4
        };
        Ok(Self {
            sample_rate,
            channels,
            bitrate,
            frame_len,
            block_align: bitrate as usize * frame_len / (sample_rate as usize * 8),
            frame_bits,
            bands,
            noise_flags,
            table_base,
        })
    }
}

struct Bits<'a> {
    output: Option<&'a mut [u8]>,
    used: usize,
    limit: usize,
}

impl Bits<'_> {
    fn put(&mut self, width: usize, value: u32) -> Option<()> {
        let end = self.used + width;
        if end > self.limit {
            return None;
        }
        // Rate-control trials count bits without writing packet bytes.
        if let Some(output) = &mut self.output {
            let mut remaining = width;
            let mut offset = self.used;
            while remaining != 0 {
                let shift = offset & 7;
                let take = remaining.min(8 - shift);
                remaining -= take;
                let bits = (value >> remaining) & ((1 << take) - 1);
                output[offset >> 3] |= (bits as u8) << (8 - shift - take);
                offset += take;
            }
        }
        self.used = end;
        Some(())
    }

    fn align(&mut self) -> Option<()> {
        self.put((8 - self.used % 8) % 8, 0)
    }
}

pub struct Encoder {
    pub config: Config,
    mdct: Mdct,
    previous: Vec<Vec<f32>>,
    coefficients: Vec<Vec<f32>>,
    code_starts: [Vec<usize>; 2],
    packet: Vec<u8>,
}

impl Encoder {
    pub fn new(config: Config) -> Self {
        let code_starts = std::array::from_fn(|channel| {
            TABLES[config.table_base + channel]
                .levels
                .iter()
                .scan(2, |start, &runs| {
                    let value = *start;
                    *start += usize::from(runs);
                    Some(value)
                })
                .collect()
        });
        Self {
            mdct: Mdct::new(config.frame_len),
            previous: vec![vec![0.0; config.frame_len]; config.channels],
            coefficients: vec![vec![0.0; config.frame_len]; config.channels],
            code_starts,
            packet: vec![0; config.block_align],
            config,
        }
    }

    pub fn encode(&mut self, samples: &[Vec<f32>]) -> Result<&[u8], String> {
        for (ch, input) in samples.iter().enumerate() {
            self.mdct
                .transform(&self.previous[ch], input, &mut self.coefficients[ch]);
            self.previous[ch].copy_from_slice(input);
        }
        if self.config.channels == 2 {
            let (left, right) = self.coefficients.split_at_mut(1);
            for (l, r) in left[0].iter_mut().zip(&mut right[0]) {
                let (a, b) = (*l * 0.5, *r * 0.5);
                *l = a + b;
                *r = a - b;
            }
        }
        let limit = self.packet.len() * 8;
        let mut gain = 128;
        for step in [64, 32, 16, 8, 4, 2, 1] {
            let candidate = gain - step;
            if pack(
                &self.config,
                &self.coefficients,
                &self.code_starts,
                candidate,
                &mut Bits {
                    output: None,
                    used: 0,
                    limit,
                },
            )
            .is_some()
            {
                gain = candidate;
            }
        }
        self.packet.fill(0);
        let mut bits = Bits {
            output: Some(&mut self.packet),
            used: 0,
            limit,
        };
        pack(
            &self.config,
            &self.coefficients,
            &self.code_starts,
            gain,
            &mut bits,
        )
        .ok_or("WMA1 frame exceeds the packet budget; try a higher bitrate")?;
        let size = bits.used / 8;
        self.packet[size..].fill(b'N');
        Ok(&self.packet)
    }
}

fn pack(
    config: &Config,
    coefficients: &[Vec<f32>],
    starts: &[Vec<usize>; 2],
    gain: u32,
    bits: &mut Bits<'_>,
) -> Option<()> {
    if config.channels == 2 {
        bits.put(1, 1)?; // mid/side stereo
    }
    for _ in 0..config.channels {
        bits.put(1, 1)?; // channel coded
    }
    let mut stored_gain = gain - 1;
    while stored_gain >= 127 {
        bits.put(7, 127)?;
        stored_gain -= 127;
    }
    bits.put(7, stored_gain)?;
    for _ in 0..config.channels * config.noise_flags {
        bits.put(1, 0)?;
    }
    for _ in 0..config.channels {
        bits.put(5, 10)?; // starting exponent 20 encoded as (20 - 10)
        for _ in 1..config.bands {
            bits.put(1, 0)?; // AAC scale-factor VLC for a zero delta
        }
    }
    let level_bits = match gain {
        0..=14 => 13,
        15..=31 => 12,
        32..=39 => 11,
        40..=44 => 10,
        _ => 9,
    };
    let scale = (config.frame_len as f32 / 2.0).sqrt() / 10f32.powf(gain as f32 * 0.05);
    let end = config.frame_len - config.frame_len * 9 / 100;
    for (ch, coeffs) in coefficients.iter().enumerate() {
        let table = &TABLES[config.table_base + ch];
        let mut run = 0;
        for &value in &coeffs[3..end] {
            let level = (value * scale).round_ties_even() as i32;
            if level == 0 {
                run += 1;
                continue;
            }
            let abs = level.unsigned_abs();
            let level_index = abs as usize - 1;
            let code = if table
                .levels
                .get(level_index)
                .is_some_and(|&count| run < usize::from(count))
            {
                starts[ch][level_index] + run
            } else {
                0
            };
            put_vlc(bits, table, code)?;
            if code == 0 {
                if abs >= 1 << level_bits {
                    return None;
                }
                bits.put(level_bits, abs)?;
                bits.put(config.frame_bits, run as u32)?;
            }
            bits.put(1, u32::from(level < 0))?;
            run = 0;
        }
        if run != 0 {
            put_vlc(bits, table, 1)?;
        }
        if config.channels == 2 {
            bits.align()?;
        }
    }
    bits.align()
}

fn put_vlc(bits: &mut Bits<'_>, table: &Table, code: usize) -> Option<()> {
    bits.put(usize::from(table.widths[code]), table.codes[code])
}
