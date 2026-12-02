// SPDX-License-Identifier: LGPL-2.1-or-later
// Minimal fixed-size audio packet muxer based on FFmpeg n9.1 asfenc.c.
// Copyright (c) 2000, 2001 Fabrice Bellard. See NOTICE.md.

use crate::encoder::Config;
use std::io::{self, Write};

const HEADER: [u8; 16] = [
    0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c,
];
const DATA: [u8; 16] = [
    0x36, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c,
];
const FILE: [u8; 16] = [
    0xa1, 0xdc, 0xab, 0x8c, 0x47, 0xa9, 0xcf, 0x11, 0x8e, 0xe4, 0, 0xc0, 0x0c, 0x20, 0x53, 0x65,
];
const STREAM: [u8; 16] = [
    0x91, 0x07, 0xdc, 0xb7, 0xb7, 0xa9, 0xcf, 0x11, 0x8e, 0xe6, 0, 0xc0, 0x0c, 0x20, 0x53, 0x65,
];
const AUDIO: [u8; 16] = [
    0x40, 0x9e, 0x69, 0xf8, 0x4d, 0x5b, 0xcf, 0x11, 0xa8, 0xfd, 0, 0x80, 0x5f, 0x5c, 0x44, 0x2b,
];
const AUDIO_SPREAD: [u8; 16] = [
    0x50, 0xcd, 0xc3, 0xbf, 0x8f, 0x61, 0xcf, 0x11, 0x8b, 0xb2, 0, 0xaa, 0, 0xb4, 0xe2, 0x20,
];
const FILE_ID: [u8; 16] = [
    0x23, 0x45, 0xd8, 0xbd, 0x3c, 0x89, 0x85, 0x47, 0xa4, 0xa1, 0x65, 0x2a, 0xbe, 0x45, 0xd9, 0x0c,
];
const PREROLL_MS: u32 = 3100;
const PACKET_OVERHEAD: usize = 26;
const HEADER_BYTES: u64 = 30 + 104 + 108;

fn object(w: &mut impl Write, guid: &[u8; 16], size: u64) -> io::Result<()> {
    w.write_all(guid)?;
    w.write_all(&size.to_le_bytes())
}

pub fn header(w: &mut impl Write, c: &Config, samples: u64, packets: u64) -> io::Result<()> {
    let duration = samples * 10_000_000 / u64::from(c.sample_rate);
    let packet_size = c.block_align + PACKET_OVERHEAD;
    let data_size = 50 + packets * packet_size as u64;
    object(w, &HEADER, HEADER_BYTES)?;
    w.write_all(&2u32.to_le_bytes())?;
    w.write_all(&[1, 2])?;

    object(w, &FILE, 104)?;
    w.write_all(&FILE_ID)?;
    for value in [
        HEADER_BYTES + data_size,
        0,
        packets,
        duration + u64::from(PREROLL_MS) * 10_000,
        duration,
        u64::from(PREROLL_MS),
    ] {
        w.write_all(&value.to_le_bytes())?;
    }
    let total_bitrate =
        (packet_size as u64 * u64::from(c.sample_rate) * 8).div_ceil(c.frame_len as u64) as u32;
    for value in [2, packet_size as u32, packet_size as u32, total_bitrate] {
        w.write_all(&value.to_le_bytes())?;
    }
    object(w, &STREAM, 108)?;
    w.write_all(&AUDIO)?;
    w.write_all(&AUDIO_SPREAD)?;
    w.write_all(&0u64.to_le_bytes())?;
    w.write_all(&22u32.to_le_bytes())?;
    w.write_all(&8u32.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?;
    w.write_all(&0u32.to_le_bytes())?;
    w.write_all(&0x0160u16.to_le_bytes())?;
    w.write_all(&(c.channels as u16).to_le_bytes())?;
    w.write_all(&c.sample_rate.to_le_bytes())?;
    w.write_all(&(c.bitrate / 8).to_le_bytes())?;
    let block_align = (c.block_align as u16).to_le_bytes();
    w.write_all(&block_align)?;
    w.write_all(&[16, 0, 4, 0, 0, 0, 1, 0])?; // 16-bit PCM, four-byte WMA1 private data
    w.write_all(&[1])?;
    w.write_all(&block_align)?;
    w.write_all(&block_align)?;
    w.write_all(&[1, 0, 0])?;

    object(w, &DATA, data_size)?;
    w.write_all(&FILE_ID)?;
    w.write_all(&packets.to_le_bytes())?;
    w.write_all(&[1, 1])
}

pub fn packet(
    w: &mut impl Write,
    payload: &[u8],
    index: u64,
    rate: u32,
    frame_len: usize,
) -> io::Result<()> {
    let position = |i: u64| (i * frame_len as u64 * 1000 / u64::from(rate)) as u32;
    let timestamp = position(index);
    let duration = (position(index + 1) - timestamp) as u16;
    // Error-correction prefix, one payload, implicit packet length.
    let mut header = [0u8; PACKET_OVERHEAD];
    header[..5].copy_from_slice(&[0x82, 0, 0, 0, 0x5d]);
    header[5..9].copy_from_slice(&timestamp.to_le_bytes());
    header[9..11].copy_from_slice(&duration.to_le_bytes());
    header[11] = 0x81; // clean point, stream 1
    header[12] = index as u8;
    header[17] = 8;
    header[18..22].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[22..26].copy_from_slice(&(PREROLL_MS + timestamp).to_le_bytes());
    w.write_all(&header)?;
    w.write_all(payload)
}
