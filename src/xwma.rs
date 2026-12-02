//! xWMA (RIFF/XWMA) output — the format used by XAudio2 in games.
//!
//! Reimplements the essential function of Microsoft's `xWMAEncode`: we already
//! encoded PCM -> WMA into a temp ASF via the Windows Media Format SDK; here we
//! read the raw compressed WMA packets back with `IWMSyncReader` (compressed
//! mode) and repackage them into the RIFF container with the `dpds` seek table
//! (cumulative decoded byte counts per packet).
//!
//! Like the encoder module, this is an FFI/COM boundary, so `unsafe` is allowed
//! and each block is justified with a SAFETY note.
#![allow(unsafe_code)]

use std::io::Write as _;

use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Media::WindowsMediaFormat::{INSSBuffer, IWMSyncReader, WMCreateSyncReader};

use crate::util::{AppError, Result, ERROR_CANNOT_OPEN_OUTFILE};

// Returned by IWMSyncReader::GetNextSample when the stream is exhausted.
const NS_E_NO_MORE_SAMPLES: HRESULT = HRESULT(0xC00D_0BCFu32 as i32);
const WAVE_FORMAT_WMAUDIO2: u16 = 0x0161;

/// Read the compressed WMA packets from `asf_path` and write a RIFF/XWMA file
/// to `out_path`. `sample_rate`/`channels` are the WMA's decoded output format;
/// `bitrate_bps` is the target bitrate (bits per second).
pub fn write_from_asf(
    asf_path: &str,
    out_path: &str,
    sample_rate: u32,
    channels: u32,
    bitrate_bps: u32,
) -> Result<()> {
    let wpath: Vec<u16> = asf_path.encode_utf16().chain(std::iter::once(0)).collect();

    // SAFETY: standard WMF sync-reader usage; the reader owns the opened file
    // and is released when `reader` drops at the end of this function.
    let pcm_block_align = (channels * 2) as u128; // xWMA decodes to 16-bit PCM

    // Pass 1: read the raw compressed packets and their presentation start times.
    // (The reported per-sample `duration` is a constant nominal value and is NOT
    // the decoded length, so we use the start times for packet boundaries and a
    // decoded pass below for the exact total.)
    let (data, mut starts, packet_size) = unsafe { read_packets(&wpath)? };
    if data.is_empty() || packet_size == 0 {
        return Err(AppError::new(
            "xWMA: no compressed packets produced",
            ERROR_CANNOT_OPEN_OUTFILE,
        ));
    }

    // Pass 2: decode the stream to PCM to get the exact total decoded byte count.
    let total_bytes = unsafe { decoded_total_bytes(&wpath)? };

    // xWMA / RIFF sizes are 32-bit; refuse rather than silently truncate.
    if data.len() as u64 > u32::MAX as u64 || total_bytes > u32::MAX as u64 {
        return Err(AppError::new(
            "xWMA output too large (>4 GB)",
            ERROR_CANNOT_OPEN_OUTFILE,
        ));
    }

    // Build dpds: cumulative decoded bytes at each packet boundary. The boundary
    // for packet i is the start time of packet i+1; the final entry is pinned to
    // the exact decoded total. Values are clamped monotonic and within total.
    starts.push(u64::MAX); // sentinel end for the last packet
    let n = data.len() / packet_size as usize;
    let mut dpds: Vec<u32> = Vec::with_capacity(n);
    let mut prev: u32 = 0;
    for i in 0..n {
        let v = if i + 1 >= n {
            total_bytes as u32
        } else {
            let frames = (starts[i + 1] as u128 * sample_rate as u128) / 10_000_000u128;
            ((frames * pcm_block_align) as u64).min(total_bytes) as u32
        };
        let v = v.max(prev); // keep non-decreasing
        dpds.push(v);
        prev = v;
        if std::env::var("XWMA_DEBUG").is_ok() {
            let _ = writeln!(std::io::stderr(), "dpds[{i}] = {v}");
        }
    }

    write_riff(
        out_path,
        sample_rate,
        channels as u16,
        bitrate_bps / 8,
        packet_size as u16,
        &dpds,
        &data,
    )
}

/// Read the compressed WMA packets of stream 1: returns (data, start_times, packet_size).
unsafe fn read_packets(wpath: &[u16]) -> Result<(Vec<u8>, Vec<u64>, u32)> {
    let reader: IWMSyncReader = WMCreateSyncReader(None, 0)?;
    reader.Open(PCWSTR(wpath.as_ptr()))?;
    reader.SetReadStreamSamples(1, true)?; // TRUE -> raw compressed packets

    let mut data: Vec<u8> = Vec::new();
    let mut starts: Vec<u64> = Vec::new();
    let mut packet_size: u32 = 0;

    loop {
        let mut sample: Option<INSSBuffer> = None;
        let (mut time, mut duration) = (0u64, 0u64);
        let (mut flags, mut output_num, mut stream_num) = (0u32, 0u32, 0u16);
        match reader.GetNextSample(
            1,
            &mut sample,
            &mut time,
            &mut duration,
            &mut flags,
            &mut output_num,
            &mut stream_num,
        ) {
            Ok(()) => {}
            Err(e) if e.code() == NS_E_NO_MORE_SAMPLES => break,
            Err(e) => return Err(e.into()),
        }
        let buf = match sample {
            Some(b) => b,
            None => break,
        };
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: u32 = 0;
        buf.GetBufferAndLength(&mut ptr, &mut len)?;
        // SAFETY: ptr/len describe `buf`'s buffer for this scope.
        data.extend_from_slice(std::slice::from_raw_parts(ptr, len as usize));
        starts.push(time);
        if packet_size == 0 {
            packet_size = len;
        }
    }
    reader.Close()?;
    Ok((data, starts, packet_size))
}

/// Decode stream 1 to PCM and return the exact total decoded byte count.
unsafe fn decoded_total_bytes(wpath: &[u16]) -> Result<u64> {
    let reader: IWMSyncReader = WMCreateSyncReader(None, 0)?;
    reader.Open(PCWSTR(wpath.as_ptr()))?;
    reader.SetReadStreamSamples(1, false)?; // FALSE -> decoded PCM

    let mut total: u64 = 0;
    loop {
        let mut sample: Option<INSSBuffer> = None;
        let (mut time, mut duration) = (0u64, 0u64);
        let (mut flags, mut output_num, mut stream_num) = (0u32, 0u32, 0u16);
        match reader.GetNextSample(
            1,
            &mut sample,
            &mut time,
            &mut duration,
            &mut flags,
            &mut output_num,
            &mut stream_num,
        ) {
            Ok(()) => {}
            Err(e) if e.code() == NS_E_NO_MORE_SAMPLES => break,
            Err(e) => return Err(e.into()),
        }
        let buf = match sample {
            Some(b) => b,
            None => break,
        };
        total += buf.GetLength()? as u64;
    }
    reader.Close()?;
    Ok(total)
}

fn write_riff(
    path: &str,
    sample_rate: u32,
    channels: u16,
    avg_bytes_per_sec: u32,
    block_align: u16,
    dpds: &[u32],
    data: &[u8],
) -> Result<()> {
    let fmt_size: u32 = 18;
    let dpds_size: u32 = (dpds.len() * 4) as u32;
    let data_size: u32 = data.len() as u32;
    let data_pad: u32 = data_size & 1; // RIFF chunks are word-aligned

    let riff_size: u32 = 4 + (8 + fmt_size) + (8 + dpds_size) + (8 + data_size + data_pad);

    let mut out: Vec<u8> = Vec::with_capacity((riff_size + 8) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"XWMA");

    // 'fmt ' — WAVEFORMATEX for WMA2.
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&fmt_size.to_le_bytes());
    out.extend_from_slice(&WAVE_FORMAT_WMAUDIO2.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&avg_bytes_per_sec.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes()); // wBitsPerSample
    out.extend_from_slice(&0u16.to_le_bytes()); // cbSize

    // 'dpds' — cumulative decoded byte counts.
    out.extend_from_slice(b"dpds");
    out.extend_from_slice(&dpds_size.to_le_bytes());
    for v in dpds {
        out.extend_from_slice(&v.to_le_bytes());
    }

    // 'data' — the raw WMA packets.
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(data);
    if data_pad == 1 {
        out.push(0);
    }

    std::fs::write(path, &out)
        .map_err(|_| AppError::new("Cannot write xWMA output", ERROR_CANNOT_OPEN_OUTFILE))?;
    Ok(())
}
