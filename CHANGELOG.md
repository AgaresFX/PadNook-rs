# Novità

## 2.0.1

- Windows: la domanda di installazione funziona. Sì installa, No avvia senza installare, Annulla esce;
  prima Sì chiudeva PadNook senza installarlo.

## 2.0.0

Prima release pubblica dell'edizione Rust. Su Windows fa quello che fa PadNook 1.21 (C#), e funziona
anche su macOS e Linux.

### Aggiunto rispetto alla versione di prova 0.1.0

- Twitch: accesso, marker, clip, titolo e categoria, pubblicità, chat, annunci, shoutout, raid, modalità
  della chat, sondaggi e pronostici; valori dal vivo; eventi (follow, sub, cheer, raid, punti canale) che
  possono far lampeggiare un tasto o eseguire un'azione
- Streamlabs: avvisi delle donazioni, totale e le stesse regole sugli eventi; Streamlabs Desktop tramite
  pipe o WebSocket
- Discord: microfono, audio, volumi di ingresso e uscita e canali vocali tramite l'RPC locale
- Lightroom Classic: il plugin di PadNook (si installa dall'editor), comandi di sviluppo, slider e valori dal vivo
- Soundboard: suona sulle casse del PC o nel microfono tramite VB-CABLE, con ascolto e passthrough;
  VB-CABLE si installa dall'editor
- Plugin: azioni e sorgenti a script, plugin sempre accesi (JSON su stdin/stdout), pacchetti `.pdk`,
  impostazioni con credenziali cifrate, attiva/disattiva, disinstallazione nel Cestino
- Ricerca online delle immagini per i tasti: Iconify, Wikimedia Commons e Openverse (foto e GIF)
- Installazione su Windows: solo per l'utente in `%LOCALAPPDATA%\Programs\PadNook-rs`, collegamento nel
  menu Start, voce in Impostazioni → App e `--uninstall`
- Aggiornamenti dalle release di GitHub, controllati con SHA256SUMS; su macOS e Linux il menu apre la
  pagina della release
- Server MCP per Claude, con copia di sicurezza prima di ogni modifica e annulla
- Traduzione inglese di tutti i nuovi messaggi

### Compatibilità

- Profili e impostazioni del PadNook classico vengono copiati al primo avvio e funzionano senza modifiche.
- Cartella dei dati, regola del firewall, avvio automatico e cartella di installazione sono separati da
  quelli del PadNook classico.
