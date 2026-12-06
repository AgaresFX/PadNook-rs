# Changelog

## 2.0.1

- Windows: the install question works again. The buttons are Yes (install), No (run without installing)
  and Cancel; before, Yes closed PadNook without installing.
- Windows: la domanda di installazione funziona. Sì installa, No avvia senza installare, Annulla esce;
  prima Sì chiudeva PadNook senza installarlo.

## 2.0.0

First public release of the Rust edition. On Windows it does what PadNook 1.21 (C#) does, and it also
runs on macOS and Linux.

Prima release pubblica dell'edizione Rust. Su Windows fa quello che fa PadNook 1.21 (C#), e funziona
anche su macOS e Linux.

### Added since the test build 0.1.0

- Twitch: sign-in, markers, clips, title and category, ads, chat, announcements, shoutouts, raids, chat
  modes, polls and predictions; live values; events (follow, sub, cheer, raid, channel points) that can
  flash a key or run an action
- Streamlabs: donation alerts, totals and the same event rules; Streamlabs Desktop through its pipe or
  WebSocket
- Discord: mute, deafen, input and output volume and voice channels through the local RPC
- Lightroom Classic: the PadNook plugin (installed from the editor), develop commands, sliders and live values
- Soundboard: plays on the PC speakers or into the microphone through VB-CABLE, with monitor and
  passthrough; VB-CABLE can be installed from the editor
- Plugins: script actions and live sources, always-on plugin services (JSON over stdin/stdout), `.pdk`
  packages, settings with encrypted secrets, enable/disable, uninstall to the Recycle Bin
- Online image search for key icons: Iconify, Wikimedia Commons and Openverse (photos and GIFs)
- Windows installer: per-user install in `%LOCALAPPDATA%\Programs\PadNook-rs`, Start menu shortcut,
  Settings → Apps entry and `--uninstall`
- Updates from GitHub releases, checked against SHA256SUMS; on macOS and Linux the tray opens the release page
- MCP server for Claude, with a backup before every change and undo
- English translations for every new message

### Compatibility

- Profiles and settings of the classic PadNook are copied on the first start and keep working unchanged.
- The data folder, firewall rule, autostart entry and install folder are separate from the classic PadNook.
