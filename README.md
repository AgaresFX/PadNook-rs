# PadNook (Rust)

PadNook turns a phone or tablet into a macro pad for the computer: tap a key and the PC runs a shortcut,
opens a program, mutes the microphone, switches an OBS scene or clips the last 30 seconds on Twitch. Keys
can also show live values, like viewers, CPU load or the exposure of the photo open in Lightroom.

This is the Rust edition. It does what the Windows version of [PadNook](https://github.com/AgaresFX/PadNook)
does, with the same profiles and the same app on the phone, and it also runs on macOS and Linux.

[Italiano](#italiano) · [Changelog](CHANGELOG.md)

## Download

From the [latest release](../../releases/latest):

| System | File | How to install |
|---|---|---|
| Windows 10 and 11 | `PadNook-rs-windows.zip` | Unzip it and open `PadNook.exe`, then choose Install |
| macOS 12 or later | `PadNook-rs-mac.zip` | Unzip it and move PadNook to Applications |
| Ubuntu 24.04 or later | `padnook-rs_<version>_amd64.deb` | `sudo apt install ./padnook-rs_*.deb` |

On Windows PadNook installs for the current user only, in `%LOCALAPPDATA%\Programs\PadNook-rs`, with no
administrator rights. It adds a Start menu shortcut and an entry in Settings → Apps to uninstall it. The
installed copy checks GitHub for new versions every 6 hours: when one is out, the icon menu offers
*Update to version…*, which downloads it, checks its SHA-256 and restarts. On macOS and Linux the same
menu item opens the release page.

The phone or tablet needs to be on the same Wi-Fi network as the computer. Open the address shown by
PadNook (or scan the QR code) and add the page to the Home screen.

## Coming from the classic PadNook

On its first start the Rust edition copies keys, settings, images and paired devices from the classic
PadNook, so nothing needs to be set up again. The two keep separate data folders, firewall rules and
autostart entries, so they can stay installed side by side, but only one should run at a time because
they use the same port.

## What it can do

- Keys, hotkeys, text, mouse, media keys, programs, websites, macros, timers, counters and variables
- Volume of the whole PC, of each app and of each device; microphone; brightness; power commands
- OBS Studio, Streamlabs Desktop, Twitch (actions, live values, chat events), Streamlabs alerts,
  Discord voice, Lightroom Classic (commands, sliders, live values)
- Soundboard on the PC speakers or into the microphone through VB-CABLE
- Script plugins and always-on plugin services (`plugins` folder, see `PLUGIN.md` there)
- Online image search for key icons (Iconify, Wikimedia Commons, Openverse)
- An MCP server, so Claude can build and change profiles

What works on each system is listed in [PIATTAFORME.md](PIATTAFORME.md).

## Building

- Windows: `.\build.ps1` (needs rustup with the `stable-x86_64-pc-windows-gnullvm` toolchain and llvm-mingw
  in `%LOCALAPPDATA%`). The exe and `WebView2Loader.dll` end up in `dist`.
- macOS: `bash build-mac.sh`. Linux: `bash build-linux.sh --deps` the first time, then `bash build-linux.sh`.
- A release: `.\release.ps1 -Version 2.0.1 -NotesFile notes.md`. Pushing the tag also builds the macOS
  and Linux packages and attaches them to the release.

## License

MIT, see [LICENSE](LICENSE). Third-party credits are in `assets/credits.txt`.

---

## Italiano

PadNook trasforma un telefono o un tablet in una pulsantiera per il computer: tocchi un tasto e il PC
esegue una scorciatoia, apre un programma, spegne il microfono, cambia scena in OBS o crea una clip su
Twitch. I tasti possono anche mostrare valori dal vivo, come gli spettatori, il carico della CPU o
l'esposizione della foto aperta in Lightroom.

Questa è l'edizione in Rust: fa quello che fa la versione Windows di PadNook, con gli stessi profili e la
stessa app sul telefono, e funziona anche su macOS e Linux.

### Scaricare e installare

Dall'[ultima release](../../releases/latest):

- **Windows 10 e 11:** scarica `PadNook-rs-windows.zip`, estrailo, apri `PadNook.exe` e scegli *Installa*.
  PadNook si installa solo per il tuo utente in `%LOCALAPPDATA%\Programs\PadNook-rs`, senza permessi di
  amministratore, con il collegamento nel menu Start e la voce in Impostazioni → App per disinstallarlo.
  Ogni 6 ore controlla su GitHub se c'è una versione nuova: quando esce, il menu dell'icona mostra
  *Aggiorna alla versione…*, che la scarica, ne controlla lo SHA-256 e riavvia PadNook.
- **macOS 12 o successivo:** scarica `PadNook-rs-mac.zip`, estrailo e sposta PadNook in Applicazioni.
- **Ubuntu 24.04 o successivo:** scarica il `.deb` e installalo con `sudo apt install ./padnook-rs_*.deb`.

Al primo avvio l'edizione Rust copia tasti, impostazioni, immagini e dispositivi associati dal PadNook
classico. Le due versioni hanno cartelle dei dati, regole del firewall e avvio automatico separati, quindi
possono restare installate insieme, ma conviene tenerne aperta una sola perché usano la stessa porta.

Cosa funziona su ogni sistema: [PIATTAFORME.md](PIATTAFORME.md).
