use std::path::{Path, PathBuf};
use std::process::Command;

use rstest::rstest;
use wavpack::{Format, HEADER_LEN, Header};

fn tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pawse_wavpack_{}_{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(self.0 >> 8) / f64::from(1u32 << 24) - 0.5
    }
}

fn signal(frames: usize, channels: usize, rate: f64) -> Vec<f64> {
    let mut noise = Noise(0x1234_5678);
    let mut out = Vec::with_capacity(frames * channels);
    for frame in 0..frames {
        let time = frame as f64 / rate;
        let fade = (time * 0.9).sin().abs();
        let quiet = frame > frames / 3 && frame < frames / 3 + frames / 10;
        for channel in 0..channels {
            let tone = (time * 2.0 * std::f64::consts::PI * (220.0 + 110.0 * channel as f64)).sin();
            let shared = (time * 2.0 * std::f64::consts::PI * 1000.0).sin();
            let value = 0.45 * tone * fade + 0.25 * shared + 0.05 * noise.next();
            out.push(if quiet { 0.0 } else { value });
        }
    }
    out
}

fn raw_pcm(samples: &[f64], kind: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for &sample in samples {
        match kind {
            "8u" => out.push((sample * 127.0 + 128.0) as u8),
            "16s" => out.extend_from_slice(&((sample * 32_000.0) as i16).to_le_bytes()),
            "24s" => out.extend_from_slice(&((sample * 8_000_000.0) as i32).to_le_bytes()[..3]),
            "32s" => out.extend_from_slice(&((sample * 2_000_000_000.0) as i32).to_le_bytes()),
            "32f" => out.extend_from_slice(&((sample * 1.7) as f32).to_le_bytes()),
            other => panic!("unknown sample kind {other}"),
        }
    }
    out
}

fn dsf(channels: usize, frames: usize, dsd_rate: u32) -> Vec<u8> {
    const BLOCK: usize = 4096;
    let blocks = frames.div_ceil(BLOCK);
    let audio = signal(frames * 8, channels, f64::from(dsd_rate));
    let mut planes = vec![vec![0u8; blocks * BLOCK]; channels];
    for (channel, plane) in planes.iter_mut().enumerate() {
        let (mut first, mut second, mut out) = (0.0f64, 0.0f64, 0.0f64);
        for bit in 0..frames * 8 {
            first += audio[bit * channels + channel] * 0.6 - out;
            second += first - out;
            out = if second >= 0.0 { 1.0 } else { -1.0 };
            if out > 0.0 {
                plane[bit / 8] |= 1 << (bit % 8);
            }
        }
    }
    let data = (blocks * BLOCK * channels) as u64;
    let mut file = b"DSD ".to_vec();
    file.extend_from_slice(&28u64.to_le_bytes());
    file.extend_from_slice(&(28 + 52 + 12 + data).to_le_bytes());
    file.extend_from_slice(&0u64.to_le_bytes());
    file.extend_from_slice(b"fmt ");
    file.extend_from_slice(&52u64.to_le_bytes());
    file.extend_from_slice(&1u32.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&(if channels == 1 { 1u32 } else { 2 }).to_le_bytes());
    file.extend_from_slice(&(channels as u32).to_le_bytes());
    file.extend_from_slice(&dsd_rate.to_le_bytes());
    file.extend_from_slice(&1u32.to_le_bytes());
    file.extend_from_slice(&((frames * 8) as u64).to_le_bytes());
    file.extend_from_slice(&(BLOCK as u32).to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&(12 + data).to_le_bytes());
    for block in 0..blocks {
        for plane in &planes {
            file.extend_from_slice(&plane[block * BLOCK..(block + 1) * BLOCK]);
        }
    }
    file
}

struct Decoded {
    bytes: Vec<u8>,
    channels: usize,
    sample_rate: u32,
    format: Format,
}

fn decode_file(file: &[u8]) -> Decoded {
    let mut at = 0;
    let mut bytes = Vec::new();
    let mut set: Vec<wavpack::Block> = Vec::new();
    let mut shape = None;
    while let Some(header) = file.get(at..at + HEADER_LEN).and_then(Header::parse) {
        let block = &file[at..at + header.block_len];
        at += header.block_len;
        if !header.has_audio() {
            continue;
        }
        let decoded = wavpack::decode(&header, block).unwrap();
        assert!(decoded.intact, "a block failed its checksum");
        set.push(decoded);
        if !header.is_final() {
            continue;
        }
        let channels: usize = set.iter().map(|member| usize::from(member.channels)).sum();
        let first = &set[0];
        shape.get_or_insert((channels, first.sample_rate, first.format));
        for frame in 0..header.frames as usize {
            for member in &set {
                let width = usize::from(member.channels);
                for &sample in &member.samples[frame * width..(frame + 1) * width] {
                    match member.format {
                        Format::Dsd => bytes.push(sample as u8),
                        Format::Int { bytes: 1 } => bytes.push((sample + 128) as u8),
                        Format::Int { bytes: width } => {
                            bytes.extend_from_slice(&sample.to_le_bytes()[..usize::from(width)]);
                        }
                        Format::Float { .. } => bytes.extend_from_slice(&sample.to_le_bytes()),
                    }
                }
            }
        }
        set.clear();
    }
    let (channels, sample_rate, format) = shape.expect("no audio block");
    Decoded {
        bytes,
        channels,
        sample_rate,
        format,
    }
}

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn reference(wv: &Path, raw: &Path) -> Vec<u8> {
    run(Command::new("wvunpack")
        .args(["-q", "-y", "-i", "--raw"])
        .arg(wv)
        .arg("-o")
        .arg(raw));
    std::fs::read(raw).unwrap()
}

#[rstest]
#[case::fast("16s", 2, 44_100, &["-f"])]
#[case::default("16s", 2, 44_100, &[])]
#[case::high("16s", 2, 44_100, &["-h"])]
#[case::very_high("16s", 2, 44_100, &["-hh"])]
#[case::extra("16s", 2, 44_100, &["-x3"])]
#[case::custom_filters("16s", 2, 44_100, &["-hh", "-x4"])]
#[case::left_right("16s", 2, 44_100, &["-j0"])]
#[case::mid_side("16s", 2, 44_100, &["-j1", "-x2"])]
#[case::small_blocks("16s", 2, 44_100, &["--blocksize=128"])]
#[case::mono("16s", 1, 44_100, &["-h"])]
#[case::eight_bit("8u", 2, 22_050, &[])]
#[case::twenty_four_bit("24s", 2, 96_000, &["-h"])]
#[case::thirty_two_bit("32s", 2, 48_000, &[])]
#[case::thirty_two_bit_high("32s", 1, 48_000, &["-hh", "-x2"])]
#[case::optimized_int32("32s", 2, 44_100, &["--optimize-int32"])]
#[case::optimized_int32_high("32s", 1, 48_000, &["--optimize-int32", "-h", "-x2"])]
#[case::float("32f", 2, 48_000, &[])]
#[case::float_high("32f", 1, 44_100, &["-h", "-x3"])]
#[case::odd_rate("16s", 2, 37_800, &[])]
#[case::surround("16s", 6, 48_000, &[])]
#[case::surround_24("24s", 5, 48_000, &["-h"])]
#[case::hybrid_bits("16s", 2, 44_100, &["-b3"])]
#[case::hybrid_kbps("16s", 2, 44_100, &["-b256", "-h"])]
#[case::hybrid_shaped("16s", 2, 44_100, &["-b4", "-s0.5", "-x2"])]
#[case::hybrid_mono("16s", 1, 44_100, &["-b2.5"])]
#[case::hybrid_24("24s", 2, 96_000, &["-b6", "-hh"])]
#[case::hybrid_32("32s", 2, 48_000, &["-b8"])]
#[case::hybrid_float("32f", 2, 48_000, &["-b6"])]
#[case::hybrid_surround("16s", 6, 48_000, &["-b3"])]
#[case::hybrid_with_correction("16s", 2, 44_100, &["-b3", "-c"])]
#[cfg_attr(miri, ignore)]
fn pcm_decodes_like_wvunpack(
    #[case] kind: &str,
    #[case] channels: usize,
    #[case] rate: u32,
    #[case] options: &[&str],
) {
    if !tool("wavpack") || !tool("wvunpack") {
        eprintln!("wavpack / wvunpack are not on PATH, skipped");
        return;
    }
    let name = format!(
        "{kind}_{channels}_{rate}_{}",
        options.concat().replace(['-', '.', '='], "_")
    );
    let scratch = Scratch::new(&name);
    let frames = rate as usize * 3 / 2;
    let pcm = raw_pcm(&signal(frames, channels, f64::from(rate)), kind);
    std::fs::write(scratch.file("in.raw"), &pcm).unwrap();
    let wv = scratch.file("out.wv");
    run(Command::new("wavpack")
        .args(["-q", "-y"])
        .arg(format!("--raw-pcm={rate},{kind},{channels},le"))
        .args(options)
        .arg(scratch.file("in.raw"))
        .arg("-o")
        .arg(&wv));

    let ours = decode_file(&std::fs::read(&wv).unwrap());
    let theirs = reference(&wv, &scratch.file("ref.raw"));
    assert_eq!(ours.channels, channels);
    assert_eq!(ours.sample_rate, rate);
    assert_eq!(
        matches!(ours.format, Format::Float { unity_exp: 127 }),
        kind == "32f"
    );
    assert!(!theirs.is_empty());
    assert_eq!(ours.bytes.len(), theirs.len());
    assert!(ours.bytes == theirs, "decoded audio differs from wvunpack");
    if !options.iter().any(|option| option.starts_with("-b")) {
        assert!(
            ours.bytes == pcm,
            "a lossless file did not give its source back"
        );
    }
}

#[rstest]
#[case::fast_stereo(2, 2_822_400, 40_000, &[])]
#[case::high_stereo(2, 2_822_400, 40_000, &["-h"])]
#[case::fast_mono(1, 2_822_400, 40_000, &[])]
#[case::high_mono(1, 2_822_400, 40_000, &["-h"])]
#[case::high_dsd256(2, 11_289_600, 50_000, &["-h"])]
#[case::fast_dsd128(2, 5_644_800, 50_000, &[])]
#[case::short_high(2, 2_822_400, 300, &["-h"])]
#[case::short_stored(2, 2_822_400, 300, &[])]
#[cfg_attr(miri, ignore)]
fn dsd_decodes_like_wvunpack(
    #[case] channels: usize,
    #[case] dsd_rate: u32,
    #[case] frames: usize,
    #[case] options: &[&str],
) {
    if !tool("wavpack") || !tool("wvunpack") {
        eprintln!("wavpack / wvunpack are not on PATH, skipped");
        return;
    }
    let scratch = Scratch::new(&format!(
        "dsd_{channels}_{dsd_rate}_{frames}_{}",
        options.len()
    ));
    std::fs::write(scratch.file("in.dsf"), dsf(channels, frames, dsd_rate)).unwrap();
    let wv = scratch.file("out.wv");
    run(Command::new("wavpack")
        .args(["-q", "-y"])
        .args(options)
        .arg(scratch.file("in.dsf"))
        .arg("-o")
        .arg(&wv));

    let ours = decode_file(&std::fs::read(&wv).unwrap());
    let theirs = reference(&wv, &scratch.file("ref.raw"));
    assert_eq!(ours.channels, channels);
    assert_eq!(ours.sample_rate, dsd_rate);
    assert_eq!(ours.format, Format::Dsd);
    assert_eq!(theirs.len(), frames * channels);
    assert!(ours.bytes == theirs, "decoded DSD differs from wvunpack");
}
