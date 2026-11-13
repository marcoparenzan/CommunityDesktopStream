# Open points

- **Tested here:** `list`, headless recording + streaming to the viewer on the same PC (picture, audio level, MP4 of
  10-40 s, correct colours/orientation seen via the shell thumbnail), tray start/stop/quit driven by window messages,
  key-file detection on a fixed drive. **Not tested:** clicking the real tray icon/menu, a real USB stick or SD card
  (key file + removal while recording), two recorders at once, streaming over a network, long recordings (hours),
  other PCs/GPUs, a machine without a microphone.
- Whether the MP4 plays in every player (checked: Windows shell reads duration and thumbnail; no other player tried).
- Streaming has no authentication or encryption.
- If the screen resolution changes while recording, the video keeps repeating the last frame (the encoder size is fixed).
- Audio can drift slightly against video on very long recordings (audio by samples, video by clock).
- The AAC encoder is mono 96 kbit/s; the stream audio is 16 kHz mono (level meter only, not played).
- The yellow capture border of Windows.Graphics.Capture may be shown depending on the Windows version.
- Hardware-encoder fallback to software is automatic but was only exercised on this PC.

## Added with the USB workflow / hotkeys

- **Tested:** launching `F:\recorder.exe` from the stick: it recorded to `F:\Recordings` and streamed to the viewer by the
  PC's LAN IP, name from the config file; hotkeys are registered (no other program held them); the handlers for
  record toggle, info panel and microphone cycling work (driven with `WM_HOTKEY`); the overlays are excluded from the
  stream; the info panel and border were photographed with `CDS_SHOW_OVERLAYS_IN_CAPTURE=1` (debug switch, shows them in captures).
- **Not tested:** physically pressing the key combinations (the test harness cannot inject keys), a real
  insert/remove cycle, long recordings on the stick, a second PC, switching to a microphone that is unplugged.
- No auto-launch on insertion: Windows ignores `autorun.inf` for USB sticks. Options if needed: a startup shortcut or
  scheduled task on each recording PC that runs `recorder.exe` from the stick when present (needs one-time setup there).
- The viewer address is a plain IP: if the viewer PC gets another DHCP address, the file on the stick must be edited
  (or use a fixed IP / DNS name in `stream`).
- Microphone switching during a recording leaves a tiny gap and the audio timeline continues by sample count.
- Overlays need Windows 10 2004+ for the capture exclusion; on older systems they would be recorded.
