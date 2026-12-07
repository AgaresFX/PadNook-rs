# PadNook (Rust)

PadNook trasforma un telefono o un tablet in una pulsantiera per il computer: tocchi un tasto e il PC
esegue una scorciatoia, apre un programma, spegne il microfono, cambia scena in OBS o crea una clip su
Twitch. I tasti possono anche mostrare valori dal vivo, come gli spettatori, il carico della CPU o
l'esposizione della foto aperta in Lightroom.

Questa è l'edizione in Rust. Fa quello che fa la versione Windows di [PadNook](https://github.com/AgaresFX/PadNook),
con gli stessi profili e la stessa app sul telefono, e funziona anche su macOS e Linux.

[English](#english) · [Novità](CHANGELOG.md)

## Scaricare e installare

Dall'[ultima release](../../releases/latest):

| Sistema | File | Come si installa |
|---|---|---|
| Windows 10 e 11 | `PadNook-Setup.exe` | Aprilo e premi Installa. PadNook va in `%LOCALAPPDATA%\Programs\PadNook-rs` e si aggiorna da solo |
| macOS 12 o successivo | `PadNook-rs-mac.zip` | Estrai lo zip e sposta PadNook in Applicazioni |
| Ubuntu 24.04 o successivo | `padnook-rs_<versione>_amd64.deb` | `sudo apt install ./padnook-rs_*.deb` |

Su Windows PadNook si installa solo per il tuo utente, in `%LOCALAPPDATA%\Programs\PadNook-rs`, senza
permessi di amministratore. Crea il collegamento nel menu Start e la voce in Impostazioni → App per
disinstallarlo, e si avvia con Windows.

La copia installata controlla su GitHub ogni 6 ore se c'è una versione nuova. Quando esce, il menu
dell'icona mostra *Aggiorna alla versione…*: PadNook la scarica, ne controlla lo SHA-256 e si riavvia.
Su macOS e Linux la stessa voce apre la pagina della release.

Il telefono o il tablet deve essere sulla stessa rete Wi-Fi del computer. Apri l'indirizzo mostrato da
PadNook (o inquadra il QR code) e aggiungi la pagina alla schermata Home.

## Se usi già il PadNook classico

Al primo avvio l'edizione Rust copia tasti, impostazioni, immagini e dispositivi associati dal PadNook
classico, quindi non devi rifare niente. Le due versioni hanno cartelle dei dati, regole del firewall e
avvio automatico separati e possono restare installate insieme, ma conviene tenerne aperta una sola
perché usano la stessa porta.

## Cosa fa

- Tasti, combinazioni, testo, mouse, tasti multimediali, programmi, siti, macro, timer, contatori e variabili
- Volume del PC, delle singole app e dei dispositivi; microfono; luminosità; spegnimento e sospensione
- OBS Studio, Streamlabs Desktop, Twitch (azioni, valori dal vivo, eventi della chat), avvisi di Streamlabs,
  voce di Discord, Lightroom Classic (comandi, slider, valori dal vivo)
- Soundboard sulle casse del PC o nel microfono tramite VB-CABLE
- Plugin a script e plugin sempre accesi (cartella `plugins`, guida in `PLUGIN.md`)
- Ricerca online delle immagini per i tasti (Iconify, Wikimedia Commons, Openverse)
- Server MCP, per creare e modificare i profili con Claude

Cosa funziona su ogni sistema: [PIATTAFORME.md](PIATTAFORME.md).

## Compilare

- Windows: `.\build.ps1` (servono rustup con la toolchain `stable-x86_64-pc-windows-gnullvm` e llvm-mingw
  in `%LOCALAPPDATA%`). L'exe e `WebView2Loader.dll` finiscono in `dist`.
- macOS: `bash build-mac.sh`. Linux: `bash build-linux.sh --deps` la prima volta, poi `bash build-linux.sh`.
- Una release: `.\release.ps1 -Version 2.0.2 -NotesFile note.md`. Il tag avvia anche la compilazione per
  macOS e Linux, che aggiunge i pacchetti alla stessa release.

## Licenza

MIT, vedi [LICENSE](LICENSE). I crediti delle librerie usate sono in `assets/credits.txt`.

---

## English

PadNook turns a phone or tablet into a macro pad for the computer: tap a key and the PC runs a shortcut,
opens a program, mutes the microphone, switches an OBS scene or clips the stream on Twitch. Keys can also
show live values, like viewers, CPU load or the exposure of the photo open in Lightroom. This Rust edition
does what the Windows version of PadNook does and also runs on macOS and Linux.

From the [latest release](../../releases/latest):

- **Windows 10 and 11:** unzip `PadNook-rs-windows.zip`, open `PadNook.exe` and answer Yes to install it.
  It installs for the current user in `%LOCALAPPDATA%\Programs\PadNook-rs`, with no administrator rights,
  and offers new versions from the icon menu.
- **macOS 12 or later:** unzip `PadNook-rs-mac.zip` and move PadNook to Applications.
- **Ubuntu 24.04 or later:** `sudo apt install ./padnook-rs_*.deb`.

On its first start it copies keys, settings and paired devices from the classic PadNook.
