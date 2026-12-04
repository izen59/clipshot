import Gio from 'gi://Gio';
import GObject from 'gi://GObject';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import St from 'gi://St';

import {Extension, gettext as _} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

const APP_BUS = 'org.clipshot.App';
const APP_PATH = '/org/clipshot/App';
const APP_IFACE = 'org.clipshot.App';

const KEYBINDINGS = [
  'history-hotkey',
  'capture-region-hotkey',
  'capture-window-hotkey',
  'capture-screen-hotkey',
  'capture-monitor-hotkey',
];

const ClipshotIndicator = GObject.registerClass(
class ClipshotIndicator extends PanelMenu.Button {
  _init(extension) {
    super._init(0.0, 'clipshot', false);

    this._extension = extension;
    this._settings = extension.getSettings();
    this._paused = false;
    this._keybindingsEnabled = false;

    const icon = new St.Icon({
      icon_name: 'edit-copy-symbolic',
      style_class: 'system-status-icon clipshot-panel-icon',
    });
    this.add_child(icon);

    this._buildMenu();
  }

  _buildMenu() {
    this._addItem(_('Capture region'), () => this._capture('Capture'));
    this._addItem(_('Capture window'), () => this._capture('CaptureWindow'));
    this._addItem(_('Capture screen'), () => this._capture('CaptureScreen'));
    this._addItem(_('Capture monitor'), () => this._capture('CaptureMonitor'));

    this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
    this._addItem(_('History'), () => this._callApp('ShowHistory'));

    this._pauseItem = this._addItem(_('Pause'), () => this._togglePause());

    this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
    this._addItem(_('Quit'), () => this._callApp('Quit'));
  }

  _addItem(label, callback) {
    const item = new PopupMenu.PopupMenuItem(label);
    item.connect('activate', callback);
    this.menu.addMenuItem(item);
    return item;
  }

  _capture(method) {
    // Interactive selection can take a while; do not use the short default.
    this._callApp(method, null, 120_000);
  }

  _togglePause() {
    this._paused = !this._paused;
    this._callApp(this._paused ? 'Pause' : 'Resume');
    this._pauseItem.label.set_text(this._paused ? _('Resume') : _('Pause'));
  }

  _callApp(method, params = null, timeout = 5_000) {
    Gio.DBus.session.call(
      APP_BUS,
      APP_PATH,
      APP_IFACE,
      method,
      params,
      null,
      Gio.DBusCallFlags.NONE,
      timeout,
      null,
      (connection, result) => {
        try {
          connection.call_finish(result);
        } catch (error) {
          // The app may not be running yet. Keep this diagnostic-only.
          console.debug(`clipshot: ${method} failed: ${error.message}`);
        }
      }
    );
  }

  enableKeybindings() {
    if (this._keybindingsEnabled)
      return;

    const add = (name, callback) => {
      Main.wm.addKeybinding(
        name,
        this._settings,
        Meta.KeyBindingFlags.IGNORE_AUTOREPEAT,
        Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW,
        callback
      );
    };

    add('history-hotkey', () => this._callApp('ShowHistory'));
    add('capture-region-hotkey', () => this._capture('Capture'));
    add('capture-window-hotkey', () => this._capture('CaptureWindow'));
    add('capture-screen-hotkey', () => this._capture('CaptureScreen'));
    add('capture-monitor-hotkey', () => this._capture('CaptureMonitor'));

    this._keybindingsEnabled = true;
  }

  disableKeybindings() {
    if (!this._keybindingsEnabled)
      return;

    for (const name of KEYBINDINGS)
      Main.wm.removeKeybinding(name);

    this._keybindingsEnabled = false;
  }

  destroy() {
    this.disableKeybindings();
    super.destroy();
  }
});

export default class ClipshotExtension extends Extension {
  enable() {
    // S1/S3: export org.clipshot.Shell here for clipboard pull and capture.
    this._indicator = new ClipshotIndicator(this);
    Main.panel.addToStatusArea(this.uuid, this._indicator, 1, 'right');
    this._indicator.enableKeybindings();
  }

  disable() {
    this._indicator?.destroy();
    this._indicator = null;
  }
}
