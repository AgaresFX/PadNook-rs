//! What an AI client needs to build valid keys: the action types with their fields, the key types and the
//! live sources this edition supports on this computer. Mirrors the webapp's types.ts (the canonical schema);
//! written for a model to read, so it stays in English.

use crate::core::rules::UNAVAILABLE_ACTIONS;
use serde_json::{Value, json};

const ACTIONS: &[(&str, &str, &str, &str)] = &[
    ("hotkey", "keyboard", "Presses a key combination on the computer.",
        "{ type:'hotkey', keys: string[] } — modifiers Ctrl|Alt|Shift|Win (Win = Command on macOS, Super on Linux) plus key codes like KeyA, Digit1, F5, Enter, Escape, Tab, Space, ArrowUp, MediaPlayPause"),
    ("text", "keyboard", "Types a text in the active window.", "{ type:'text', text: string }"),
    ("mouse", "keyboard", "Mouse click, move or wheel.",
        "{ type:'mouse', op:'click'|'down'|'up'|'move'|'moveBy'|'scroll', button?:'left'|'right'|'middle', count?:1|2, x?, y?, dx?, dy?, amount? }"),
    ("macro", "keyboard", "A sequence of actions with delays (no nested macros, no navigation).",
        "{ type:'macro', steps: { action: Action, delayMs: number }[] }"),
    ("launch", "programs", "Opens a program, file, folder or URL.",
        "{ type:'launch', target: string, args?: string, cwd?: string, ifOpen?:'new'|'focus'|'close', app?: string }"),
    ("window", "programs", "Window management.",
        "{ type:'window', command:'maximize'|'minimize'|'restore'|'toggleMax'|'close'|'focus'|'topmost'|'nextMonitor'|'snap'|'move', app?: string, launch?: string, region?: string, monitor?, x?, y?, w?, h? }"),
    ("system", "programs", "Lock, sleep, shutdown, screenshots, virtual desktops, brightness.",
        "{ type:'system', command:'lock'|'sleep'|'hibernate'|'shutdown'|'restart'|'cancelShutdown'|'logoff'|'screenshot'|'snip'|'desktopNext'|'desktopPrev'|'desktopNew'|'desktopClose'|'taskView'|'showDesktop'|'brightnessUp'|'brightnessDown'|'brightnessSet', confirm?: boolean, delaySec?, step?, level? }"),
    ("command", "programs", "Runs a shell command or script.",
        "{ type:'command', shell:'cmd'|'powershell', command: string, hidden: boolean, cwd?: string } — on macOS/Linux the shell field is ignored"),
    ("media", "audio", "Media keys, master/app volume, microphone mute, output device.",
        "{ type:'media', command:'playPause'|'next'|'prev'|'stop'|'volUp'|'volDown'|'volSet'|'mute'|'appVolUp'|'appVolDown'|'appVolSet'|'appMute'|'micMute'|'output', step?, level?: 0..100, app?: 'spotify', mode?:'toggle'|'on'|'off' }"),
    ("sound", "audio", "Plays an audio file (soundboard).",
        "{ type:'sound', command?:'play'|'stopAll', file: string, volume?: 0..100, mode?:'restart'|'toggle'|'overlap' }"),
    ("counter", "counters", "Changes a named counter (shared by all devices).",
        "{ type:'counter', name: string, op:'inc'|'dec'|'reset'|'set', step?, value? }"),
    ("timer", "counters", "Countdown or stopwatch.",
        "{ type:'timer', name: string, op:'toggle'|'start'|'pause'|'reset', mode?:'countdown'|'stopwatch', durationSec?, alertPc?, alertPhone? }"),
    ("obs", "services", "OBS Studio (needs the OBS connection set up in PadNook).",
        "{ type:'obs', app?:'obs', command:'streamToggle'|'streamStart'|'streamStop'|'recordToggle'|'recordPause'|'replaySave'|'replayToggle'|'virtualCam'|'scene'|'muteToggle', scene?, input? }"),
    ("http", "services", "HTTP request / webhook. Text fields may use {segreto:NAME} for secrets saved in PadNook.",
        "{ type:'http', method:'GET'|'POST'|'PUT'|'PATCH'|'DELETE'|'HEAD', url: string, headers?: {name,value}[], bodyType?:'none'|'json'|'text'|'form', body?, timeoutSec? }"),
    ("variable", "logic", "Sets a named variable.", "{ type:'variable', name: string, op:'set'|'add'|'sub'|'toggle'|'reset', value?: string }"),
    ("if", "logic", "Runs one of two actions depending on conditions.",
        "{ type:'if', conditions: { subject: string, op:'on'|'off'|'eq'|'ne'|'gt'|'lt'|'contains'|'between'|'in', value?, value2? }[], match?:'all'|'any', then: Action|null, else: Action|null } — subjects: var:NAME, counter:NAME, toggle:KEYID, mic, vol, appvol:NAME, app.fg, app.open:NAME, time, weekday or a live source"),
    ("navigate", "padnook", "Moves the device to another page or profile (runs on the device).",
        "{ type:'navigate', target:'page'|'profile'|'back'|'home', id?: pageId or profileId }"),
];

/// Per-app volume is missing only on macOS.
fn app_volume(os: &str) -> bool {
    os != "mac"
}

pub fn describe(os: &str) -> Value {
    let actions: Vec<Value> = ACTIONS
        .iter()
        .filter(|(t, ..)| !UNAVAILABLE_ACTIONS.contains(t))
        .map(|(t, g, d, s)| json!({ "type": t, "group": g, "description": d, "shape": s }))
        .collect();

    let mut notes: Vec<String> = vec![
        "A key is { id, kind, span:{w,h}, pos:{portrait?:{r,c}, landscape?:{r,c}}, style:{ label:{text,size,color,position:'top'|'center'|'bottom'|'hidden',align?,bold?}, icon:{kind:'none'|'emoji'|'lucide'|'image', value, color?, scale?}, bg:{color} }, onPress, onLongPress, onDoubleTap?, longPressMs?, doubleTapMs? }.".to_string(),
        "Lucide icon names are PascalCase (Play, Volume2, Mic, Camera, Folder, ArrowLeft…). Colors are #rrggbb.".into(),
        "Keys without a position for an orientation are placed in the first free cells, like on the devices.".into(),
        "Pages of kind 'soundpad' accept only action keys that play a sound or navigate.".into(),
    ];
    if !UNAVAILABLE_ACTIONS.is_empty() {
        notes.push(format!("Not available in this edition of PadNook yet: {} actions.", UNAVAILABLE_ACTIONS.join(", ")));
    }
    match os {
        "mac" => notes.push(
            "This computer is a Mac: per-app volume (media app* commands, slider target 'app', mixer app channels, appvol sources), virtual desktop creation/closing, hibernate and window 'topmost' are not available. 'Win' in hotkeys is Command.".into(),
        ),
        "linux" => notes.push(
            "This computer runs Linux: 'Win' in hotkeys is Super. Window management, foreground app and precise mouse positions need GNOME (with the PadNook extension) or an X11 session; on other Wayland desktops they are not available.".into(),
        ),
        _ => {}
    }

    let slider_targets = if app_volume(os) { "'vol'|'mic'|'app'|'brightness'" } else { "'vol'|'mic'|'brightness'" };
    let mixer_targets = if app_volume(os) { "'vol'|'mic'|'app'" } else { "'vol'|'mic'" };
    let mut sources = vec![
        "clock (format: time|timeSec|date|dateTime|weekday|dayMonth)", "cpu", "ram", "vol", "mic", "audio.out", "app.fg", "media",
        "weather:LAT,LON", "counter:NAME", "timer:NAME", "var:NAME", "obs.conn", "obs.stream", "obs.rec", "obs.scene", "obs.mute:INPUT",
        "http:KEYID (request in key.live.http)",
    ];
    if app_volume(os) {
        sources.push("appvol:PROCESS");
    }

    json!({
        "os": os,
        "actions": actions,
        "keyKinds": [
            { "kind": "action", "description": "Runs onPress at every tap (and onLongPress / onDoubleTap if set)." },
            { "kind": "toggle", "description": "ON/OFF state shared by all devices.", "shape": "toggle: { onAction: Action|null, offAction: Action|null, sameAction: boolean, onStyle: { labelText?, icon?, bgColor? }, group?, links? }" },
            { "kind": "dynamic", "description": "Shows live data; label text may contain {text} {value} {sub}.", "shape": "live: { source: string, format?, rules: { when:'true'|'false'|'gt'|'lt'|'eq'|'contains', value?, style:{ labelText?, labelColor?, icon?, bgColor? } }[] }" },
            { "kind": "slider", "description": "Drag to set a level.", "shape": format!("slider: {{ target:{slider_targets}, app?, device?, orientation?:'auto'|'vertical'|'horizontal', tapMute?, color? }}") },
            { "kind": "mixer", "description": "Several volume bars in one key.", "shape": format!("mixer: {{ channels: {{ target:{mixer_targets}, app?, label?, color? }}[], tapMute? }}") },
            { "kind": "folder", "description": "Opens a folder page. Create folders with create_folder." },
        ],
        "liveSources": sources,
        "notes": notes,
    })
}
