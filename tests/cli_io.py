"""Windows CLI pipe and failure tests. Requires ffmpeg and ffprobe on PATH."""

import argparse
import math
import os
from pathlib import Path
import random
import struct
import subprocess
import tempfile
import wave

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("exe", type=lambda path: Path(path).resolve())
parser.add_argument("--mutations", type=int, default=0)
args = parser.parse_args()

ASF = bytes.fromhex("3026b2758e66cf11a6d900aa0062ce6c")
TIMEOUT = 30


def audio_frames(path):
    with wave.open(str(path), "rb") as wav:
        assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (44100, 2, 2)
        return wav.getnframes()


with tempfile.TemporaryDirectory(prefix="wma-cli-") as directory:
    root = Path(directory)
    temp = root / "temp"
    temp.mkdir()
    env = dict(os.environ, TMP=str(temp), TEMP=str(temp))
    source = root / "audio source.wav"
    frames = 44100 * 4 + 137
    pcm = b"".join(
        struct.pack("<hh", int(10000 * math.sin(i / 20)), int(9000 * math.sin(i / 27)))
        for i in range(frames)
    )
    with wave.open(str(source), "wb") as wav:
        wav.setparams((2, 2, 44100, frames, "NONE", "not compressed"))
        wav.writeframes(pcm)
    seed = source.read_bytes()

    def run(*options, data=None):
        return subprocess.run(
            [args.exe, *options], input=data, capture_output=True, cwd=root,
            env=env, timeout=TIMEOUT,
        )

    def success(*options, data=None):
        result = run(*options, data=data)
        assert result.returncode == 0, (options, result.returncode, result.stderr)
        return result

    def no_residue():
        assert not list(temp.iterdir()), list(temp.iterdir())
        assert not list(root.glob(".wmaenc-codec-*"))

    def probe(path, codec):
        result = subprocess.check_output([
            "ffprobe", "-v", "error", "-show_entries", "stream=codec_name",
            "-of", "csv=p=0", path,
        ], timeout=TIMEOUT)
        assert result.strip() == codec, result

    cases = [
        ("stdin-to-file", (source.name, "file.wma"), ("-", "piped.wma"), (), seed),
        ("two-pass WAV", (source.name, "file.wma"), ("-", "-"), ("-m", "cbr2pass"), seed),
        ("two-pass raw", (source.name, "file.wma"), ("-", "-"), ("-m", "cbr2pass"), pcm),
        ("raw PCM", (source.name, "file.wma"), ("-", "-"), (), pcm),
    ]
    for name, file_args, pipe_args, options, data in cases:
        pipe_options = (*options, "--raw") if name.endswith("raw") or name == "raw PCM" else options
        success(*file_args, *options, "-s")
        result = success(*pipe_args, *pipe_options, "-v", data=data)
        payload = result.stdout if pipe_args[-1] == "-" else (root / "piped.wma").read_bytes()
        assert payload.startswith(ASF) and b"output:" in result.stderr
        (root / "piped.wma").write_bytes(payload)
        for stem in ("file", "piped"):
            probe(root / f"{stem}.wma", b"wmav2")
            success(f"{stem}.wma", f"{stem}.wav")
        assert (root / "file.wav").read_bytes() == (root / "piped.wav").read_bytes(), name
        assert audio_frames(root / "piped.wav") >= frames, name
        no_residue()
        print(name, "passed", flush=True)

    with subprocess.Popen(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", source, "-f", "wav", "pipe:1"],
        stdout=subprocess.PIPE,
    ) as producer:
        result = subprocess.run(
            [args.exe, "-", "-", "--xwma", "-b", "48", "-v"], stdin=producer.stdout,
            capture_output=True, cwd=root, env=env, timeout=TIMEOUT,
        )
        producer.stdout.close()
        assert producer.wait(timeout=TIMEOUT) == 0
    assert result.returncode == 0 and result.stdout.startswith(b"RIFF")
    assert result.stdout[8:12] == b"XWMA" and b"output:" in result.stderr
    (root / "consumer.xwma").write_bytes(result.stdout)
    success("consumer.xwma", "consumer.wav")
    assert audio_frames(root / "consumer.wav") >= frames
    no_residue()
    print("FFmpeg WAV pipe to xWMA passed", flush=True)

    with subprocess.Popen(
        [args.exe, source, "-", "-s"], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        cwd=root, env=env,
    ) as producer:
        consumer = subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-f", "asf", "-i", "pipe:0",
             "-f", "s16le", "pipe:1"],
            stdin=producer.stdout, capture_output=True, timeout=TIMEOUT,
        )
        producer.stdout.close()
        assert producer.wait(timeout=TIMEOUT) == 0, producer.stderr.read()
    assert consumer.returncode == 0 and len(consumer.stdout) >= len(pcm), consumer.stderr
    no_residue()
    print("WMA stdout to FFmpeg passed", flush=True)

    cmd = root / "redirect.cmd"
    cmd.write_text(
        '@echo off\n"%WMA_CLI_TEST_EXE%" -s - - < "audio source.wav" > "redirect.wma"\n',
        encoding="ascii",
    )
    redirected = subprocess.run(
        [env["COMSPEC"], "/d", "/c", cmd.name], cwd=root,
        env=dict(env, WMA_CLI_TEST_EXE=str(args.exe)), capture_output=True,
        timeout=TIMEOUT,
    )
    assert redirected.returncode == 0, redirected.stderr
    probe(root / "redirect.wma", b"wmav2")
    no_residue()
    print("Command Prompt binary redirection passed", flush=True)

    result = success("file.wma", "-", "-v")
    assert result.stdout.startswith(b"RIFF") and result.stdout[8:12] == b"WAVE"
    assert not (root / "-").exists()
    assert b"decoded:" in result.stderr
    for stem in ("file", "consumer"):
        encoded = "file.wma" if stem == "file" else "consumer.xwma"
        streamed = success(encoded, "-").stdout
        assert streamed == (root / f"{stem}.wav").read_bytes()
    print("WMA and xWMA WAV stdout passed", flush=True)

    with subprocess.Popen(
        [args.exe, source, "-", "-s"], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        cwd=root, env=env,
    ) as producer:
        producer.stdout.close()
        assert producer.wait(timeout=TIMEOUT) == 7
        assert b"stdout" in producer.stderr.read()
    no_residue()
    print("closed output pipe passed", flush=True)

    with subprocess.Popen(
        [args.exe, source, "-", "-v"], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        cwd=root, env=env,
    ) as producer:
        producer.stderr.close()
        producer.stderr = None
        payload, _ = producer.communicate(timeout=TIMEOUT)
        assert producer.returncode == 0 and payload.startswith(ASF)
    no_residue()
    print("closed diagnostic pipe passed", flush=True)

    old = root / "existing.wma"
    rejected = [
        (("-", old), seed[:-8], b"truncated"),
        (("-", old), b"", b"truncated"),
        (("-", old, "--raw", "--raw-channels", "-1"), pcm, b"channel"),
        (("-", old, "--raw", "--raw-bitdepth", "-1"), pcm, b"bit depth"),
        (("-", old, "--raw"), pcm + b"x", b"frame"),
        ((source, old, "--no-such-option"), None, b"Unknown option"),
        ((source, old, "-b", "bogus"), None, b"Invalid number"),
        ((source, old, "extra"), None, b"one input"),
        (("-", old, "-c", "wma1"), seed, b"WAV input"),
        ((source, "output.xma"), None, b"--xma2-tool"),
        ((source, old, "--blocksize", "2147483647"), None, b"block size"),
        ((source, old, "--out-samplerate", "-2147483648"), None, b"sample rate"),
        ((source, root / "missing" / "out.wma"), None, b"stage"),
        (("-", "-"), seed[:-8], b"truncated"),
    ]
    for options, data, diagnostic in rejected:
        old.write_bytes(b"keep this")
        result = run(*options, data=data)
        assert 1 <= result.returncode <= 7 and not result.stdout, (options, result)
        assert diagnostic.lower() in result.stderr.lower(), (options, result.stderr)
        assert old.read_bytes() == b"keep this"
        no_residue()
    result = run(source, source)
    assert result.returncode != 0 and source.read_bytes() == seed
    no_residue()
    print(f"{len(rejected) + 1} CLI failure cases passed", flush=True)

    rng = random.Random(502)
    small = bytearray(seed[:44 + 4096 * 4])
    struct.pack_into("<I", small, 4, len(small) - 8)
    struct.pack_into("<I", small, 40, len(small) - 44)
    counts = {"accepted": 0, "rejected": 0}
    for index in range(args.mutations):
        data = bytearray(small)
        if index % 4 == 0:
            del data[rng.randrange(len(data)):]
        else:
            for _ in range(rng.randint(1, 6)):
                offset = rng.randrange(44 if index % 4 == 1 else len(data))
                data[offset] ^= rng.randint(1, 255)
        old.write_bytes(b"keep this")
        result = run("-", old, "-s", data=data)
        assert result.returncode in range(8) and not result.stdout, (index, result)
        if result.returncode:
            assert result.stderr and old.read_bytes() == b"keep this", (index, result)
            counts["rejected"] += 1
        else:
            assert old.read_bytes().startswith(ASF), index
            counts["accepted"] += 1
        no_residue()
    print(f"{args.mutations} deterministic stdin WAV mutations: {counts}", flush=True)
