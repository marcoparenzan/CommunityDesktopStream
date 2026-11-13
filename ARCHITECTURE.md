# Architecture

Cargo workspace with three crates:

- `proto` - the wire protocol: `[kind u8][len u32 LE][payload]`; `Hello` (magic `CDS1`, saving flag, name),
  `Video` (a JPEG), `Audio` (PCM s16le mono 16 kHz). Payload limit 4 MiB.
- `recorder` - Windows only, `windows` crate (no other native deps), JPEG via `jpeg-encoder` (pure Rust).
- `viewer` - Win32 window + GDI, JPEG via `jpeg-decoder` (pure Rust).

Static CRT (`.cargo/config.toml`), LTO, stripped: about 0.8 MB each, importing only system DLLs.

## Recorder

```
Windows.Graphics.Capture --BGRA--> video thread --NV12--> Media Foundation sink writer --> fMP4 on USB
 (monitor, with cursor)                 |--(every 250 ms, ~640 px, JPEG q50)--> net thread --> TCP
WASAPI shared mode (48k/16bit/mono) --> audio thread --PCM--> sink writer (AAC)
                                            '--(/3 -> 16 kHz)--> net thread
```

- Capture: Windows.Graphics.Capture, because DXGI Desktop Duplication returned `DXGI_ERROR_UNSUPPORTED` on the
  hybrid Intel+NVIDIA laptop used for development. Frames arrive only when the screen changes; the video thread
  emits a frame at a fixed rate (repeating the last one) so MP4 timing stays regular.
- Encoding: BGRA to NV12 on the CPU, then the Media Foundation H.264 encoder (hardware if available, else
  software) and AAC encoder through the sink writer. Container: fragmented MP4, so a pulled stick loses seconds,
  not the whole file. Audio timestamps come from the sample count, video from the clock.
- Network: its own thread with a bounded queue. If the link is down or slow, messages are dropped; capture
  and file writing are never blocked. It reconnects every few seconds.
- Drive: `usb.rs` checks removable and fixed drives (skipping A:, B:, optical, network) for the key file every second
  from the tray timer.
- Tray: hidden window + `Shell_NotifyIconW`, icons drawn in code, context menu, balloon notifications,
  re-adds the icon if Explorer restarts.

## Viewer

One listener thread; one reader thread per connection, bound to a free tile. Readers decode the JPEG and update
the tile (shared `Mutex`); a 100 ms timer repaints everything double-buffered. Level = peak of each audio chunk
with a linear decay, drawn on a dB scale.
