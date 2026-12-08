# PadNook (Rust) su macOS e Linux

## Cosa funziona

| Funzione | Windows | macOS 12+ | Linux GNOME (Ubuntu, Fedora) | Linux X11 (Mint, Xfce, KDE X11) | Altri Wayland (KDE, Sway) |
|---|---|---|---|---|---|
| Tasti, combinazioni, testo | ✓ | ✓ ¹ | ✓ ² | ✓ | ✓ ³ (testo incollato) |
| Mouse (clic, rotella) | ✓ | ✓ ¹ | ✓ ² | ✓ | ✓ ³ |
| Mouse in un punto preciso | ✓ | ✓ ¹ | ✓ ² | ✓ | — |
| Tasti multimediali | ✓ | ✓ | ✓ (MPRIS) | ✓ (MPRIS) | ✓ (MPRIS) |
| Volume generale, microfono, uscite | ✓ | ✓ | ✓ (PipeWire/PulseAudio) | ✓ | ✓ |
| Volume delle singole app | ✓ | — | ✓ | ✓ | ✓ |
| App in primo piano / profili automatici | ✓ | ✓ | ✓ ² | ✓ | — |
| Finestre (massimizza, sposta, affianca…) | ✓ | ✓ ¹ | ✓ ² | ✓ | — |
| Desktop virtuali, panoramica | ✓ | ✓ | ✓ ² | ✓ (non la panoramica) | — |
| Screenshot | ✓ | ✓ ⁴ | ✓ ² | ✓ | ✓ (spectacle, grim) |
| Luminosità | ✓ | ✓ (schermi Apple) | ✓ (portatili; ddcutil per i monitor) | ✓ | ✓ |
| Blocca, sospendi, spegni, riavvia, esci | ✓ | ✓ | ✓ | ✓ | ✓ |
| Avvio all'accesso | ✓ | ✓ | ✓ | ✓ | ✓ |

1. Serve il permesso **Accessibilità** (Impostazioni di Sistema → Privacy e sicurezza): PadNook lo chiede al primo avvio.
2. Con l'estensione PadNook per GNOME Shell, che l'app installa da sola: si attiva dopo essere usciti e rientrati nella sessione.
3. Tramite `/dev/uinput`: il pacchetto .deb o .rpm aggiunge il permesso.
4. Serve il permesso **Registrazione schermo**.

## Compilare

Dal PC Windows si può solo verificare che il codice compili; gli eseguibili si creano sul sistema di destinazione
(o con la GitHub Action in `.github/workflows/build-unix.yml`).

- **Mac:** `bash build-mac.sh` → `dist/PadNook-rs-mac.dmg` (app universale Apple Silicon + Intel, firma ad-hoc, da trascinare in Applicazioni).
- **Linux:** `bash build-linux.sh --deps` la prima volta, poi `bash build-linux.sh`. Su Debian, Ubuntu 24.04+ e Mint crea
  `dist/padnook-rs_<versione>_<arch>.deb` (`sudo apt install ./dist/padnook-rs_*.deb`), su Fedora 43+
  `dist/padnook-rs-<versione>-1.<arch>.rpm` (`sudo dnf install ./dist/padnook-rs-*.rpm`).
  La GitHub Action crea entrambi per x86_64 e ARM.

Gli script usano la toolchain `stable` del sistema (`RUSTUP_TOOLCHAIN=stable`): `rust-toolchain.toml` resta quella Windows (gnullvm).

## Note

- Le credenziali salvate sono cifrate con una chiave nel Portachiavi (Mac, stessa voce del PadNook classico) o nel portachiavi
  del desktop su Linux (GNOME Keyring / KWallet). Se non c'è, la chiave va in un file leggibile solo dall'utente.
- Firewall: su Mac non serve configurarlo; su Linux PadNook chiede la password solo se ufw o firewalld sono attivi.
- L'interfaccia web mostra per ora le opzioni di Windows anche su Linux (il sistema viene riportato come "linux").
