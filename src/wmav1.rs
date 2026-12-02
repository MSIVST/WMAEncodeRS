use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom};
use std::path::Path;

use wmaencoders::util::{AppError, Result, ERROR_CANNOT_OPEN_OUTFILE, ERROR_ENCODER};

use crate::codec_tool::{input_path, staged_output};

pub fn encode(source: &str, dest: &str, bitrate: i32) -> Result<()> {
    let source = input_path(source)?;
    staged_output(dest, "output.wma", |_, output| {
        let file = File::create_new(output).map_err(|error| {
            AppError::new(
                format!("Cannot open WMA1 output: {error}"),
                ERROR_CANNOT_OPEN_OUTFILE,
            )
        })?;
        wmav1_rust::encode(&source, BufWriter::new(file), bitrate as u32 * 1000).map_err(
            |error| AppError::new(format!("Cannot encode WMA1: {error}"), ERROR_ENCODER),
        )?;
        let tag = audio_tag(output).map_err(|error| {
            AppError::new(format!("Cannot read WMA1 output: {error}"), ERROR_ENCODER)
        })?;
        if tag != Some(0x0160) {
            return Err(AppError::new(
                "Expected a WMA1 ASF stream (tag 0x0160)",
                ERROR_ENCODER,
            ));
        }
        Ok(())
    })
}

fn audio_tag(path: &Path) -> io::Result<Option<u16>> {
    const ASF_HEADER: [u8; 16] = [
        0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c,
    ];
    const ASF_STREAM: [u8; 16] = [
        0x91, 0x07, 0xdc, 0xb7, 0xb7, 0xa9, 0xcf, 0x11, 0x8e, 0xe6, 0, 0xc0, 0x0c, 0x20, 0x53, 0x65,
    ];
    const ASF_AUDIO: [u8; 16] = [
        0x40, 0x9e, 0x69, 0xf8, 0x4d, 0x5b, 0xcf, 0x11, 0xa8, 0xfd, 0, 0x80, 0x5f, 0x5c, 0x44, 0x2b,
    ];
    const ASF_DATA: [u8; 16] = [
        0x36, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c,
    ];
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut header = [0; 30];
    reader.read_exact(&mut header)?;
    let end = u64::from_le_bytes(header[16..24].try_into().unwrap());
    if header[..16] != ASF_HEADER || end < 30 || end >= len {
        return Ok(None);
    }
    let count = u32::from_le_bytes(header[24..28].try_into().unwrap());
    let mut start = 30u64;
    let mut tag = None;
    for _ in 0..count {
        if end - start < 24 {
            return Ok(None);
        }
        let mut object = [0; 24];
        reader.read_exact(&mut object)?;
        let size = u64::from_le_bytes(object[16..].try_into().unwrap());
        if size < 24 || size > end - start {
            return Ok(None);
        }
        if object[..16] == ASF_STREAM && size >= 80 {
            let mut stream = [0; 56];
            reader.read_exact(&mut stream)?;
            if stream[..16] == ASF_AUDIO {
                tag = Some(u16::from_le_bytes([stream[54], stream[55]]));
                break;
            }
        }
        start += size;
        reader.seek(SeekFrom::Start(start))?;
    }
    if tag.is_none() || len - end <= 50 {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(end))?;
    let mut data = [0; 48];
    reader.read_exact(&mut data)?;
    let data_size = u64::from_le_bytes(data[16..24].try_into().unwrap());
    let packets = u64::from_le_bytes(data[40..48].try_into().unwrap());
    if data[..16] != ASF_DATA || !(51..=len - end).contains(&data_size) || packets == 0 {
        return Ok(None);
    }
    Ok(tag)
}
