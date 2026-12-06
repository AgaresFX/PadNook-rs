# Plugin di PadNook

Ogni sottocartella di questa cartella che contiene un file `plugin.json` è un plugin.
Guida completa, in italiano e in inglese: https://github.com/AgaresFX/PadNook/blob/main/docs/PLUGINS.it.md
Dopo aver aggiunto o modificato un plugin: menu dell'icona di PadNook → «Ricarica plugin»
(oppure nell'editor: pannello del layout → Plugin → Ricarica).

Un plugin può aggiungere:

- **azioni**: compaiono nell'editor dei tasti, nel tipo di azione «Plugin». Alla pressione PadNook
  avvia un programma o uno script, passando i valori che hai inserito nell'editor;
- **sorgenti dinamiche**: compaiono nei tasti «Dinamico». PadNook avvia il programma ogni
  `intervalSec` secondi e mostra sul tasto quello che stampa.

Esistono due modi di scrivere un plugin, e si possono mescolare:

- **a script** (sotto): PadNook avvia un programma a ogni pressione, o ogni tot secondi per le sorgenti,
  e lo chiude subito dopo. È il modo più semplice.
- **a servizio** («Plugin sempre accesi», più in basso): un programma che PadNook avvia all'apertura e
  tiene acceso. Riceve le pressioni dei tasti e aggiorna i valori quando vuole, in tempo reale.

## plugin.json

```json
{
  "id": "mio-plugin",                 // lettere, numeri, . _ -   (unico)
  "name": "Il mio plugin",
  "version": "1.0.0",
  "author": "Io",
  "description": "Cosa fa",
  "actions": [
    {
      "id": "saluta",
      "name": "Saluta",
      "fields": [
        { "id": "nome", "label": "Nome", "type": "text", "default": "Mondo" },
        { "id": "volte", "label": "Quante volte", "type": "number", "default": 1, "min": 1, "max": 10 },
        { "id": "forte", "label": "Ad alta voce", "type": "checkbox", "default": false },
        { "id": "lingua", "label": "Lingua", "type": "select", "default": "it",
          "options": [["it", "Italiano"], ["en", "Inglese"]] },
        { "id": "note", "label": "Note", "type": "textarea" }
      ],
      "run": {
        "file": "powershell.exe",
        "args": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "saluta.ps1", "-Nome", "{nome}"],
        "hidden": true,        // nasconde la finestra (predefinito: true)
        "wait": false,         // true = aspetta la fine e mostra l'errore se il codice di uscita non è 0
        "timeoutSec": 30
      }
    }
  ],
  "sources": [
    {
      "id": "ora",
      "name": "Ora del server",
      "intervalSec": 30,
      "run": { "file": "ora.cmd" }
    }
  ]
}
```

- `file`: programma da avviare. Se è un percorso relativo e il file esiste nella cartella del plugin,
  viene usato quello; altrimenti viene cercato nel PATH (es. `powershell.exe`, `python.exe`, `node.exe`).
- `args`: argomenti, uno per elemento (nessun problema di virgolette). `{id-campo}` viene sostituito
  con il valore del campo, `{pluginDir}` con la cartella del plugin.
- Variabili d'ambiente: ogni campo è disponibile anche come `PADNOOK_<ID>` (es. `PADNOOK_NOME`),
  più `PADNOOK_PLUGIN_DIR` e `PADNOOK_VERSION`.
- La cartella di lavoro è quella del plugin.
- I file `.json` possono contenere commenti `//`.

## Output delle sorgenti

Il programma stampa una riga di testo (es. `23 GB`) oppure un oggetto JSON su una riga:

```json
{ "text": "23 GB", "value": 23, "state": true, "sub": "liberi su 500 GB", "icon": "💾" }
```

- `text`: testo mostrato (segnaposto `{text}` nell'etichetta del tasto);
- `value`: numero, usato dalle regole «maggiore di / minore di» e da `{value}`;
- `state`: vero/falso, usato dalle regole «è attivo / non è attivo»;
- `sub`: testo secondario (`{sub}`); `icon`: emoji mostrata se il tasto usa l'icona della sorgente.

Se il testo è un numero (anche con `%` finale), viene usato anche come `value`.

## Plugin sempre accesi (servizio)

Aggiungi a `plugin.json` un blocco `service` con il programma da avviare. Le azioni e le sorgenti
**senza** `run` vengono gestite da quel programma.

```json
{
  "id": "contatore",
  "name": "Contatore",
  "version": "1.0.0",
  "protocol": 1,
  "service": { "file": "python", "args": ["main.py"] },
  "settings": [
    { "id": "passo", "label": "Quanto aggiungere", "type": "number", "default": 1 },
    { "id": "token", "label": "Token", "type": "text", "secret": true }
  ],
  "actions": [
    { "id": "piu", "name": "+1" },
    { "id": "azzera", "name": "Azzera", "wait": true, "timeoutSec": 10 }
  ],
  "sources": [{ "id": "valore", "name": "Valore del contatore" }]
}
```

- `service.file` e `service.args` funzionano come `run.file` e `run.args`. Cartella di lavoro e variabili
  d'ambiente sono le stesse, più `PADNOOK_PROTOCOL`.
- PadNook avvia il programma all'apertura e dopo «Ricarica plugin». Se si chiude da solo lo riavvia
  dopo 1 s, poi 5 s, poi 30 s. Dopo 5 chiusure in 10 minuti si ferma e mostra l'errore.
  Quando PadNook si chiude (anche per un crash), si chiude anche il programma del plugin.
- `settings`: impostazioni del plugin, con gli stessi tipi dei campi delle azioni. Quelle con
  `"secret": true` vengono salvate cifrate.
- `"wait": true` su un'azione: PadNook aspetta la risposta del plugin (al massimo `timeoutSec`,
  predefinito 30) e mostra sul tasto l'eventuale errore. Senza `wait` il tasto non aspetta.
- `protocol`: versione del protocollo usata dal plugin (oggi `1`).

### Protocollo

Il plugin legge dall'input (stdin) e scrive sull'output (stdout) **un oggetto JSON per riga**, in UTF-8.
Quello che scrive su stderr finisce nel log di PadNook. Non servono porte di rete.

Da PadNook al plugin:

| Messaggio | Quando |
|---|---|
| `{"t":"hello","protocol":1,"padnook":"1.20.0","lang":"it","pluginDir":"…","settings":{…}}` | Subito dopo l'avvio |
| `{"t":"action","id":"a7","action":"piu","fields":{…}}` | Un tasto con un'azione del plugin è stato premuto |
| `{"t":"settings","settings":{…}}` | L'utente ha cambiato le impostazioni |
| `{"t":"visible","sources":["valore"]}` | Quali sorgenti del plugin sono usate dai tasti (all'avvio e quando cambia) |
| `{"t":"bye"}` | PadNook si chiude o ricarica i plugin: esci entro 3 secondi |

Dal plugin a PadNook:

| Messaggio | A cosa serve |
|---|---|
| `{"t":"set","source":"valore","text":"12","value":12,"state":true,"sub":"…","icon":"🔢"}` | Aggiorna una sorgente (stessi campi dell'output delle sorgenti) |
| `{"t":"result","id":"a7","ok":false,"error":"Messaggio"}` | Esito di un'azione (serve solo per le azioni con `wait`) |
| `{"t":"log","level":"info","msg":"Connesso"}` | Una riga nel log di PadNook |
| `{"t":"ready"}` | Facoltativo: solo per il log |

Ricordati di **svuotare il buffer** dopo ogni riga (`flush`), altrimenti PadNook riceve i messaggi in
ritardo. Gli aggiornamenti troppo frequenti vengono raggruppati (al massimo circa 20 al secondo per sorgente).

### Esempio in Python (`main.py`)

```python
import json, sys

count, step = 0, 1

def send(msg):
    print(json.dumps(msg), flush=True)

def show():
    send({"t": "set", "source": "valore", "text": str(count), "value": count})

for line in sys.stdin:
    msg = json.loads(line)
    if msg["t"] == "hello" or msg["t"] == "settings":
        step = int(msg["settings"].get("passo") or 1)
        show()
    elif msg["t"] == "action":
        if msg["action"] == "piu":
            count += step
        elif msg["action"] == "azzera":
            count = 0
            send({"t": "result", "id": msg["id"], "ok": True})
        show()
    elif msg["t"] == "bye":
        break
```

### Esempio in Node.js (`main.js`, con `"service": { "file": "node", "args": ["main.js"] }`)

```js
const rl = require('readline').createInterface({ input: process.stdin });
let count = 0;
const send = (m) => process.stdout.write(JSON.stringify(m) + '\n');
const show = () => send({ t: 'set', source: 'valore', text: String(count), value: count });
rl.on('line', (line) => {
  const m = JSON.parse(line);
  if (m.t === 'hello') show();
  else if (m.t === 'action') { count = m.action === 'azzera' ? 0 : count + 1; show(); }
  else if (m.t === 'bye') process.exit(0);
});
```

### Esempio in PowerShell

Se lo script contiene lettere accentate, salvalo in UTF-8 **con BOM**: Windows PowerShell 5 legge
gli script senza BOM con la codifica di Windows e le lettere accentate arrivano sbagliate.

```powershell
[Console]::InputEncoding = [Text.Encoding]::UTF8
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$count = 0
function Send($m) { [Console]::Out.WriteLine(($m | ConvertTo-Json -Compress)); [Console]::Out.Flush() }
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $m = $line | ConvertFrom-Json
  switch ($m.t) {
    'action' { $count++ }
    'bye'    { exit }
  }
  Send @{ t = 'set'; source = 'valore'; text = "$count"; value = $count }
}
```

## Sicurezza

I plugin sono programmi come gli altri: possono fare tutto quello che puoi fare tu sul PC.
Installa solo plugin di persone di cui ti fidi.
