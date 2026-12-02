// SPDX-License-Identifier: LGPL-2.1-or-later

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub struct Pcm {
    reader: BufReader<File>,
    pub sample_rate: u32,
    pub channels: usize,
    pub samples: u64,
}

impl Pcm {
    pub fn open(path: &Path) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Expected a nonempty 16-bit PCM RIFF/WAVE file",
            )
        };
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        let mut head = [0; 12];
        reader.read_exact(&mut head)?;
        if &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
            return Err(invalid());
        }
        let riff_end = 8 + u64::from(u32::from_le_bytes(head[4..8].try_into().unwrap()));
        if riff_end > size {
            return Err(invalid());
        }
        let mut format = None;
        let mut data = None;
        while reader.stream_position()? + 8 <= riff_end {
            let mut chunk = [0; 8];
            reader.read_exact(&mut chunk)?;
            let length = u64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
            let start = reader.stream_position()?;
            let end = start + length;
            if end > riff_end {
                return Err(invalid());
            }
            if &chunk[..4] == b"fmt " && length >= 16 && format.is_none() {
                let mut bytes = [0; 40];
                reader.read_exact(&mut bytes[..length.min(40) as usize])?;
                let le16 = |i| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
                let tag = le16(0);
                let channels = usize::from(le16(2));
                let bits = le16(14);
                let extensible_pcm = tag == 0xfffe
                    && length >= 40
                    && le16(16) >= 22
                    && le16(18) == 16
                    && bytes[24..40] == [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113];
                if (tag != 1 && !extensible_pcm)
                    || bits != 16
                    || !(1..=2).contains(&channels)
                    || usize::from(le16(12)) != channels * 2
                {
                    return Err(invalid());
                }
                let rate = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
                format = Some((rate, channels));
            }
            if &chunk[..4] == b"data" && data.is_none() {
                data = Some((start, length));
            }
            if format.is_some() && data.is_some() {
                break;
            }
            reader.seek(SeekFrom::Start(end + (length % 2)))?;
        }
        let (sample_rate, channels) = format.ok_or_else(invalid)?;
        let (position, length) = data.ok_or_else(invalid)?;
        let stride = (channels * 2) as u64;
        if length == 0 || length % stride != 0 {
            return Err(invalid());
        }
        reader.seek(SeekFrom::Start(position))?;
        Ok(Self {
            reader,
            sample_rate,
            channels,
            samples: length / stride,
        })
    }

    pub fn read_frame(
        &mut self,
        buffers: &mut [Vec<f32>],
        frames: usize,
        scratch: &mut [u8],
    ) -> io::Result<()> {
        let stride = self.channels * 2;
        let bytes = &mut scratch[..frames * stride];
        self.reader.read_exact(bytes)?;
        let scale = 2.0 / buffers[0].len() as f32;
        for chunk in buffers.iter_mut() {
            chunk[frames..].fill(0.0);
        }
        for (i, pcm) in bytes.chunks_exact(stride).enumerate() {
            for (ch, channel) in buffers.iter_mut().enumerate() {
                channel[i] = f32::from(i16::from_le_bytes([pcm[ch * 2], pcm[ch * 2 + 1]])) * scale;
            }
        }
        Ok(())
    }
}
