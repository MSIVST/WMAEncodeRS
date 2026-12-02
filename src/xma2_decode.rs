//! XMA2 packet/envelope inspection and de-framing.
//!
//! XMA2 is WMA Professional carried in an Xbox-360 packet envelope. This module
//! strips that envelope — 2048-byte packets, variable-length WMA-Pro frames that
//! may span packet boundaries — and reports the packet/frame layout. It does not
//! implement codec DSP or call a decoder.
//!
//! The envelope bit layout in `deframe` follows the XMA2 packet-header
//! layout in Microsoft's `xma2defs.h`: a 32-bit big-endian
//! packet header `[6b FrameCount][15b FrameOffsetInBits][3b PacketMetaData][8b
//! PacketSkipCount]`, with each frame prefixed by a 15-bit length field. Only
//! the facts of that layout are used here; the code is our own.

use crate::util::{AppError, Result, ERROR_CANNOT_OPEN_INFILE};
use crate::xma2::Xma2File;

// --- Envelope constants (facts from the XMA2 packet spec / xma2defs.h) -------

/// Each XMA2 packet is a fixed 2048 bytes.
pub const XMA_BYTES_PER_PACKET: usize = 2048;
/// ...which is 16384 bits.
pub const XMA_BITS_PER_PACKET: usize = XMA_BYTES_PER_PACKET * 8;
/// Each packet begins with a 4-byte (32-bit) header.
pub const XMA_PACKET_HEADER_BYTES: usize = 4;
/// Bit width of a frame's leading length field.
pub const XMA_BITS_IN_FRAME_LENGTH_FIELD: usize = 15;
/// A length field of all-ones marks "no more frames" (invalid/terminator).
pub const XMA_FINAL_FRAME_MARKER: u32 = 0x7FFF;
/// Each frame decodes to exactly 512 samples (sanity/oracle use).
pub const XMA_SAMPLES_PER_FRAME: u32 = 512;
/// Bytes of payload after each packet's 4-byte header (2048 - 4 = 2044).
pub const XMA_PACKET_PAYLOAD_BYTES: usize = XMA_BYTES_PER_PACKET - XMA_PACKET_HEADER_BYTES;
/// A `frame_offset_in_bits` strictly greater than this means the packet carries
/// no frame of its own (skip it). 16351 = 2044 bytes * 8 - 1, per the XMA spec.
pub const XMA_NO_FRAME_OFFSET: u32 = (XMA_PACKET_PAYLOAD_BYTES as u32) * 8 - 1;

// --- A minimal MSB-first bit reader over the packet data --------------------

/// Reads bits most-significant-first from a byte slice, tracking an absolute
/// bit position. XMA2 frame fields are not byte-aligned and frames span packet
/// boundaries, so the reader operates on a contiguous "stream payload" buffer
/// (one stream's packet data regions concatenated, headers removed).
struct BitReader<'a> {
    bytes: &'a [u8],
    /// Absolute bit position from the start of `bytes`.
    pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        BitReader { bytes, pos: 0 }
    }

    #[inline]
    fn bits_remaining(&self) -> usize {
        (self.bytes.len() * 8).saturating_sub(self.pos)
    }

    /// Read `n` bits (n <= 32) MSB-first. Returns `None` if fewer than `n` bits
    /// remain.
    fn read(&mut self, n: usize) -> Option<u32> {
        debug_assert!(n <= 32);
        if self.bits_remaining() < n {
            return None;
        }
        let mut v: u32 = 0;
        for _ in 0..n {
            let byte = self.bytes[self.pos >> 3];
            let bit = (byte >> (7 - (self.pos & 7))) & 1;
            v = (v << 1) | bit as u32;
            self.pos += 1;
        }
        Some(v)
    }

    /// Peek `n` bits without advancing.
    fn peek(&self, n: usize) -> Option<u32> {
        let mut clone = BitReader {
            bytes: self.bytes,
            pos: self.pos,
        };
        clone.read(n)
    }
}

// --- The XMA2 packet header -------------------------------------------------

/// Decoded 32-bit XMA2 packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PacketHeader {
    /// Number of frames that *begin* in this packet.
    frame_count: u32,
    /// Bit offset (within the packet's data region, i.e. after the 32-bit
    /// header) of the first frame that begins in this packet.
    frame_offset_in_bits: u32,
    /// Always 1 for XMA2.
    #[allow(dead_code)]
    metadata: u32,
    /// Number of packets belonging to other streams to skip to reach this
    /// stream's next packet (0 for single-stream files).
    skip_count: u32,
}

impl PacketHeader {
    /// Parse the 32-bit big-endian header from a packet's first 4 bytes:
    /// `[6b FrameCount][15b FrameOffsetInBits][3b PacketMetaData][8b SkipCount]`.
    fn parse(packet: &[u8]) -> Option<PacketHeader> {
        if packet.len() < XMA_PACKET_HEADER_BYTES {
            return None;
        }
        let word = u32::from_be_bytes([packet[0], packet[1], packet[2], packet[3]]);
        Some(PacketHeader {
            frame_count: word >> 26,                     // top 6 bits
            frame_offset_in_bits: (word >> 11) & 0x7FFF, // next 15 bits
            metadata: (word >> 8) & 0x7,                 // next 3 bits
            skip_count: word & 0xFF,                     // low 8 bits
        })
    }
}

// --- De-framing -------------------------------------------------------------

/// One reassembled WMA-Pro frame from the XMA2 envelope, byte-aligned for
/// analysis or a future decoder path. `bit_len` is the frame's exact length in
/// bits (including the 15-bit length field); the trailing bits of the final byte
/// are zero padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WmaProFrame {
    pub bytes: Vec<u8>,
    pub bit_len: usize,
}

/// Copy `frame_bits` MSB-first bits starting at `reader`'s current position
/// into a fresh byte-aligned buffer. Advances the reader. Returns `None` if the
/// reader runs out of bits.
fn copy_frame_bits(reader: &mut BitReader, frame_bits: usize) -> Option<WmaProFrame> {
    if reader.bits_remaining() < frame_bits {
        return None;
    }
    let mut buf = vec![0u8; frame_bits.div_ceil(8)];
    for i in 0..frame_bits {
        let bit = reader.read(1)? as u8;
        if bit != 0 {
            buf[i >> 3] |= 1 << (7 - (i & 7));
        }
    }
    Some(WmaProFrame {
        bytes: buf,
        bit_len: frame_bits,
    })
}

/// Extract frames that start in one packet. The last frame can continue into
/// later packets in the same stream, up to the next packet's first frame.
fn deframe_packet(
    payload: &[u8],
    start_bit: usize,
    end_bit: usize,
    frame_count: u32,
    frames: &mut Vec<WmaProFrame>,
) {
    let mut reader = BitReader::new(payload);
    reader.pos = start_bit;

    for _ in 0..frame_count {
        let Some(len_field) = reader.peek(XMA_BITS_IN_FRAME_LENGTH_FIELD) else {
            break; // out of bits
        };
        if len_field == XMA_FINAL_FRAME_MARKER || len_field == 0 {
            break; // explicit end marker / padding
        }
        let frame_bits = len_field as usize;
        if frame_bits < XMA_BITS_IN_FRAME_LENGTH_FIELD
            || frame_bits > end_bit.saturating_sub(reader.pos)
        {
            break;
        }
        let Some(frame) = copy_frame_bits(&mut reader, frame_bits) else {
            break; // truncated tail
        };
        frames.push(frame);
    }
}

/// Follow one stream's packet chain and record where each packet starts its
/// own frames. Re-anchoring at these offsets skips padding between blocks.
fn deframe_stream(
    data: &[u8],
    first_packet: usize,
    assigned: &mut [bool],
) -> Result<Vec<WmaProFrame>> {
    let mut payload = Vec::new();
    let mut starts = Vec::new();
    let mut idx = first_packet;

    while idx < assigned.len() {
        if std::mem::replace(&mut assigned[idx], true) {
            return Err(AppError::new(
                "XMA2 packet chains overlap",
                ERROR_CANNOT_OPEN_INFILE,
            ));
        }
        let base = idx * XMA_BYTES_PER_PACKET;
        let end = (base + XMA_BYTES_PER_PACKET).min(data.len());
        let packet = &data[base..end];
        let Some(hdr) = PacketHeader::parse(packet) else {
            break; // trailing partial packet (< 4 bytes)
        };
        if hdr.frame_count > 0 && hdr.frame_offset_in_bits <= XMA_NO_FRAME_OFFSET {
            starts.push((
                payload.len() * 8 + hdr.frame_offset_in_bits as usize,
                hdr.frame_count,
            ));
        }
        if packet.len() > XMA_PACKET_HEADER_BYTES {
            payload.extend_from_slice(&packet[XMA_PACKET_HEADER_BYTES..]);
        }
        // Advance to this stream's next packet.
        idx += (hdr.skip_count as usize) + 1;
    }
    let mut frames = Vec::new();
    for (index, &(start, count)) in starts.iter().enumerate() {
        let end = starts
            .get(index + 1)
            .map_or(payload.len() * 8, |next| next.0);
        deframe_packet(&payload, start, end, count, &mut frames);
    }
    Ok(frames)
}

/// Strip the Xbox envelope from an XMA2 file's `data` and return the contained
/// WMA-Pro frames, in stream-major then frame order (stream 0's frames, then
/// stream 1's, …). Implements the published XMA bitstream rules:
///   * **Deinterleave streams** by walking each stream's packets via
///     `packetSkip` (the first `num_streams` packets are in order, then skip).
///   * **Skip data-less packets** whose `frame_offset_in_bits` exceeds the
///     payload (> 16351) — they carry no frame of their own.
///   * **Frames span packet boundaries**: each stream's packet payloads are
///     concatenated (headers removed) before frame-walking.
///   * **Anchor at each packet's first frame** so block padding cannot end
///     extraction early. Each packet's `FrameCount` bounds the number read.
pub fn deframe(file: &Xma2File) -> Result<Vec<WmaProFrame>> {
    Ok(deframe_streams(file)?.into_iter().flatten().collect())
}

fn deframe_streams(file: &Xma2File) -> Result<Vec<Vec<WmaProFrame>>> {
    let data = &file.data;
    if data.is_empty() {
        return Err(AppError::new(
            "XMA2 data chunk is empty",
            ERROR_CANNOT_OPEN_INFILE,
        ));
    }
    let mut assigned = vec![false; data.len().div_ceil(XMA_BYTES_PER_PACKET)];
    let num_streams = usize::from(file.format.num_streams.max(1)).min(assigned.len());
    let streams: Vec<_> = (0..num_streams)
        .map(|stream| deframe_stream(data, stream, &mut assigned))
        .collect::<Result<_>>()?;
    if streams.iter().all(Vec::is_empty) {
        return Err(AppError::new(
            "XMA2 data contains no decodable frames",
            ERROR_CANNOT_OPEN_INFILE,
        ));
    }
    Ok(streams)
}

/// Repack paired or all-mono XMA2 into single-stream files for PC decoders.
/// Compressed payload bits stay intact; packet skips and seek tables are local
/// to each output stream.
pub fn split_paired_streams(file: &Xma2File) -> Result<Vec<Xma2File>> {
    split_streams(file, None)
}

pub fn split_streams(file: &Xma2File, layout: Option<&[u16]>) -> Result<Vec<Xma2File>> {
    let bad = || {
        AppError::new(
            "Unsupported XMA2 packet or channel layout",
            ERROR_CANNOT_OPEN_INFILE,
        )
    };
    let channels = file.format.n_channels;
    let streams = file.format.num_streams;
    let block_size = file.format.bytes_per_block as usize;
    let packet_size = XMA_BYTES_PER_PACKET;
    let mask = file.format.channel_mask;
    if !(2..=8).contains(&channels)
        || streams < 2
        || (mask != 0 && mask.count_ones() != channels as u32)
        || block_size == 0
        || !block_size.is_multiple_of(packet_size)
        || !file.data.len().is_multiple_of(packet_size)
        || file.data.len() / packet_size < streams as usize
        || !file.validate().is_empty()
    {
        return Err(bad());
    }
    let stream_channels = match layout {
        Some(layout)
            if layout.len() == usize::from(streams)
                && layout.iter().all(|&count| matches!(count, 1 | 2))
                && layout.iter().map(|&count| u32::from(count)).sum::<u32>() == u32::from(channels) =>
        {
            layout.to_vec()
        }
        Some(_) => return Err(bad()),
        None if streams == channels => vec![1; usize::from(streams)],
        None if streams == channels.div_ceil(2) => (0..streams)
            .map(|stream| (channels - stream * 2).min(2))
            .collect(),
        None => return Err(AppError::new(
            "XMA2 stream widths are ambiguous; supply --xma2-stream-channels with each stream's channel count",
            ERROR_CANNOT_OPEN_INFILE,
        )),
    };
    let packets: Vec<_> = file.data.chunks_exact(packet_size).collect();
    let mut assigned = vec![false; packets.len()];
    let mut result = Vec::with_capacity(streams as usize);
    for (stream, channel_count) in stream_channels.into_iter().enumerate() {
        let mut index = stream;
        let mut data = Vec::new();
        while index < packets.len() {
            if std::mem::replace(&mut assigned[index], true) {
                return Err(bad());
            }
            let packet = packets[index];
            let skip_byte = data.len() + 3;
            data.extend_from_slice(packet);
            data[skip_byte] = 0;
            index += packet[3] as usize + 1;
        }
        let mut samples = 0u32;
        let seek: Vec<u32> = data
            .chunks(block_size)
            .map(|block| {
                for packet in block.chunks_exact(packet_size) {
                    samples = samples
                        .checked_add((packet[0] >> 2) as u32 * XMA_SAMPLES_PER_FRAME)
                        .ok_or_else(bad)?;
                }
                Ok(samples)
            })
            .collect::<Result<_>>()?;
        if samples != file.format.samples_encoded || seek.is_empty() {
            return Err(bad());
        }
        let mut format = file.format.clone();
        format.num_streams = 1;
        format.n_channels = channel_count;
        format.channel_mask = 0;
        format.block_align = format.n_channels * 2;
        format.block_count = u16::try_from(seek.len()).map_err(|_| bad())?;
        format.loop_begin = 0;
        format.loop_length = 0;
        format.loop_count = 0;
        result.push(Xma2File {
            format,
            seek,
            data,
            extra_chunks: Vec::new(),
        });
    }
    if packets
        .iter()
        .zip(assigned)
        .any(|(packet, seen)| !seen && packet[0] >> 2 != 0)
    {
        return Err(bad());
    }
    Ok(result)
}

/// A per-packet summary of the XMA2 envelope, for the inspect report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacketSummary {
    pub index: usize,
    /// Frames that begin in this packet (from the packet header).
    pub frame_count: u32,
    /// Bit offset of the first frame that begins in this packet.
    pub frame_offset_in_bits: u32,
    /// Packets of other streams to skip to reach this stream's next packet.
    pub skip_count: u32,
}

/// Walk the `data` chunk and summarize each 2048-byte packet's header. Pure;
/// never fails (truncated trailing packets are simply skipped) — this is the
/// inspect-time view, separate from the stricter `deframe` decode path.
pub fn packet_summaries(file: &Xma2File) -> Vec<PacketSummary> {
    let mut out = Vec::new();
    for (index, packet) in file.data.chunks(XMA_BYTES_PER_PACKET).enumerate() {
        let Some(hdr) = PacketHeader::parse(packet) else {
            break;
        };
        out.push(PacketSummary {
            index,
            frame_count: hdr.frame_count,
            frame_offset_in_bits: hdr.frame_offset_in_bits,
            skip_count: hdr.skip_count,
        });
    }
    out
}

/// Human-readable report of the Xbox packet/frame envelope, appended to the
/// Tier-1 container report by the `.xma` inspect path. `verbose` adds a
/// per-packet table. Deinterleaves and de-frames all streams.
pub fn envelope_report(file: &Xma2File, verbose: bool) -> String {
    let mut s = String::new();
    let packets = packet_summaries(file);
    let total_frames: u64 = packets.iter().map(|p| u64::from(p.frame_count)).sum();

    s.push_str("XMA2 envelope (Xbox packets/frames)\n");
    s.push_str(&format!(
        "  packets       : {} x {} bytes\n",
        packets.len(),
        XMA_BYTES_PER_PACKET
    ));
    s.push_str(&format!(
        "  streams       : {}\n",
        file.format.num_streams.max(1)
    ));
    s.push_str(&format!(
        "  frames        : {} declared across all streams ({} stream samples @ {}/frame)\n",
        total_frames,
        total_frames * u64::from(XMA_SAMPLES_PER_FRAME),
        XMA_SAMPLES_PER_FRAME
    ));

    {
        // Deframe (all streams) and confirm the extracted count.
        match deframe_streams(file) {
            Ok(streams) => {
                let counts: Vec<_> = streams.iter().map(Vec::len).collect();
                let total_bits: u64 = streams.iter().flatten().map(|f| f.bit_len as u64).sum();
                s.push_str(&format!(
                    "  deframed      : {} WMA-Pro frames extracted ({} bits)\n",
                    counts.iter().sum::<usize>(),
                    total_bits
                ));
                let expected = file.format.samples_encoded / XMA_SAMPLES_PER_FRAME;
                let stream_count = file.format.num_streams.max(1);
                if counts.len() == usize::from(stream_count)
                    && counts.iter().all(|&count| count == expected as usize)
                    && total_frames == u64::from(expected) * u64::from(stream_count)
                {
                    s.push_str("  consistency   : OK (every stream matches samples_encoded/512)\n");
                } else {
                    s.push_str(&format!(
                        "  consistency   : MISMATCH (extracted {counts:?}; expected {expected} frames per stream across {stream_count} stream(s); packet headers declare {total_frames} total)\n"
                    ));
                }
            }
            Err(e) => {
                s.push_str(&format!("  deframed      : <not available: {e}>\n"));
            }
        }
    }

    if verbose && !packets.is_empty() {
        s.push_str("  packet detail :\n");
        s.push_str("    idx   frames  first-frame-bit  skip\n");
        for p in &packets {
            s.push_str(&format!(
                "    {:>3}   {:>6}  {:>15}  {:>4}\n",
                p.index, p.frame_count, p.frame_offset_in_bits, p.skip_count
            ));
        }
    }

    s
}

#[cfg(test)]
mod tests {
    use super::*;

    // Build a synthetic single-stream packet with a given header and a body of
    // `body_bits` taken from `bits` (MSB-first), padded to 2048 bytes.
    fn make_packet(frame_count: u32, frame_offset: u32, skip: u32, body: &[u8]) -> Vec<u8> {
        let word: u32 =
            (frame_count << 26) | ((frame_offset & 0x7FFF) << 11) | (1 << 8) | (skip & 0xFF);
        let mut p = word.to_be_bytes().to_vec();
        p.extend_from_slice(body);
        p.resize(XMA_BYTES_PER_PACKET, 0);
        p
    }

    #[test]
    fn packet_header_bitfields() {
        // FrameCount=12, offset=37, meta=1, skip=0
        let p = make_packet(12, 37, 0, &[]);
        let h = PacketHeader::parse(&p).unwrap();
        assert_eq!(h.frame_count, 12);
        assert_eq!(h.frame_offset_in_bits, 37);
        assert_eq!(h.metadata, 1);
        assert_eq!(h.skip_count, 0);
    }

    #[test]
    fn bitreader_reads_msb_first() {
        let bytes = [0b1010_0000u8, 0b1100_0000];
        let mut r = BitReader::new(&bytes);
        assert_eq!(r.read(3), Some(0b101));
        assert_eq!(r.read(5), Some(0b00000));
        assert_eq!(r.read(2), Some(0b11));
    }

    // Append a frame of `frame_bits` total bits, MSB-first, into `bits` (a Vec
    // of 0/1). First 15 bits = the length; the final bit = `last`. Middle bits
    // are filler 1s. (The final bit is a packet-boundary marker in hardware, not
    // a stream terminator — deframe counts by packet FrameCount, not this bit.)
    fn push_frame(bits: &mut Vec<u8>, frame_bits: usize, last: u8) {
        assert!(frame_bits >= 16);
        for i in (0..15).rev() {
            bits.push(((frame_bits >> i) & 1) as u8);
        }
        for _ in 0..(frame_bits - 16) {
            bits.push(1);
        }
        bits.push(last);
    }

    // Pack a 0/1 bit vector into bytes (MSB-first) for use as packet payload.
    fn pack_bits(bits: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            if b != 0 {
                out[i >> 3] |= 1 << (7 - (i & 7));
            }
        }
        out
    }

    #[test]
    fn deframe_reads_exactly_declared_frame_count() {
        // Packet declares frame_count=2. Three frames are present in the bytes,
        // but only the 2 declared in the header must be read — the third is
        // trailing data that belongs (conceptually) to a later packet's count.
        // (A frame with last-bit 0 in the middle must NOT terminate early.)
        let mut bits = Vec::new();
        push_frame(&mut bits, 40, 0); // last bit 0 mid-stream: must NOT stop here
        push_frame(&mut bits, 48, 1);
        push_frame(&mut bits, 32, 1); // beyond the declared count: ignored
        let body = pack_bits(&bits);
        let data = make_packet(2, 0, 0, &body);
        let f = crate::xma2::Xma2File {
            format: dummy_format(1),
            seek: vec![],
            data,
            extra_chunks: vec![],
        };
        let frames = deframe(&f).unwrap();
        assert_eq!(frames.len(), 2); // exactly frame_count, not 1 (last-bit) or 3
        assert_eq!(frames[0].bit_len, 40);
        assert_eq!(frames[1].bit_len, 48);
    }

    #[test]
    fn deframe_skips_dataless_packet_offset() {
        // First packet declares frame_offset > 16351 (no frame of its own) but
        // still appends payload; the real first frame's offset comes from the
        // second packet. Use one stream; second packet is reached in order.
        // Build: packet0 = data-less marker (offset huge), packet1 = a frame.
        let mut bits = Vec::new();
        push_frame(&mut bits, 64, 0);
        let body1 = pack_bits(&bits);
        let p0 = make_packet(0, XMA_NO_FRAME_OFFSET + 5, 0, &[0u8; 8]);
        let p1 = make_packet(1, 0, 0, &body1);
        let mut data = p0;
        data.extend_from_slice(&p1);
        let f = crate::xma2::Xma2File {
            format: dummy_format(1),
            seek: vec![],
            data,
            extra_chunks: vec![],
        };
        let frames = deframe(&f).unwrap();
        // The first frame offset must come from packet1 (offset 0 within its
        // payload, which starts after packet0's 2044-byte payload).
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].bit_len, 64);
    }

    #[test]
    fn deframe_deinterleaves_two_streams_via_skip() {
        // Two streams: packet0 = stream0, packet1 = stream1 (first n in order),
        // then each has skip to its own next packet. Keep it minimal: one
        // packet per stream, each with a single terminating frame.
        let mut b0 = Vec::new();
        push_frame(&mut b0, 40, 0);
        let mut b1 = Vec::new();
        push_frame(&mut b1, 56, 0);
        // Stream 0 skips over stream 1's packet.
        let p0 = make_packet(1, 0, 1, &pack_bits(&b0));
        let p1 = make_packet(1, 0, 0, &pack_bits(&b1));
        let mut data = p0;
        data.extend_from_slice(&p1);
        let f = crate::xma2::Xma2File {
            format: dummy_format(2),
            seek: vec![],
            data,
            extra_chunks: vec![],
        };
        let frames = deframe(&f).unwrap();
        // Stream 0's frame then stream 1's frame.
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].bit_len, 40);
        assert_eq!(frames[1].bit_len, 56);
    }

    #[test]
    fn deframe_counts_each_stream_across_padded_blocks() {
        let packets: Vec<_> = [40, 48, 56, 64]
            .into_iter()
            .map(|length| {
                let mut bits = Vec::new();
                push_frame(&mut bits, length, 0);
                bits.extend([1; 15]); // end marker before the next block
                make_packet(1, 0, 1, &pack_bits(&bits))
            })
            .collect();
        let mut format = dummy_format(2);
        format.samples_encoded = 1024;
        format.bytes_per_block = (2 * XMA_BYTES_PER_PACKET) as u32;
        format.block_count = 2;
        let mut file = Xma2File {
            format,
            seek: vec![512, 1024],
            data: packets.concat(),
            extra_chunks: vec![],
        };
        let lengths: Vec<_> = deframe(&file).unwrap().iter().map(|f| f.bit_len).collect();
        assert_eq!(lengths, [40, 56, 48, 64]);
        assert!(envelope_report(&file, false).contains("consistency   : OK"));

        // Break only stream 1's final frame body. Its packet still declares it.
        file.data[3 * XMA_BYTES_PER_PACKET + XMA_PACKET_HEADER_BYTES..].fill(0);
        assert!(envelope_report(&file, false).contains("extracted [2, 1]"));
    }

    #[test]
    fn frame_can_cross_into_the_next_packet_before_its_first_frame() {
        let mut bits = Vec::new();
        let first_length = XMA_PACKET_PAYLOAD_BYTES * 8 + 32;
        push_frame(&mut bits, first_length, 0);
        push_frame(&mut bits, 48, 0);
        let bytes = pack_bits(&bits);
        let file = Xma2File {
            format: dummy_format(1),
            seek: vec![],
            data: [
                make_packet(1, 0, 0, &bytes[..XMA_PACKET_PAYLOAD_BYTES]),
                make_packet(1, 32, 0, &bytes[XMA_PACKET_PAYLOAD_BYTES..]),
            ]
            .concat(),
            extra_chunks: vec![],
        };
        let lengths: Vec<_> = deframe(&file).unwrap().iter().map(|f| f.bit_len).collect();
        assert_eq!(lengths, [first_length, 48]);
    }

    #[test]
    fn packet_summaries_reads_all_packets() {
        // Two packets back to back; second is partial-but-headered.
        let mut data = make_packet(5, 32, 0, &[]);
        data.extend_from_slice(&make_packet(3, 64, 0, &[]));
        let f = crate::xma2::Xma2File {
            format: dummy_format(1),
            seek: vec![],
            data,
            extra_chunks: vec![],
        };
        let ps = packet_summaries(&f);
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].frame_count, 5);
        assert_eq!(ps[1].frame_count, 3);
        assert_eq!(ps[1].frame_offset_in_bits, 64);
    }

    #[test]
    fn envelope_report_reports_streams_and_table() {
        // Report must not panic, names the stream count, and (verbose) shows the
        // per-packet table.
        let mut b = Vec::new();
        push_frame(&mut b, 40, 0);
        let p = make_packet(1, 0, 0, &pack_bits(&b));
        let f = crate::xma2::Xma2File {
            format: dummy_format(1),
            seek: vec![],
            data: p,
            extra_chunks: vec![],
        };
        let r = envelope_report(&f, true);
        assert!(r.contains("XMA2 envelope"));
        assert!(r.contains("streams       : 1"));
        assert!(r.contains("packet detail")); // verbose table present
    }

    #[test]
    fn split_keeps_packet_payload_order_and_rejects_overlapping_streams() {
        let mut file = Xma2File {
            format: dummy_format(2),
            seek: vec![1024],
            data: [
                make_packet(1, 0, 1, &[1]),
                make_packet(1, 0, 1, &[2]),
                make_packet(1, 0, 1, &[3]),
                make_packet(1, 0, 0, &[4]),
            ]
            .concat(),
            extra_chunks: vec![],
        };
        file.format.n_channels = 3;
        file.format.block_align = 6;
        file.format.channel_mask = 7;
        file.format.samples_encoded = 1024;
        let streams = split_paired_streams(&file).unwrap();
        assert_eq!(
            (streams[0].format.n_channels, streams[1].format.n_channels),
            (2, 1)
        );
        for (index, stream) in streams.iter().enumerate() {
            assert_eq!(stream.seek, [1024]);
            assert_eq!(stream.data[3], 0);
            assert_eq!(stream.data[4], index as u8 + 1);
            assert_eq!(stream.data[XMA_BYTES_PER_PACKET + 4], index as u8 + 3);
        }
        file.data[3] = 0;
        assert!(split_paired_streams(&file).is_err());
    }

    fn dummy_format(streams: u16) -> crate::xma2::Xma2Format {
        crate::xma2::Xma2Format {
            num_streams: streams,
            channel_mask: 0,
            n_channels: 1,
            samples_per_sec: 44100,
            avg_bytes_per_sec: 0,
            block_align: 2,
            samples_encoded: 512,
            bytes_per_block: 65536,
            play_begin: 0,
            play_length: 512,
            loop_begin: 0,
            loop_length: 0,
            loop_count: 0,
            encoder_version: 4,
            block_count: 1,
        }
    }
}
