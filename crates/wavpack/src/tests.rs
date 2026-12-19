use super::*;

fn header_bytes(len: usize, index: u32, total: u32, frames: u32, flags: u32, crc: u32) -> Vec<u8> {
    let mut bytes = b"wvpk".to_vec();
    bytes.extend_from_slice(&(len as u32 - 8).to_le_bytes());
    bytes.extend_from_slice(&0x410u16.to_le_bytes());
    bytes.extend_from_slice(&[0, 0]);
    bytes.extend_from_slice(&total.to_le_bytes());
    bytes.extend_from_slice(&index.to_le_bytes());
    bytes.extend_from_slice(&frames.to_le_bytes());
    bytes.extend_from_slice(&flags.to_le_bytes());
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

fn block(frames: u32, flags: u32, crc: u32, chunks: &[(u8, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, data) in chunks {
        let odd = data.len() % 2;
        body.push(id | if odd == 1 { ID_ODD_SIZE } else { 0 });
        body.push(data.len().div_ceil(2) as u8);
        body.extend_from_slice(data);
        body.extend(std::iter::repeat_n(0, odd));
    }
    let mut bytes = header_bytes(HEADER_LEN + body.len(), 0, frames, frames, flags, crc);
    bytes.extend(body);
    bytes
}

fn crc_of(samples: &[i32]) -> u32 {
    samples.iter().fold(u32::MAX, |crc, &sample| {
        crc.wrapping_mul(3).wrapping_add(sample as u32)
    })
}

const STANDALONE: u32 = FIRST_BLOCK | FINAL_BLOCK;
const RATE_44100: u32 = 9 << RATE_LSB;

#[test]
fn a_header_is_read_with_its_forty_bit_counters() {
    let mut bytes = header_bytes(1000, 7, 100, 50, STANDALONE | RATE_44100, 0xdead_beef);
    bytes[10] = 1;
    bytes[11] = 2;
    let header = Header::parse(&bytes).unwrap();
    assert_eq!(header.block_len, 1000);
    assert_eq!(header.index, (1 << 32) | 7);
    assert_eq!(header.total, Some(100 + (2 << 32) - 2));
    assert_eq!(header.frames, 50);
    assert_eq!(header.crc, 0xdead_beef);
    assert!(header.has_audio() && header.is_first() && header.is_final() && !header.is_dsd());

    bytes[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(Header::parse(&bytes).unwrap().total, None);
}

#[rstest::rstest]
#[case::magic(0, b'x')]
#[case::odd_size(4, 1)]
#[case::a_megabyte(6, 16)]
#[case::old_version(8, 1)]
#[case::new_version(8, 0x11)]
#[case::another_major(9, 5)]
#[case::too_many_frames(22, 3)]
fn what_the_reference_would_not_sync_on_is_not_a_header(#[case] at: usize, #[case] byte: u8) {
    let mut bytes = header_bytes(1000, 0, 100, 50, STANDALONE, 0);
    assert!(Header::parse(&bytes).is_some());
    bytes[at] = byte;
    assert!(Header::parse(&bytes).is_none());
    assert!(Header::parse(&bytes[..31]).is_none());
}

#[test]
fn chunks_carry_odd_and_large_sizes() {
    let mut body = vec![0x21 | ID_ODD_SIZE, 2, 1, 2, 3, 0];
    body.extend([0x22 | ID_LARGE, 1, 1, 0]);
    body.extend(std::iter::repeat_n(9, 514));
    let chunks: Vec<_> = Chunks { rest: &body }.collect::<Result<_, _>>().unwrap();
    assert_eq!(chunks[0], (0x21, &[1u8, 2, 3][..]));
    assert_eq!((chunks[1].0, chunks[1].1.len()), (0x22, 514));
    assert_eq!(chunks.len(), 2);

    assert!(
        Chunks {
            rest: &[0x21, 4, 0, 0]
        }
        .next()
        .unwrap()
        .is_err()
    );
    assert!(
        Chunks {
            rest: &[0x21 | ID_ODD_SIZE, 0]
        }
        .next()
        .unwrap()
        .is_err()
    );
    assert!(Chunks { rest: &[0x21] }.next().is_none());
}

#[test]
fn a_run_of_silence_decodes_and_passes_its_crc() {
    let zeros = [0i32; 4];
    let bytes = block(
        4,
        STANDALONE | RATE_44100 | MONO | 1,
        crc_of(&zeros),
        &[(ID_ENTROPY_VARS, &[0; 6]), (ID_WV_BITSTREAM, &[0x07, 0x00])],
    );
    let header = Header::parse(&bytes).unwrap();
    let decoded = decode(&header, &bytes).unwrap();
    assert_eq!(decoded.samples, zeros);
    assert_eq!(
        (
            decoded.channels,
            decoded.sample_rate,
            decoded.format,
            decoded.intact
        ),
        (1, 44_100, Format::Int { bytes: 2 }, true)
    );
}

#[test]
fn a_block_that_fails_its_crc_is_silence() {
    let chunks: [(u8, &[u8]); 2] = [(ID_ENTROPY_VARS, &[0; 6]), (ID_WV_BITSTREAM, &[0x07, 0x00])];
    let wrong_crc = block(4, STANDALONE | RATE_44100 | MONO | 1, 1, &chunks);
    let decoded = decode(&Header::parse(&wrong_crc).unwrap(), &wrong_crc).unwrap();
    assert_eq!((decoded.samples, decoded.intact), (vec![0; 4], false));
}

#[test]
fn a_stream_that_ends_early_is_silence_on_every_channel() {
    let short = block(
        4000,
        STANDALONE | RATE_44100 | 1,
        0,
        &[
            (ID_ENTROPY_VARS, &[0xff; 12]),
            (ID_WV_BITSTREAM, &[0x55, 0x55]),
        ],
    );
    let decoded = decode(&Header::parse(&short).unwrap(), &short).unwrap();
    assert_eq!(
        (decoded.samples.len(), decoded.channels, decoded.intact),
        (8000, 2, false)
    );
    assert!(decoded.samples.iter().all(|&sample| sample == 0));
}

#[test]
fn false_stereo_is_one_channel_played_on_both() {
    let frames = [0x12u8, 0x34, 0x56];
    let samples: Vec<i32> = frames.iter().map(|&byte| i32::from(byte)).collect();
    let mut payload = vec![3u8, 0];
    payload.extend(frames);
    let bytes = block(
        3,
        STANDALONE | RATE_44100 | DSD | FALSE_STEREO,
        crc_of(&samples),
        &[(ID_DSD_BLOCK, &payload)],
    );
    let decoded = decode(&Header::parse(&bytes).unwrap(), &bytes).unwrap();
    assert_eq!(decoded.samples, [0x12, 0x12, 0x34, 0x34, 0x56, 0x56]);
    assert_eq!(
        (
            decoded.channels,
            decoded.sample_rate,
            decoded.format,
            decoded.intact
        ),
        (2, 2_822_400, Format::Dsd, true)
    );

    let mut damaged = bytes.clone();
    let last_sample = damaged.len() - 2;
    damaged[last_sample] ^= 1;
    let decoded = decode(&Header::parse(&damaged).unwrap(), &damaged).unwrap();
    assert_eq!((decoded.samples, decoded.intact), (vec![0x55; 6], false));
}

#[test]
fn blocks_that_cannot_be_laid_out_are_errors() {
    let no_audio = block(0, STANDALONE | RATE_44100, 0, &[]);
    assert_eq!(
        decode(&Header::parse(&no_audio).unwrap(), &no_audio),
        Err(Error::NoAudio)
    );

    let no_stream = block(
        4,
        STANDALONE | RATE_44100 | MONO,
        0,
        &[(ID_ENTROPY_VARS, &[0; 6])],
    );
    assert!(matches!(
        decode(&Header::parse(&no_stream).unwrap(), &no_stream),
        Err(Error::Unsupported(_))
    ));

    let unknown = block(4, STANDALONE | RATE_44100 | MONO, 0, &[(0x1f, &[0; 2])]);
    assert!(matches!(
        decode(&Header::parse(&unknown).unwrap(), &unknown),
        Err(Error::Malformed(_))
    ));

    let both = block(4, STANDALONE | RATE_44100 | MONO | FALSE_STEREO, 0, &[]);
    assert!(decode(&Header::parse(&both).unwrap(), &both).is_err());

    let header = Header::parse(&no_stream).unwrap();
    assert_eq!(decode(&header, &no_stream[..39]), Err(Error::Truncated));
}
