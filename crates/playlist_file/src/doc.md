# playlist_file

Reads `.m3u`, `.m3u8` and `.pls` playlist files into a name and a list of paths, finds a
library file for a path that does not match exactly (`PathIndex`), and writes a playlist
as extended M3U. Pure and GPUI-free: no database, no network; `read` and `write` are the
only file access.

Not here: turning paths into library items and copying into playlists (`pawse/src/doc.md`,
"Playlist import" and "Folder playlists"); which tracks an export takes and the save
dialog (`pawse/src/library_views/doc.md`, "Liked, playlists, All tracks"); finding
playlist files in music folders (`music_indexer/src/doc.md`); the exact path lookup
(`music_library/src/doc.md`, "Playlists and likes").

## Files

- `parse.rs` — `EXTENSIONS`, `is_playlist`, `Playlist`, `read`, `parse`: decoding, the M3U
  and PLS line rules, entry to path.
- `path_index.rs` — `PathIndex`: the fallback match of a path against the library's paths.
- `write.rs` — `Entry`, `render`, `write`: a playlist to extended M3U text and to a file.
- `lib.rs` — re-exports. `tests.rs` — the tests.

## Parsing

- Text: a byte order mark decides the encoding (UTF-8, UTF-16); else valid UTF-8 is UTF-8;
  else a `.m3u8` is lossy UTF-8 and anything else is guessed by `chardetng`. Winamp and AIMP
  write `.m3u` in the system code page, and a Windows-1252 fallback (the CUE rule) would
  turn Cyrillic paths into names that match nothing.
- Lines split on `\n` and on a lone `\r` (classic Mac exports).
- PLS is recognised by its first non-blank line `[playlist]`, not the extension. Entries are
  `FileN=` in `N` order (players write them out of order); titles and lengths are ignored.
- M3U: `#` lines are directives; only `#PLAYLIST:` is read (the name). `#EXTINF` is ignored:
  matching by artist and title would be name parsing, which the owner declined.
- The name is `#PLAYLIST:`, else the file stem.
- An entry with a `scheme://` other than `file` is a stream and is dropped. A bare colon is
  not a scheme (`Re:Zero.flac`). `file:` URIs are percent-decoded; `localhost` and an empty
  host are local, another host is a UNC path, `/C:/` loses its leading slash, and a
  drive in the host's place (`file://C:/…`, written by some players) is the path.
- Separators become the platform's. A relative entry joins the playlist's folder; `.` and
  `..` are resolved lexically (no file system access, a missing file still yields a path).
  On macOS and Linux a `C:\…` entry keeps its drive (as `C:/…`): it matches nothing
  exactly but keeps its components for `PathIndex`.

## Path matching (`PathIndex`)

The caller tries the exact path first; `PathIndex` is the fallback.

- Folded: NFC plus lowercase, so a playlist written on Windows finds a macOS file with
  decomposed letters (`й`) or different case. Only a unique folded match counts.
- Path tail: the library path sharing the most trailing components with the entry, at least
  two (folder and file name), and only if no other path shares as many. This is what finds
  a playlist from another computer or drive. A bare file name never matches: `01.flac`
  exists in every album.
- No extension swapping, no tag lookups.

## Writing

- One format: UTF-8 extended M3U without a byte order mark (a BOM breaks `#EXTM3U`
  detection in some players), CRLF lines, `#PLAYLIST:` and an `#EXTINF:secs,title` per
  entry (`-1` when the length is unknown). Line breaks in the name and titles become
  spaces. The extension is the caller's: `.m3u` with UTF-8 still reads here.
- An entry is relative to the playlist's folder when it can travel with it: the track is
  under that folder, or both lie in one of the given roots (the music folders), `..`
  included. Anything else stays absolute (a playlist on the desktop, another drive),
  since a `../..` climb out of the library breaks as soon as the file moves.
- Relative entries use `/` on every system: Windows accepts it, while on Linux and most
  DAPs `\` is part of a name. Absolute entries keep the platform's form. A relative
  entry that would read as a directive, a drive or a URI (a colon in its first
  component: `D:Ream`, `file:x`), or lose its leading space to trimming, gets `./`. A
  trailing space in a file name is lost to the reader's trimming; not worked around.
- Entries a line cannot hold (a line break in the path, non-UTF-8, not absolute) are
  skipped; `render` and `write` return how many were written.

## Decisions

- Formats: M3U, M3U8 and PLS read; export writes M3U8 only. No XSPF, WPL or foobar
  `.fpl`.
- Unmatched entries are skipped, never added to the library.
- Fallback matching is the folded path and the unique path tail, nothing based on names.
