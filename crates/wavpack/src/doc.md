# wavpack

Decodes one WavPack block at a time: the 32-byte header, the block's chunks and its audio
— lossless and hybrid PCM (8 to 32-bit integers, 32-bit float) and DSD in its three modes.
A port of the reference decoder (`LICENSE-WAVPACK` next to `Cargo.toml` names the files and
keeps its notice); stream versions 0x402–0x410, the range the reference accepts, including
the extension-stream form its 5.7 added.

Not here: walking a file from block to block, channel sets, seeking, tags
(`audio_decoder/src/doc.md`, section WavPack); DSD to PCM (`dsd`); encoding; `.wvc`
correction streams; the pre-4.0 format.

## Files

- `lib.rs` — `Header`, `decode`, `Block`, `Format`, `Error`; the chunk walk and the order of
  the decoding stages.
- `bits.rs` — the bit reader: least significant bit first, ones past the end.
- `words.rs` — the entropy decoder (three adaptive medians a channel, runs of zeros, the
  hybrid error limit) and the `exp2s` / `log2` fixed-point pair.
- `decorr.rs` — decorrelation passes and their terms, weights and history from the block.
- `fixup.rs` — what turns the decoded integers into the stored samples: float, the 32-bit
  extensions, the left shift, the hybrid clamp.
- `dsd.rs` — DSD blocks: stored, "fast" (bytes through a range coder with a table per
  context), "high" (bits through an adaptive range coder driven by a predictor).
- `tables.rs` — the reference's `log2` / `exp2` tables, generated from its source.
- `tests.rs` — hand-built blocks; `tests/reference.rs` — files made by the `wavpack` tool
  compared byte for byte with `wvunpack`.

## Contract

- `Header::parse` accepts exactly what the reference's resync accepts (`wvpk`, even size
  under 1 MB, version, fewer than 196608 frames), so a caller can scan for it in junk.
  `index` and `total` are the 40-bit forms; `total` is `None` for all ones in the low 32.
- `decode` takes the whole block, header included, and returns the block's own channels
  interleaved: one for a mono block, two otherwise (a false-stereo block is decoded once and
  repeated). More channels are several blocks; putting them together is the caller's.
- `samples` are `i32`: integers at their stored width (a 20-bit stream already shifted up
  to 24), a float's bits, or for DSD a byte of eight samples, first sample in the top bit.
- Floats come as stored. `Format::Float::unity_exp` is the exponent of full scale: 127
  (`FLOAT_UNITY_EXP`), or what the file says — Adobe's 32-bit floats run to ±32768 and say
  142. Scaling to ±1.0 is the caller's; here the bytes stay what `wvunpack --raw` writes.
- A block with rate index 15 and no rate chunk is 44100 Hz, as in the reference.
- `sample_rate` of a DSD block is the 1-bit rate: the header's rate, shifted by the rate
  shift in the DSD chunk, times 8.
- `intact == false` is a block that could be laid out but not trusted: the stream ran dry,
  a checksum failed (the block's, or the one over the float / 32-bit extension stream), or
  a DSD chunk does not decode (unknown mode, bad table, wrong length). Its samples are
  silence — zero, or 0x55 for DSD, where a zero byte is full-scale negative: what comes out
  of a broken lossless stream is full-scale noise. The reference mutes these too since 5.7.
- `Err` is a block with no shape to return: no audio, cut short, a PCM chunk of the wrong
  shape, a required chunk the decoder does not know (optional ones, bit 0x20, are skipped),
  no audio stream, a DSD rate that does not fit.

## Invariants

- All arithmetic on samples, weights and medians wraps: the reference is C on `int32_t`
  and the streams rely on it. A plain `+` on decoded data is a panic in a debug build on a
  damaged file.
- The stages run in the reference's order, and the checksum is taken in the middle: words
  → decorrelation passes (last stored first) → joint stereo → **checksum** → float or
  32-bit extension → shift → hybrid clamp → false stereo. Moving a stage across the
  checksum makes every block fail it.
- Each block starts from its own chunks: medians, weights and history are stored per block,
  nothing carries over. That is what lets the caller seek to any block.
- The bit reader gives ones past the end of its data and remembers that it did
  (`overrun`), which ends every unary read. It counts consumed padding, not loaded: it
  reads ahead by up to eight bytes.
- A hybrid block is decoded as its lossy half: the shaping chunk and a correction stream
  are skipped, and the header checksum is the lossy data's.
- `words::next` is one function for lossless and hybrid; with no error limit it reads the
  exact code, so lossless pays one branch for it.
- The DSD "high" predictor is recomputed after the per-byte trim of its factor as well as
  after every bit; without the first, every byte after the first decodes wrong.
- The header's magnitude limit is not applied. The reference mutes a block whose samples
  pass it, and with it valid lossy blocks of a `-c` file played without its correction
  file (their header's magnitude can be far below the lossy samples). A block that passes
  its checksum is what the encoder wrote.
- The extension stream is chunk 0x0c or, from `--optimize-int32`, 0x2c: the same after the
  checksum, plus a 5-bit width limit in front (two 5-bit fields for float) that shortens
  what a sample reads. Skipping 0x2c as an unknown optional chunk decodes with the low bits
  zero and still passes the block checksum.
- `words::next` keeps its range inside 31 bits like the reference's hybrid reader; the
  reference's lossless reader does not, which shows only in a crafted block.

## Tests

`tests/reference.rs` needs `wavpack` and `wvunpack` on `PATH` and passes without them
(it says so on stderr): it encodes generated PCM and DSD in each mode and compares our
bytes with `wvunpack --raw`, and for lossless modes with the source. It runs the tools,
so it is `#[cfg_attr(miri, ignore)]`.
