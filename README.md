# CommunityDesktopStream

Two small Windows programs, each a single `.exe` (Rust, no DLLs to ship):

- **recorder.exe** - records the desktop and a microphone. It saves an MP4 (H.264 + AAC) on a USB stick / SD card
  recognised by a key file, and at the same time streams the desktop and the audio to a TCP endpoint.
  It lives in the notification area (tray): right-click the icon to start/stop.
- **viewer.exe** - listens on a TCP port and shows up to N streams (default 4) in a grid, with a
  low-quality picture and an audio level bar for each. Meant to check that every machine is recording.

See [USAGE.md](USAGE.md) to install and run, [ARCHITECTURE.md](ARCHITECTURE.md) for how it works,
[ROADMAP.md](ROADMAP.md) and [OPENPOINTS.md](OPENPOINTS.md) for what is next / unresolved.

Licence: MIT, Copyright (c) 2026 Marco Parenzan.
