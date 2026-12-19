# audio_decoder

Turns a file or a network stream into `AudioBatch`es for the engine. `Decoder` picks a
backend by extension: Monkey's Audio (`ape-decoder`), DSF/DFF (the `dsd` crate, decimated
to PCM), WavPack (the `wavpack` crate, PCM and DSD) or Symphonia for everything else. It also
gives `audio_embedding` frame-exact and byte-placed access into FLAC, WAV and ALAC files.

Not here: the `AudioSource` trait and batch types (`audio_common`), DSD parsing and
decimation (`dsd`, no doc), decoding a WavPack block (`wavpack/src/doc.md`), what the engine does with batches (`audio_engine/src/doc.md`),
the network readers behind `MediaStream` (`media_stream/src/doc.md`).

## Files

- `decoder.rs` — lib root: `Decoder`, `Codec`, `MediaStream`, `can_stream`, the APE, DSD and
  Symphonia backends, planar → interleaved mapping, all tests.
- `wavpack.rs` — the WavPack backend: block reader over `Read + Seek`, channel sets, seek.
- `splice.rs` — byte-level FLAC access behind `seek_near`: `Splicer`, the shared-stream
  `Handle`, the spliced virtual stream.

## Rules

- `open_stream` decodes from a `MediaStream` (`Read + Seek`) and refuses what `can_stream`
  rejects (ape, dsf, dff): those backends read a `File`, so the app downloads them whole.
  `wv` goes to the WavPack backend in `open` and `open_stream` alike; Symphonia has no
  WavPack and its probe fails on such a file with an unrelated ID3 error.
- `Decoder::codec` names the codec (APE, WavPack and DSD by backend). `cast` uses it to decide
  what a receiver can play as is: an `.m4a` may be AAC or ALAC. WavPack that carries DSD is
  `Codec::Dsd`, so `cast` sends it as 24-bit PCM like DSF.
- ALAC's bit depth is read from its magic cookie (`alac_bit_depth`): Symphonia's MP4 reader
  leaves `bits_per_sample` empty and its CAF reader puts the container's 0 there. The 16-bit
  fallback would label 24-bit files as 16 and make `cast` send them as 16-bit PCM.
- A packet that fails to decode is skipped. A batch may be empty (Vorbis yields an empty
  first packet): end of stream is `Ok(None)` only.
- The codec registry is our own (`CODECS`), not `symphonia::default::get_codecs()`: Symphonia
  has no Opus decoder, so `symphonia-adapter-libopus` is registered next to the defaults. Do
  not "simplify" back — Opus would stop playing and no other codec's test would notice. The
  adapter builds libopus from source through `cmake` (`opusic-sys`, statically linked), so
  every platform that compiles the app needs `cmake` on `PATH`.
- `replay_gain` (an `AudioSource` method, default `None`) is the track gain from the file's
  tags, read once on open from every metadata revision Symphonia has by then (an ID3v2 tag
  before the stream, then the container's own): `REPLAYGAIN_TRACK_GAIN` / `_PEAK` through
  Symphonia's standard keys (Vorbis comment, ID3v2 `TXXX`, APEv2, iTunes freeform), else
  the raw key; Opus `R128_TRACK_GAIN` (Q7.8 dB relative to −23 LUFS, on top of the header
  gain the decoder already applies) is shifted by +5 dB to the ReplayGain scale and has no
  peak. A later revision overrides an earlier one. APE, DSD and WavPack backends report none
  (WavPack keeps it in an APEv2 tag at the end of the file). Album gain is not read. `open_stream` reads it from the stream's head the same way.
- `seek` takes a fraction of a known duration. It is `SeekMode::Coarse` (FLAC lands up to a
  frame early), clamps the target to the track's `start_ts` (a file whose timeline starts
  late rejects a seek to 0 otherwise), resets the decoder (not for Opus) and returns where
  it landed.

## Frame-exact access

`exact_frames` / `seek_frame` (`AudioSource` defaults: none) are for `audio_embedding`, which
decodes only some windows. Offered only for FLAC, PCM (WAV/AIFF) and ALAC whose time base is
`1/rate`, whose track starts at 0 and whose **first packet** has timestamp 0 — that packet is
read on open and kept in `pending`, so playback still decodes it first. The last check
matters: Symphonia reports `start_ts` 0 for every FLAC, but a FLAC cut with
`ffmpeg -ss … -c copy` keeps its frame numbers and the STREAMINFO length of the whole file.

- `seek_frame` is an accurate seek to a timestamp and returns the frame it landed on; the
  caller skips the rest and checks it, since FLAC's search can overshoot.
- `exact_frames` is the container's frame count (STREAMINFO, WAV data size, MP4 sample
  table).
- Symphonia's MP4 reader cannot seek after reading to the end of the file ("no atom pending
  read"); use a fresh `Decoder`.

## `seek_near` (FLAC by bytes)

`seek_near(fraction, span)` (default `None`) lands on the first FLAC frame at or after
`fraction` of the audio bytes and returns that frame's number. `audio_embedding` places a
whole FLAC's windows this way: Symphonia's FLAC seek is a binary search over bytes — hundreds
of requests a track over the network; this is one.

- Only when `exact_frames` is set, the codec is FLAC and STREAMINFO is in `extra_data`
  (`Splicer::new`); everything else answers `None` and keeps `seek_frame`.
- Splicing: a fresh Symphonia reader is opened on a virtual stream — `fLaC`, the STREAMINFO
  block flagged last, then the file's bytes from the chosen offset. The reader skips the
  partial frame there (its CRC fails); the first packet it returns is the next real frame,
  numbered from the stream start, so its `pts` is the exact frame. It is kept in `pending`;
  what follows is bit-identical to an exact seek to that frame.
- `splice::audio_start` walks the metadata block headers (seeking over bodies, so a picture
  is not read), after an ID3v2 tag if one precedes `fLaC`. The offset stays at least `slack`
  before the end so a whole frame follows it: twice STREAMINFO's maximum frame size, 64 KB
  when unknown.
- `MediaStream::will_need(start, len)` (default no-op) tells a network stream what is about
  to be read — `span` frames at the average bytes per frame, ×1.25 for louder stretches,
  plus `slack` — so a ranged reader fetches it in one request.
- A file is reopened per splice (`Origin::File`). A stream given to `open_stream` is shared
  behind a mutex (`Origin::Shared`); Symphonia and every splice read through their own
  `Handle` with its own position.
- After a splice the reader sees only the bytes after the offset, so `seek` and `seek_frame`
  first reopen at the audio start (`unsplice`); the windows path's fallback seek to frame 0
  must see the whole file.

## WavPack

The `wavpack` crate decodes one block; this file walks the file from block to block. A DSD
album track is hundreds of MB and a network stream has not arrived yet, so nothing here
holds more than one channel set.

- A block starts where `wavpack::Header::parse` accepts 32 bytes (the reference decoder's
  resync check). Anything else is skipped up to 1 MB: a tag in front, junk between blocks. Blocks
  without audio (RIFF header, MD5) are skipped by their size and do not count towards that
  limit, nor do a set's later blocks when a scan looks for a set start: one set can be several
  MB.
- Once the frame count from the first header is reached the stream ends without another read:
  the APEv2 tag behind the audio may hold a cover of several MB and a network stream would
  fetch it.
- More than two channels come as a set of mono and stereo blocks for the same frames, first
  flag to final flag; they are interleaved in file order. A set whose blocks disagree on
  frames or index is dropped, and so is an open set when another "first" block arrives (its
  final block is missing; the new one must not be lost with it). After a seek, blocks before
  the first "first" flag are skipped.
- A block that fails its checksum comes back from the crate as silence (`intact == false`)
  and keeps the timeline. A block the crate returns an error for, or a set in another format
  than the first one, is skipped; 16 in a row is an error, so an unsupported stream fails instead of playing
  nothing to its end. The first set is decoded on open for the same reason and gives the
  format: rate (a non-standard one is inside the block), channels, width, float, DSD.
- Samples: 8-bit becomes S16 and is reported as 16-bit, 16/24/32-bit keep their width (a
  20-bit stream arrives already scaled to 24), float is F32 scaled to ±1.0 by the full
  scale the file states (`unity_exp`; Adobe's floats run to ±32768). A hybrid file plays
  its lossy `.wv`; the `.wvc` correction file is never opened.
- DSD blocks decode to bytes, eight samples each, most significant bit first, and go through
  `dsd::DsdConverter` — the same filter and rate as DSF/DFF (`dsd_rate` set, 352.8 kHz F32
  reported as 24-bit). The crate reports the 1-bit rate; frames, indices and the total count
  bytes, an eighth of it.
- Without a frame count in the header (`total == None`) there is no duration and only a seek
  to the start. The count is taken only from a block whose index is 0.
- `seek` finds the set that holds the target frame: a first guess by the fraction of bytes,
  then steps by the bytes per frame near the last find, aimed 1.5 sets early because the scan
  returns the first header after the guess; once the target is at most four blocks ahead it
  walks header to header. Every guess is a jump in a network stream, which is why it does not
  bisect. Bytes per frame: for mono and stereo the found block's own; with more channels a set
  is several blocks and its first one says nothing about the rest (a quiet front pair is tiny),
  so it is the distance between the last two finds, and the average between the bounds until
  there are two. A guess past the audio (inside the tag) steps back 256 KB, then four times
  more each time.
- PCM lands on the exact frame: the block is decoded and its frames before the target are
  dropped. DSD lands on the block start (62 ms at DSD64) and resets the converter, whose
  filter needs the history anyway.
- After a read or seek error the stream position is unknown (`LOST`) and the next `seek_to`
  really seeks: a stream read fails on purpose when a newer seek is queued. A seek that fails
  goes back to where it was reading and leaves the decoded rest alone, so `next_buffer` plays
  on: the engine and `cast` keep polling after a failed seek. If it cannot go back, reads are
  errors until a seek succeeds.
- A decoded set leaves in batches of 4096 frames, like the APE backend: blocks can be half a
  second long.
- The DSD "high" mode is one range-coder step per bit, both channels in one coder, on the
  decoding thread. It cannot be split inside a block.

## Opus

- Always 48 kHz F32, mono or stereo only: the adapter rejects 5.1/7.1 at decoder creation
  ("unsupported number of channels").
- The adapter trims the encoder pre-skip once, on the first packet it decodes, and `reset`
  does not re-arm it — so a seek builds a fresh decoder instead of resetting.
- Opus needs history: a seek lands `OPUS_PREROLL_MS` before the target, decodes and drops
  packets up to it (`discard_before`) and keeps the first packet to play in `pending`. 320
  ms, not the 80 ms spec minimum — a dense high-bitrate file was still off at 80.
- The OpusHead output gain (Q7.8 dB) is mandatory for players and libopus does not apply it,
  so `opus_output_gain` scales the decoded samples. R128 tags are only reported
  (`replay_gain`), never applied here.
- The position `seek` returns is the first packet that will be played, in the stream's own
  timeline (container `start_ts` and pre-skip included), clamped at 0.

## Tests

Fixtures come from `make generate`; the Opus ones need an ffmpeg with `libopus`, and
`late_start_opus.opus` has a late timeline and a sweep plus noise so a cold decoder state is
audible. Every test that decodes Opus is `#[cfg_attr(miri, ignore)]`: libopus is C and miri
aborts the whole binary on it.

`long_44_stereo.wv` is the FLAC fixture's signal from ffmpeg's WavPack encoder, so both must
decode to the same samples; the tests that read it are `#[cfg_attr(miri, ignore)]` only for
their length. ffmpeg cannot encode DSD, so the DSD tests build stored-mode blocks themselves.

## Decisions

Owner's calls; ask before changing.

- WavPack: no `.wvc` correction files, the lossy part is what plays.
