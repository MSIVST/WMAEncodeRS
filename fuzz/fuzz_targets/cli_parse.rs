// Fuzz the command-line parser. The input bytes are split on NUL into args
// (argv[0] is prepended), then handed to Params::parse.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut argv: Vec<String> = vec!["WMAEncodeRS".to_string()];
    for part in data.split(|&b| b == 0) {
        argv.push(String::from_utf8_lossy(part).into_owned());
    }
    let _ = wmaencoders::params::Params::parse(&argv);
});
