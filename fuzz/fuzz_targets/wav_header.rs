// Fuzz the WAV header parser (RIFF/fmt/data walking, WAVEFORMAT(EXTENSIBLE)).
// Exercises the same parser used by the real encode path, on raw bytes.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = wmaencoders::wav::WavReader::open_bytes(data, false);
});
