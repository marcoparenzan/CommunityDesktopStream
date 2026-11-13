# Usage

## 1. Installation

**Running the programs:** nothing to install. Copy `recorder.exe` (on the recording PCs) and `viewer.exe`
(on the monitoring PC) anywhere. Windows 10 1903+ / Windows 11 x64. Only Windows system DLLs are used.

**Building from source** (already done on this PC):

1. Rust (rustup, toolchain `stable-x86_64-pc-windows-gnu`, minimal profile) in `%USERPROFILE%\.cargo` and `%USERPROFILE%\.rustup`.
2. MinGW-w64 (WinLibs GCC, UCRT) unpacked to `D:\Dev\Tools\mingw64` - only used as linker. No Visual Studio needed.
3. The global `PATH` is not modified. Run `.\build.ps1`; the executables land in
   `D:\Dev\BuildArtifacts\CommunityDesktopStream\release\`.

## 2. Prepare the drive

Copy `recorder.exe` to the **root** of the USB stick / SD card, next to a text file named `recorder.key`.
That file marks the drive **and** holds the configuration (`name = value`, `#` comments):

```
stream = 10.221.172.146:7000     # the viewer: HOST:PORT
name   = POSTAZIONE-1            # shown in the viewer, used in file names
mic    = default                 # default | none | index | part of the name
fps    = 15
monitor = 0                      # optional; default = primary monitor
```

Recordings go to `<drive>\Recordings\<name>_<date>_<time>.mp4`. Command line options override the file.

**Starting from the stick:** run `recorder.exe` from the stick (double-click). Because the stick carries the key
file, it records to that stick and streams to `stream` at once, with no clicks. Windows has not run `autorun.inf`
from USB sticks since Windows 7, so "plug in and it starts" needs one launch per insertion (or a one-time
shortcut / scheduled task on the recording PC, see OPENPOINTS). Only one recorder runs per user session.
## 3. Recorder

```
recorder list                      # audio inputs, monitors, drives (and which one has the key)
recorder                           # tray mode, defaults
recorder --mic 2 --stream 192.168.1.10:7000 --name "Room 1"
recorder --out D:\Rec --no-tray --duration 60     # test without tray / USB
```

| Option | Meaning |
|---|---|
| `--mic <default\|none\|index\|name>` | audio input (indexes from `list`) |
| `--stream HOST:PORT` | also stream to the viewer (reconnects automatically) |
| `--name TEXT` | name shown in the viewer and used in the file name (default: computer name) |
| `--monitor N` | which monitor (from `list`; default: primary) |
| `--fps N` | frame rate of the saved video (default 15) |
| `--key-file NAME` | key file marking the drive (default `recorder.key`) |
| `--out DIR` | record to this folder instead of the key drive |
| `--auto` | start recording as soon as the key drive appears |
| `--no-tray`, `--duration S` | no tray: record at once, stop with Ctrl+C or after S seconds |

Hotkeys (global): **Ctrl+Alt+F12** start/stop recording - a green border appears around the primary screen while recording;
**Ctrl+Alt+F11** show/hide the info panel (green, monochrome: state, drive, stream, microphone name, level);
**Ctrl+Alt+F10** switch to the next microphone (also while recording; the info panel pops up for 4 s).
The border and the panel are excluded from screen capture: they are never in the file or the stream.

Tray icon: grey = idle, red = recording. Right-click: status line, **Start/Stop recording**, **Quit**.
Hover shows the file and the stream state. If the key drive is removed the recording stops (the file stays playable:
it is a fragmented MP4). If only the file fails, streaming continues.
Without a key drive, Start streams only (if `--stream` is set), otherwise it refuses.

To start with Windows, put a shortcut with your options in `shell:startup`.

## 4. Viewer

```
viewer                      # port 7000, 4 tiles
viewer --port 7100 --streams 6 --bind 0.0.0.0
```

Each tile: picture, name and sender address, audio level bar (-60..0 dB), "REC to disk" when that machine also
saves locally, "NO SIGNAL" if no picture for 3 s. Extra connections beyond N are refused.
Open the TCP port in the Windows firewall of the viewer PC. There is no authentication: use a trusted network.

