import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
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

const EXT_BUS = 'org.clipshot.Shell';
const EXT_PATH = '/org/clipshot/Shell';
const EXT_IFACE = 'org.clipshot.Shell';

const KEYBINDINGS = [
  'history-hotkey',
  'capture-region-hotkey',
  'capture-window-hotkey',
  'capture-screen-hotkey',
  'capture-monitor-hotkey',
];

const INTERFACE_XML = `<node>
  <interface name="${EXT_IFACE}">
    <method name="GetClipboardFormats">
      <arg type="as" direction="out" name="formats"/>
    </method>
    <method name="GetClipboardData">
      <arg type="s" direction="in" name="format"/>
      <arg type="ay" direction="out" name="data"/>
    </method>
    <method name="SetClipboardText">
      <arg type="s" direction="in" name="text"/>
    </method>
    <method name="Paste">
      <arg type="s" direction="in" name="text"/>
    </method>
    <method name="Ping"/>
  </interface>
</node>`;

/**
 * Owns org.clipshot.Shell: tells the app when the clipboard owner changes and
 * serves requested MIME data on demand. Also sets the clipboard and injects
 * paste, because a normal Wayland client cannot do either while unfocused.
 */
class ClipboardService {
  constructor(extension) {
    this._extension = extension;
    this._settings = extension.getSettings();
    this._selection = null;
    this._ownerChangedId = 0;
    this._dbusConnection = null;
    this._dbusNodeInfo = null;
    this._dbusRegistrationId = 0;
    this._nameOwnerId = 0;
    this._targetWindow = null;
    this._ignoreUntil = 0;
    this._virtualKeyboard = null;
  }

  enable() {
    try {
      this._selection = Shell.Global.get().get_display().get_selection();
      if (this._selection) {
        this._ownerChangedId = this._selection.connect(
          'owner-changed',
          (_selection, selectionType) => this._onOwnerChanged(selectionType)
        );
      }
    } catch (error) {
      console.error(`clipshot: clipboard listener failed: ${error}`);
    }

    try {
      this._dbusConnection = Gio.DBus.session;
      this._dbusNodeInfo = Gio.DBusNodeInfo.new_for_xml(INTERFACE_XML);
      this._dbusRegistrationId = this._dbusConnection.register_object(
        EXT_PATH,
        this._dbusNodeInfo.interfaces[0],
        this._handleMethodCall.bind(this),
        null,
        null
      );
      this._nameOwnerId = Gio.bus_own_name_on_connection(
        this._dbusConnection,
        EXT_BUS,
        Gio.BusNameOwnerFlags.REPLACE,
        null,
        null
      );
    } catch (error) {
      console.error(`clipshot: clipboard service failed: ${error}`);
    }
  }

  disable() {
    if (this._selection && this._ownerChangedId) {
      this._selection.disconnect(this._ownerChangedId);
    }
    this._ownerChangedId = 0;
    this._selection = null;

    if (this._dbusConnection && this._dbusRegistrationId) {
      this._dbusConnection.unregister_object(this._dbusRegistrationId);
    }
    this._dbusRegistrationId = 0;

    if (this._nameOwnerId) {
      Gio.bus_unown_name(this._nameOwnerId);
    }
    this._nameOwnerId = 0;

    this._dbusNodeInfo = null;
    this._dbusConnection = null;
    this._targetWindow = null;
    this._virtualKeyboard = null;
  }

  rememberFocus() {
    this._targetWindow = global.display.focus_window;
  }

  _onOwnerChanged(selectionType) {
    if (selectionType !== Meta.SelectionType.SELECTION_CLIPBOARD)
      return;

    // Ignore the change caused by our own SetClipboardText/Paste.
    if (Date.now() < this._ignoreUntil) {
      this._ignoreUntil = 0;
      return;
    }

    this._notifyApp(this._sourceApp());
  }

  _sourceApp() {
    try {
      return global.display.focus_window?.get_wm_class?.() ?? '';
    } catch {
      return '';
    }
  }

  _notifyApp(sourceApp) {
    Gio.DBus.session.call(
      APP_BUS,
      APP_PATH,
      APP_IFACE,
      'NotifyClipboardChanged',
      new GLib.Variant('(s)', [sourceApp]),
      null,
      Gio.DBusCallFlags.NONE,
      5_000,
      null,
      (connection, result) => {
        try {
          connection.call_finish(result);
        } catch (error) {
          // The app may be down; the next copy will retry naturally.
          console.debug(`clipshot: notify failed: ${error.message}`);
        }
      }
    );
  }

  _formats() {
    if (!this._selection)
      return [];

    return this._selection.get_mimetypes(Meta.SelectionType.SELECTION_CLIPBOARD) ?? [];
  }

  _handleMethodCall(
    _connection,
    _sender,
    _objectPath,
    _interfaceName,
    methodName,
    parameters,
    invocation
  ) {
    if (methodName === 'GetClipboardFormats') {
      invocation.return_value(new GLib.Variant('(as)', [this._formats()]));
      return;
    }

    if (methodName === 'GetClipboardData') {
      const [format] = parameters.deepUnpack();
      this._readData(format, invocation);
      return;
    }

    if (methodName === 'SetClipboardText') {
      const [text] = parameters.deepUnpack();
      this._setClipboardText(text);
      invocation.return_value(null);
      return;
    }

    if (methodName === 'Paste') {
      const [text] = parameters.deepUnpack();
      this._setClipboardText(text);
      this._schedulePaste();
      invocation.return_value(null);
      return;
    }

    if (methodName === 'Ping') {
      invocation.return_value(null);
      return;
    }

    invocation.return_value(null);
  }

  _readData(format, invocation) {
    if (!this._selection) {
      invocation.return_value(new GLib.Variant('(ay)', [new Uint8Array()]));
      return;
    }

    const output = Gio.MemoryOutputStream.new_resizable();
    this._selection.transfer_async(
      Meta.SelectionType.SELECTION_CLIPBOARD,
      format,
      -1,
      output,
      null,
      (selection, result) => {
        try {
          selection.transfer_finish(result);
          const bytes = output.steal_as_bytes()?.toArray?.() ?? new Uint8Array();
          invocation.return_value(
            new GLib.Variant('(ay)', [Uint8Array.from(bytes)])
          );
        } catch (error) {
          console.debug(`clipshot: clipboard transfer failed: ${error}`);
          invocation.return_value(new GLib.Variant('(ay)', [new Uint8Array()]));
        }
      }
    );
  }

  _setClipboardText(text) {
    // Arm the ignore before setting: owner-changed may fire synchronously.
    this._ignoreUntil = Date.now() + 1_000;
    St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
  }

  _schedulePaste() {
    if (this._targetWindow) {
      try {
        this._targetWindow.activate(global.get_current_time());
      } catch (error) {
        console.debug(`clipshot: target activation failed: ${error}`);
      }
    }

    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 120, () => {
      this._injectPaste();
      return GLib.SOURCE_REMOVE;
    });
  }

  _injectPaste() {
    const target = this._targetWindow;
    this._targetWindow = null;

    const focus = global.display.focus_window;
    const wmClass = focus?.get_wm_class?.()?.toLowerCase?.() ?? '';
    if (!focus || wmClass === 'clipshot') {
      // The GTK popup did not relinquish focus; do not paste into ourselves.
      console.debug('clipshot: paste aborted, popup still focused');
      return;
    }

    if (!this._virtualKeyboard) {
      this._virtualKeyboard = global.stage.context
        .get_backend()
        .get_default_seat()
        .create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
    }

    const time = Clutter.get_current_event_time() * 1000;
    const shortcut = this._settings.get_string('paste-shortcut');

    if (shortcut === 'shift+insert') {
      this._virtualKeyboard.notify_key(time, 42, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_key(time, 110, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_key(time, 110, Clutter.KeyState.RELEASED);
      this._virtualKeyboard.notify_key(time, 42, Clutter.KeyState.RELEASED);
    } else {
      this._virtualKeyboard.notify_keyval(time, Clutter.KEY_Control_L, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_keyval(time, Clutter.KEY_v, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_keyval(time, Clutter.KEY_v, Clutter.KeyState.RELEASED);
      this._virtualKeyboard.notify_keyval(time, Clutter.KEY_Control_L, Clutter.KeyState.RELEASED);
    }
  }
}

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
    this._addItem(_('History'), () => this._showHistory());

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

  _showHistory() {
    this._extension._clipboardService?.rememberFocus();
    this._callApp('ShowHistory');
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

    add('history-hotkey', () => this._showHistory());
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
    this._clipboardService = new ClipboardService(this);
    this._clipboardService.enable();

    this._indicator = new ClipshotIndicator(this);
    Main.panel.addToStatusArea(this.uuid, this._indicator, 1, 'right');
    this._indicator.enableKeybindings();
  }

  disable() {
    this._indicator?.destroy();
    this._indicator = null;

    this._clipboardService?.disable();
    this._clipboardService = null;
  }
}
