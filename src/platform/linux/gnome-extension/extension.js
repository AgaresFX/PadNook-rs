// PadNook companion for GNOME Shell 45+.
// On Wayland, apps can't press keys, move windows or take screenshots: GNOME Shell can. This extension
// offers those few things to PadNook over the session bus (name app.padnook.Shell), with one method
// that takes and returns JSON. It is installed and updated by PadNook itself.

import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import { Extension } from 'resource:///org/gnome/shell/extensions/extension.js';

const VERSION = 1;
const BUS_NAME = 'app.padnook.Shell';
const OBJECT_PATH = '/app/padnook/Shell';
const IFACE = `<node>
  <interface name="app.padnook.Shell">
    <method name="Call">
      <arg type="s" direction="in" name="method"/>
      <arg type="s" direction="in" name="args"/>
      <arg type="s" direction="out" name="result"/>
    </method>
    <property name="Version" type="u" access="read"/>
    <signal name="FocusChanged"/>
  </interface>
</node>`;

const now = () => global.get_current_time();
const usec = () => GLib.get_monotonic_time();

function maximize(w) {
  try {
    w.maximize(Meta.MaximizeFlags.BOTH);
  } catch (e) {
    w.maximize();
  }
}

function unmaximize(w) {
  try {
    w.unmaximize(Meta.MaximizeFlags.BOTH);
  } catch (e) {
    w.unmaximize();
  }
}

function isMaximized(w) {
  if (typeof w.is_maximized === 'function') return w.is_maximized();
  return w.get_maximized() === Meta.MaximizeFlags.BOTH;
}

function isNormal(w) {
  const t = w.get_window_type();
  return !w.is_skip_taskbar() && (t === Meta.WindowType.NORMAL || t === Meta.WindowType.DIALOG);
}

function describe(w) {
  const r = w.get_frame_rect();
  return {
    id: w.get_id(),
    pid: w.get_pid(),
    wmClass: w.get_wm_class() ?? '',
    title: w.get_title() ?? '',
    monitor: w.get_monitor(),
    x: r.x,
    y: r.y,
    w: r.width,
    h: r.height,
    minimized: w.minimized,
    maximized: isMaximized(w),
    above: w.is_above(),
    focus: w.has_focus(),
  };
}

/** Normal windows, most recently used first (the focused one first). */
function windows() {
  return global.display.get_tab_list(Meta.TabList.NORMAL_ALL, null).filter(isNormal);
}

function findWindow(id) {
  const w = global.display.list_all_windows().find((x) => String(x.get_id()) === String(id));
  if (!w) throw new Error('window not found');
  return w;
}

/** Keysym of a character (what notify_keyval takes). */
function keysym(ch) {
  const cp = ch.codePointAt(0);
  if (ch === '\n') return 0xff0d;
  if (ch === '\t') return 0xff09;
  if ((cp >= 0x20 && cp <= 0x7e) || (cp >= 0xa0 && cp <= 0xff)) return cp;
  return 0x01000000 + cp;
}

export default class PadNookExtension extends Extension {
  enable() {
    const seat = Clutter.get_default_backend().get_default_seat();
    this._keyboard = seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
    this._pointer = seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
    this._hidden = [];
    this._dbus = Gio.DBusExportedObject.wrapJSObject(IFACE, this);
    this._dbus.export(Gio.DBus.session, OBJECT_PATH);
    this._nameId = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS_NAME, Gio.BusNameOwnerFlags.REPLACE, null, null);
    this._focusId = global.display.connect('notify::focus-window', () => {
      try {
        this._dbus.emit_signal('FocusChanged', null);
      } catch (e) {
        // the bus went away
      }
    });
  }

  disable() {
    if (this._focusId) global.display.disconnect(this._focusId);
    if (this._nameId) Gio.bus_unown_name(this._nameId);
    this._dbus?.unexport();
    this._keyboard = null;
    this._pointer = null;
    this._dbus = null;
    this._focusId = 0;
    this._nameId = 0;
    this._hidden = [];
  }

  get Version() {
    return VERSION;
  }

  CallAsync(params, invocation) {
    const [method, json] = params;
    const reply = (obj) => invocation.return_value(new GLib.Variant('(s)', [JSON.stringify(obj)]));
    let args = {};
    try {
      args = json ? JSON.parse(json) : {};
    } catch (e) {
      reply({ ok: false, error: 'bad arguments' });
      return;
    }
    if (method === 'screenshot') {
      this._screenshot(args)
        .then((value) => reply({ ok: true, value }))
        .catch((e) => reply({ ok: false, error: String(e?.message ?? e) }));
      return;
    }
    try {
      reply({ ok: true, value: this._call(method, args) ?? null });
    } catch (e) {
      reply({ ok: false, error: String(e?.message ?? e) });
    }
  }

  _call(method, a) {
    switch (method) {
      case 'version':
        return VERSION;
      case 'focus': {
        const w = global.display.get_focus_window();
        return w ? describe(w) : null;
      }
      case 'windows':
        return windows().map(describe);
      case 'monitors': {
        const n = global.display.get_n_monitors();
        const primary = global.display.get_primary_monitor();
        const list = [];
        for (let i = 0; i < n; i++) {
          const g = global.display.get_monitor_geometry(i);
          const wa = Main.layoutManager.getWorkAreaForMonitor(i);
          list.push({ index: i, x: g.x, y: g.y, w: g.width, h: g.height, wx: wa.x, wy: wa.y, ww: wa.width, wh: wa.height, primary: i === primary });
        }
        return list;
      }
      case 'window':
        return this._window(findWindow(a.id), a);
      case 'key':
        this._keyboard.notify_key(usec(), a.code, a.down ? Clutter.KeyState.PRESSED : Clutter.KeyState.RELEASED);
        return null;
      case 'text':
        for (const ch of String(a.text ?? '')) {
          if (ch === '\r') continue;
          const k = keysym(ch);
          this._keyboard.notify_keyval(usec(), k, Clutter.KeyState.PRESSED);
          this._keyboard.notify_keyval(usec(), k, Clutter.KeyState.RELEASED);
        }
        return null;
      case 'move':
        this._pointer.notify_absolute_motion(usec(), a.x, a.y);
        return null;
      case 'button':
        this._pointer.notify_button(usec(), a.button, a.down ? Clutter.ButtonState.PRESSED : Clutter.ButtonState.RELEASED);
        return null;
      case 'scroll': {
        const n = Math.abs(a.notches | 0);
        const dir = a.horizontal
          ? a.notches > 0
            ? Clutter.ScrollDirection.RIGHT
            : Clutter.ScrollDirection.LEFT
          : a.notches > 0
            ? Clutter.ScrollDirection.UP
            : Clutter.ScrollDirection.DOWN;
        for (let i = 0; i < n; i++) this._pointer.notify_discrete_scroll(usec(), dir, Clutter.ScrollSource.WHEEL);
        return null;
      }
      case 'cursor': {
        const [x, y] = global.get_pointer();
        return { x, y };
      }
      case 'workspace': {
        const ws = global.workspace_manager.get_active_workspace();
        const dir = a.op === 'prev' ? Meta.MotionDirection.LEFT : Meta.MotionDirection.RIGHT;
        ws.get_neighbor(dir).activate(now());
        return null;
      }
      case 'overview':
        Main.overview.toggle();
        return null;
      case 'screenshotUI':
        Main.screenshotUI.open();
        return null;
      case 'showDesktop':
        this._showDesktop();
        return null;
      default:
        throw new Error(`unknown method ${method}`);
    }
  }

  _window(w, a) {
    switch (a.op) {
      case 'maximize':
        if (w.minimized) w.unminimize();
        maximize(w);
        break;
      case 'minimize':
        w.minimize();
        break;
      case 'restore':
        if (w.minimized) w.unminimize();
        else if (isMaximized(w)) unmaximize(w);
        break;
      case 'toggleMax':
        if (isMaximized(w)) unmaximize(w);
        else maximize(w);
        break;
      case 'close':
        w.delete(now());
        break;
      case 'focus':
        Main.activateWindow(w);
        break;
      case 'topmost':
        if (w.is_above()) w.unmake_above();
        else w.make_above();
        break;
      case 'frame':
        // Position and size of the visible frame, in global coordinates.
        if (w.minimized) w.unminimize();
        if (isMaximized(w)) unmaximize(w);
        if (w.is_fullscreen()) w.unmake_fullscreen();
        w.move_resize_frame(true, a.x, a.y, a.w, a.h);
        break;
      default:
        throw new Error(`unknown window command ${a.op}`);
    }
    return null;
  }

  /** Minimizes every window of the workspace; the next call brings them back. */
  _showDesktop() {
    const ws = global.workspace_manager.get_active_workspace();
    const visible = windows().filter((w) => !w.minimized && w.get_workspace() === ws);
    if (visible.length > 0) {
      this._hidden = visible.map((w) => w.get_id());
      visible.forEach((w) => w.minimize());
      return;
    }
    const all = global.display.list_all_windows();
    for (const id of this._hidden.reverse()) all.find((w) => w.get_id() === id)?.unminimize();
    this._hidden = [];
  }

  _screenshot(a) {
    return new Promise((resolve, reject) => {
      const file = Gio.File.new_for_path(a.path);
      const stream = file.replace(null, false, Gio.FileCreateFlags.REPLACE_DESTINATION, null);
      const shooter = new Shell.Screenshot();
      const done = (finish) => (obj, res) => {
        try {
          finish.call(obj, res);
          stream.close(null);
          resolve(a.path);
        } catch (e) {
          try {
            stream.close(null);
          } catch (e2) {
            // already closed
          }
          reject(e);
        }
      };
      if (a.area === 'window') {
        shooter.screenshot_window(true, false, stream, done(shooter.screenshot_window_finish));
      } else if (a.area === 'primary') {
        const g = global.display.get_monitor_geometry(global.display.get_primary_monitor());
        shooter.screenshot_area(g.x, g.y, g.width, g.height, stream, done(shooter.screenshot_area_finish));
      } else {
        shooter.screenshot(false, stream, done(shooter.screenshot_finish));
      }
    });
  }
}
