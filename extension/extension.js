import Clutter from 'gi://Clutter';
import Cogl from 'gi://Cogl';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import St from 'gi://St';

import {Extension, gettext as _} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as BoxPointer from 'resource:///org/gnome/shell/ui/boxpointer.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

// The Shell screenshot GObject uses GIO async methods; promisify them so the
// capture code can await directly, exactly like the shell's own screenshot.js.
Gio._promisify(Shell.Screenshot.prototype, 'screenshot');
Gio._promisify(Shell.Screenshot.prototype, 'screenshot_area');
Gio._promisify(Shell.Screenshot.prototype, 'screenshot_window');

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
  'capture-monitor-hotkey',
  'ocr-region-hotkey',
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
    <method name="SetClipboardImage">
      <arg type="ay" direction="in" name="data"/>
    </method>
    <method name="SetClipboardImageMime">
      <arg type="ay" direction="in" name="data"/>
      <arg type="s" direction="in" name="mime"/>
    </method>
    <method name="ScreenshotFeedback">
      <arg type="ay" direction="in" name="data"/>
    </method>
    <method name="OcrFeedback"/>
    <method name="RememberFocus"/>
    <method name="CaptureRegion">
      <arg type="ay" direction="out" name="data"/>
    </method>
    <method name="CaptureWindow">
      <arg type="ay" direction="out" name="data"/>
    </method>
    <method name="CaptureScreen">
      <arg type="ay" direction="out" name="data"/>
    </method>
    <method name="CaptureMonitor">
      <arg type="ay" direction="out" name="data"/>
    </method>
    <method name="Ping"/>
    <method name="Debug">
      <arg type="s" direction="out" name="info"/>
    </method>
    <method name="GetHotkeys">
      <arg type="a(sas)" direction="out" name="bindings"/>
    </method>
    <method name="SetHotkey">
      <arg type="s" direction="in" name="name"/>
      <arg type="as" direction="in" name="accelerators"/>
    </method>
    <method name="ResetHotkey">
      <arg type="s" direction="in" name="name"/>
    </method>
    <method name="PauseHotkeys">
      <arg type="b" direction="in" name="paused"/>
    </method>
  </interface>
</node>`;

/**
 * Full-stage rubber-band selector. Runs inside the shell, so it covers every
 * monitor and the panel without a client-side window. Returns physical stage
 * coordinates, which is exactly what Shell.Screenshot.screenshot_area expects.
 */
const AreaSelector = GObject.registerClass(
class AreaSelector extends St.Widget {
  _init(resolve) {
    super._init({reactive: true, can_focus: true, visible: true});

    this._resolve = resolve;
    this._grab = null;
    this._start = null;
    this._last = null;
    this._done = false;

    this.add_constraint(
      new Clutter.BindConstraint({
        source: global.stage,
        coordinate: Clutter.BindCoordinate.ALL,
      })
    );

    const dim = new St.Widget({style_class: 'clipshot-dim'});
    dim.add_constraint(
      new Clutter.BindConstraint({
        source: this,
        coordinate: Clutter.BindCoordinate.ALL,
      })
    );
    this.add_child(dim);

    this._selection = new St.Widget({
      style_class: 'clipshot-selection',
      visible: false,
    });
    this.add_child(this._selection);

    this.connect('button-press-event', this._onPress.bind(this));
    this.connect('motion-event', this._onMotion.bind(this));
    this.connect('button-release-event', this._onRelease.bind(this));
    this.connect('key-press-event', this._onKey.bind(this));
    this.set_cursor_type(Clutter.CursorType.CROSSHAIR);
  }

  start() {
    Main.uiGroup.add_child(this);
    this._grab = Main.pushModal(this);
    this.grab_key_focus();
  }

  _coords(event) {
    const [x, y] = event.get_coords();
    return [x, y];
  }

  _onPress(_actor, event) {
    const button = event.get_button();

    // Right-click during a left-button drag aborts just this attempt and keeps
    // the selector open so the user can draw a better region.
    if (button === 3 && this._start) {
      this._start = null;
      this._last = null;
      this._selection.hide();
      return Clutter.EVENT_STOP;
    }

    if (button !== 1)
      return Clutter.EVENT_STOP;

    const [x, y] = this._coords(event);
    this._start = [x, y];
    this._last = [x, y];
    this._update();
    return Clutter.EVENT_STOP;
  }

  _onMotion(_actor, event) {
    if (!this._start)
      return Clutter.EVENT_STOP;

    this._last = this._coords(event);
    this._update();
    return Clutter.EVENT_STOP;
  }

  _onRelease(_actor, event) {
    if (event.get_button() !== 1 || !this._start)
      return Clutter.EVENT_STOP;

    const rect = this._rect();
    this._finish(rect.width >= 4 && rect.height >= 4 ? rect : null);
    return Clutter.EVENT_STOP;
  }

  _onKey(_actor, event) {
    if (event.get_key_symbol() === Clutter.KEY_Escape) {
      this._finish(null);
      return Clutter.EVENT_STOP;
    }
    return Clutter.EVENT_PROPAGATE;
  }

  _rect() {
    const [x1, y1] = this._start;
    const [x2, y2] = this._last;
    const x = Math.min(x1, x2);
    const y = Math.min(y1, y2);
    return {
      x,
      y,
      width: Math.abs(x2 - x1) + 1,
      height: Math.abs(y2 - y1) + 1,
    };
  }

  _update() {
    const rect = this._rect();
    this._selection.set_position(rect.x, rect.y);
    this._selection.set_size(rect.width, rect.height);
    this._selection.show();
  }

  _finish(rect) {
    if (this._done)
      return;
    this._done = true;

    if (this._grab) {
      try {
        Main.popModal(this._grab);
      } catch (error) {
        console.debug(`clipshot: selector modal cleanup failed: ${error}`);
      }
    }
    this._grab = null;

    this.destroy();
    this._resolve(rect);
  }
});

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
    this._previewActor = null;
    this._previewTimeout = 0;
    this._activeSelector = null;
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
    this.cancelSelection();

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
    this._clearPreview();
  }

  rememberFocus() {
    this._targetWindow = global.display.focus_window;
  }

  _playScreenshotSound() {
    try {
      global.display
        .get_sound_player()
        .play_from_theme('screen-capture', _('Screenshot taken'), null);
    } catch (error) {
      console.debug(`clipshot: screenshot sound failed: ${error}`);
    }
  }

  _playOcrSound() {
    try {
      global.display
        .get_sound_player()
        .play_from_theme('complete', _('Text copied'), null);
    } catch (error) {
      console.debug(`clipshot: OCR sound failed: ${error}`);
    }
  }

  _clearPreview() {
    if (this._previewTimeout) {
      GLib.source_remove(this._previewTimeout);
      this._previewTimeout = 0;
    }
    this._previewActor?.destroy();
    this._previewActor = null;
  }

  _showScreenshotFeedback(data) {
    this._playScreenshotSound();
    this._clearPreview();

    let pixbuf;
    try {
      const stream = Gio.MemoryInputStream.new_from_bytes(new GLib.Bytes(data));
      pixbuf = GdkPixbuf.Pixbuf.new_from_stream(stream, null);
    } catch (error) {
      console.error(`clipshot: preview decode failed: ${error}`);
      return;
    }

    const maxWidth = 360;
    const maxHeight = 240;
    const scale = Math.min(
      1,
      maxWidth / pixbuf.get_width(),
      maxHeight / pixbuf.get_height()
    );
    if (scale < 1) {
      pixbuf = pixbuf.scale_simple(
        Math.max(1, Math.round(pixbuf.get_width() * scale)),
        Math.max(1, Math.round(pixbuf.get_height() * scale)),
        GdkPixbuf.InterpType.BILINEAR
      );
    }

    let content;
    try {
      content = new St.ImageContent({
        preferredWidth: pixbuf.get_width(),
        preferredHeight: pixbuf.get_height(),
      });
      const coglContext = global.stage.context.get_backend().get_cogl_context();
      if (!coglContext)
        throw new Error('no Cogl context');
      const pixelFormat = pixbuf.get_has_alpha()
        ? Cogl.PixelFormat.RGBA_8888
        : Cogl.PixelFormat.RGB_888;
      content.set_bytes(
        coglContext,
        pixbuf.read_pixel_bytes(),
        pixelFormat,
        pixbuf.get_width(),
        pixbuf.get_height(),
        pixbuf.get_rowstride()
      );
    } catch (error) {
      console.error(`clipshot: preview texture failed: ${error}`);
      return;
    }

    const image = new St.Widget({
      content,
      width: pixbuf.get_width(),
      height: pixbuf.get_height(),
      contentGravity: Clutter.ContentGravity.RESIZE_ASPECT,
    });
    const box = new St.BoxLayout({
      style_class: 'clipshot-screenshot-preview',
      reactive: false,
      x_expand: false,
      y_expand: false,
    });
    box.add_child(image);

    const monitor = Main.layoutManager.primaryMonitor;
    if (!monitor) {
      box.destroy();
      return;
    }

    const padding = 14;
    const margin = 24;
    const x = monitor.x + monitor.width - pixbuf.get_width() - padding - margin;
    const y = monitor.y + monitor.height - pixbuf.get_height() - padding - margin;
    Main.uiGroup.add_child(box);
    box.set_position(Math.max(monitor.x + 8, x), Math.max(monitor.y + 8, y));
    this._previewActor = box;
    box.opacity = 0;
    box.ease({
      opacity: 255,
      duration: 140,
      mode: Clutter.AnimationMode.EASE_OUT_QUAD,
    });

    this._previewTimeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2400, () => {
      this._previewTimeout = 0;
      box.ease({
        opacity: 0,
        duration: 320,
        mode: Clutter.AnimationMode.EASE_OUT_QUAD,
        onComplete: () => {
          if (this._previewActor === box)
            this._previewActor = null;
          box.destroy();
        },
      });
      return GLib.SOURCE_REMOVE;
    });
  }

  _onOwnerChanged(selectionType) {
    if (!this._selection)
      return;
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

    try {
      return (
        this._selection.get_mimetypes(Meta.SelectionType.SELECTION_CLIPBOARD) ??
        []
      );
    } catch (error) {
      console.debug(`clipshot: clipboard format query failed: ${error}`);
      return [];
    }
  }

  /// Sniff the image format so a full JPEG/WebP/BMP copy keeps its real MIME
  /// and its original bytes, which lets the manager dedupe by SHA-256.
  _imageMime(bytes) {
    if (
      bytes.length >= 8 &&
      bytes[0] === 0x89 &&
      bytes[1] === 0x50 &&
      bytes[2] === 0x4e &&
      bytes[3] === 0x47
    )
      return 'image/png';
    if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff)
      return 'image/jpeg';
    if (
      bytes.length >= 12 &&
      bytes[0] === 0x52 &&
      bytes[1] === 0x49 &&
      bytes[2] === 0x46 &&
      bytes[3] === 0x46 &&
      bytes[8] === 0x57 &&
      bytes[9] === 0x45 &&
      bytes[10] === 0x42 &&
      bytes[11] === 0x50
    )
      return 'image/webp';
    if (bytes.length >= 2 && bytes[0] === 0x42 && bytes[1] === 0x4d)
      return 'image/bmp';
    return 'image/png';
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

    if (methodName === 'SetClipboardImage') {
      const [data] = parameters.deepUnpack();
      const bytes = Uint8Array.from(data);
      // Do NOT ignore owner-changed: the clipboard manager must observe this
      // image and create the history row. The screenshot tool only saves/copies.
      St.Clipboard.get_default().set_content(
        St.ClipboardType.CLIPBOARD,
        this._imageMime(bytes),
        new GLib.Bytes(bytes)
      );
      invocation.return_value(null);
      return;
    }

    if (methodName === 'SetClipboardImageMime') {
      const [data, mime] = parameters.deepUnpack();
      const bytes = Uint8Array.from(data);
      const allowed = ['image/png', 'image/jpeg', 'image/webp', 'image/bmp'];
      const type = allowed.includes(mime) ? mime : this._imageMime(bytes);
      St.Clipboard.get_default().set_content(
        St.ClipboardType.CLIPBOARD,
        type,
        new GLib.Bytes(bytes)
      );
      invocation.return_value(null);
      return;
    }

    if (methodName === 'ScreenshotFeedback') {
      const [data] = parameters.deepUnpack();
      this._showScreenshotFeedback(Uint8Array.from(data));
      invocation.return_value(null);
      return;
    }

    if (methodName === 'OcrFeedback') {
      this._playOcrSound();
      invocation.return_value(null);
      return;
    }

    if (methodName === 'RememberFocus') {
      this.rememberFocus();
      invocation.return_value(null);
      return;
    }

    if (methodName === 'CaptureRegion') {
      this._captureAndReply('region', invocation);
      return;
    }

    if (methodName === 'CaptureWindow') {
      this._captureAndReply('window', invocation);
      return;
    }

    if (methodName === 'CaptureScreen') {
      this._captureAndReply('screen', invocation);
      return;
    }

    if (methodName === 'CaptureMonitor') {
      this._captureAndReply('monitor', invocation);
      return;
    }

    if (methodName === 'Ping') {
      invocation.return_value(null);
      return;
    }

    if (methodName === 'GetHotkeys') {
      const bindings = KEYBINDINGS.map(name => [
        name,
        this._settings.get_strv(name),
      ]);
      invocation.return_value(new GLib.Variant('(a(sas))', [bindings]));
      return;
    }

    if (methodName === 'SetHotkey') {
      const [name, accelerators] = parameters.deepUnpack();
      if (KEYBINDINGS.includes(name))
        this._settings.set_strv(name, accelerators);
      invocation.return_value(null);
      return;
    }

    if (methodName === 'ResetHotkey') {
      const [name] = parameters.deepUnpack();
      if (KEYBINDINGS.includes(name))
        this._settings.reset(name);
      invocation.return_value(null);
      return;
    }

    if (methodName === 'PauseHotkeys') {
      const [paused] = parameters.deepUnpack();
      const indicator = this._extension._indicator;
      if (paused)
        indicator?.disableKeybindings();
      else
        indicator?.enableKeybindings();
      invocation.return_value(null);
      return;
    }

    if (methodName === 'Debug') {
      const proto = Shell.Screenshot.prototype;
      const info = {
        runtimeDir: GLib.get_user_runtime_dir(),
        focus: global.display.focus_window?.get_wm_class?.() ?? null,
        screenshot: typeof proto.screenshot,
        screenshotPromisified: proto._original_screenshot !== undefined,
        areaPromisified: proto._original_screenshot_area !== undefined,
        windowPromisified: proto._original_screenshot_window !== undefined,
        formats: this._formats().length,
        indicator: Boolean(this._extension._indicator),
      };
      invocation.return_value(
        new GLib.Variant('(s)', [JSON.stringify(info)])
      );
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

  _captureAndReply(mode, invocation) {
    this._captureBytes(mode)
      .then(bytes => {
        invocation.return_value(
          new GLib.Variant('(ay)', [Uint8Array.from(bytes)])
        );
      })
      .catch(error => {
        console.error(`clipshot: capture (${mode}) failed: ${error}`);
        invocation.return_value(new GLib.Variant('(ay)', [new Uint8Array()]));
      });
  }

  _selectArea() {
    return new Promise(resolve => {
      const selector = new AreaSelector(rect => {
        if (this._activeSelector === selector)
          this._activeSelector = null;
        resolve(rect);
      });
      this._activeSelector = selector;
      try {
        selector.start();
      } catch (error) {
        this._activeSelector = null;
        console.error(`clipshot: region selector failed: ${error}`);
        resolve(null);
      }
    });
  }

  /// Cancel an in-progress region selection, e.g. when the app exits or the
  /// extension is disabled while the modal selector is open.
  cancelSelection() {
    const selector = this._activeSelector;
    this._activeSelector = null;
    selector?._finish(null);
  }

  async _captureBytes(mode) {
    if (mode !== 'region') {
      // Let the panel menu close before capturing the desktop/window.
      await new Promise(resolve => {
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
          resolve();
          return GLib.SOURCE_REMOVE;
        });
      });
    }

    let rect = null;
    if (mode === 'region') {
      rect = await this._selectArea();
      if (!rect)
        return new Uint8Array();
    }

    // Mirror the shell's own screenshot service: write to a real file stream,
    // then read it back. A MemoryOutputStream did not reliably receive data
    // from Shell.Screenshot on this build.
    const runtimeDir = GLib.get_user_runtime_dir() ?? GLib.get_tmp_dir();
    const path = GLib.build_filenamev([
      runtimeDir,
      `clipshot-capture-${GLib.uuid_string_random()}.png`,
    ]);
    const file = Gio.File.new_for_path(path);
    let stream = null;

    try {
      stream = file.replace(
        null,
        false,
        Gio.FileCreateFlags.REPLACE_DESTINATION,
        null
      );

      const shooter = new Shell.Screenshot();
      const includeCursor = this._settings.get_boolean('include-cursor');

      if (mode === 'region') {
        await shooter.screenshot_area(
          rect.x,
          rect.y,
          rect.width,
          rect.height,
          stream
        );
      } else if (mode === 'window') {
        await shooter.screenshot_window(
          this._settings.get_boolean('include-window-frame'),
          includeCursor,
          stream
        );
      } else if (mode === 'screen') {
        await shooter.screenshot(includeCursor, stream);
      } else if (mode === 'monitor') {
        const index = global.display.get_current_monitor();
        const geometry = global.display.get_monitor_geometry(index);
        await shooter.screenshot_area(
          geometry.x,
          geometry.y,
          geometry.width,
          geometry.height,
          stream
        );
      }

      try {
        stream.close(null);
      } catch {
        // Shell.Screenshot may already have closed it.
      }
      stream = null;

      const [ok, contents] = file.load_contents(null);
      if (!ok)
        throw new Error('failed to read capture file');

      console.log(`clipshot: capture ${mode} produced ${contents.length} bytes`);
      return contents;
    } finally {
      if (stream) {
        try {
          stream.close(null);
        } catch {
          // ignore
        }
      }
      try {
        file.delete(null);
      } catch {
        // ignore
      }
    }
  }

  _setClipboardText(text) {
    // Arm the ignore before setting: owner-changed may fire synchronously.
    this._ignoreUntil = Date.now() + 1_000;
    St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
  }

  _schedulePaste() {
    console.log(
      `clipshot: paste scheduled, target=${this._targetWindow?.get_wm_class?.() ?? 'none'}`
    );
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
    // GNOME reports the manager as org.clipshot.App, not "clipshot".
    const isSelf = wmClass === 'org.clipshot.app' || wmClass.includes('clipshot');
    if (!focus || isSelf) {
      // The GTK popup did not relinquish focus; do not paste into ourselves.
      console.log(`clipshot: paste aborted, focus=${wmClass || 'none'}`);
      return;
    }

    try {
      if (!this._virtualKeyboard) {
        this._virtualKeyboard = global.stage.context
          .get_backend()
          .get_default_seat()
          .create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
      }
    } catch (error) {
      console.error(`clipshot: virtual keyboard failed: ${error}`);
      return;
    }

    // A D-Bus-triggered paste has no current event; use the monotonic clock
    // (microseconds, same epoch Clutter expects) instead of a zero timestamp.
    const time = GLib.get_monotonic_time();
    const shortcut = this._settings.get_string('paste-shortcut');
    console.log(
      `clipshot: injecting ${shortcut} into ${wmClass} at ${time}`
    );

    if (shortcut === 'ctrl+v') {
      // Linux keycodes: KEY_LEFTCTRL=29, KEY_V=47. Keycodes are more reliable
      // through a virtual device than keyvals on this Shell build.
      this._virtualKeyboard.notify_key(time, 29, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_key(time, 47, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_key(time, 47, Clutter.KeyState.RELEASED);
      this._virtualKeyboard.notify_key(time, 29, Clutter.KeyState.RELEASED);
    } else {
      // Default: Shift+Insert (works in terminals, GTK and Qt).
      this._virtualKeyboard.notify_key(time, 42, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_key(time, 110, Clutter.KeyState.PRESSED);
      this._virtualKeyboard.notify_key(time, 110, Clutter.KeyState.RELEASED);
      this._virtualKeyboard.notify_key(time, 42, Clutter.KeyState.RELEASED);
    }
  }
}

const ClipshotIndicator = GObject.registerClass(
class ClipshotIndicator extends PanelMenu.Button {
  _init(extension) {
    super._init(0.0, 'clipshot', false);

    this._extension = extension;
    this._settings = extension.getSettings();
    this._keybindingsEnabled = false;

    this.add_style_class_name('clipshot-panel-button');
    this.set_x_align(Clutter.ActorAlign.CENTER);
    this.set_y_align(Clutter.ActorAlign.FILL);
    this.set_y_expand(true);
    const icon = new St.Icon({
      icon_name: 'org.clipshot.App-symbolic',
      style_class: 'system-status-icon clipshot-panel-icon',
    });
    icon.set_x_align(Clutter.ActorAlign.CENTER);
    icon.set_y_align(Clutter.ActorAlign.CENTER);
    this.add_child(icon);

    this._buildMenu();
  }

  _buildMenu() {
    this._addItem(_('Screenshot region'), () => this._capture('Capture'));
    this._addItem(_('Screenshot window'), () => this._capture('CaptureWindow'));
    this._addItem(_('Screenshot monitor'), () => this._capture('CaptureMonitor'));
    this._addItem(_('OCR region'), () => this._ocr());

    this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
    this._addItem(_('Clipboard Manager'), () => this._showHistory());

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
    this._closeMenus();
    this._extension._clipboardService?.rememberFocus();
    this._callApp('ShowHistory');
  }

  _capture(method) {
    // A region selection works over an open panel menu and should not close
    // it; window/monitor captures would include the menu, so close it first.
    if (method !== 'Capture')
      this._closeMenus();
    // Interactive selection can take a while; do not use the short default.
    this._callApp(method, null, 120_000);
  }

  _ocr() {
    // OCR may target text inside quick settings or the notification popover.
    // Keep the menu open; the region selector runs above it.
    this._callApp('OcrRegion', null, 120_000);
  }

  _closeMenus() {
    // Window/monitor captures and the manager window need the menu gone:
    // its modal grab and pixels would otherwise interfere.
    const menu = Main.panel.menuManager?.activeMenu;
    if (menu?.isOpen)
      menu.close(BoxPointer.PopupAnimation.NONE);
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
        Shell.ActionMode.NORMAL |
          Shell.ActionMode.OVERVIEW |
          Shell.ActionMode.POPUP,
        callback
      );
    };

    add('history-hotkey', () => this._showHistory());
    add('capture-region-hotkey', () => this._capture('Capture'));
    add('capture-window-hotkey', () => this._capture('CaptureWindow'));
    add('capture-monitor-hotkey', () => this._capture('CaptureMonitor'));
    add('ocr-region-hotkey', () => this._ocr());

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

    this._indicator = null;
    // The panel button lives as long as the resident app does. Watching the
    // bus name removes it on Quit (or a crash) and brings it back when the
    // service or the desktop entry starts the app again.
    this._appWatchId = Gio.bus_watch_name(
      Gio.BusType.SESSION,
      APP_BUS,
      Gio.BusNameWatcherFlags.NONE,
      () => this._addIndicator(),
      () => this._removeIndicator()
    );
  }

  _addIndicator() {
    if (this._indicator)
      return;

    const indicator = new ClipshotIndicator(this);
    // The panel can dispose its actors first during logout; keep our handle in
    // sync so the bus-watch callback does not touch a destroyed object.
    indicator.connect('destroy', () => {
      if (this._indicator === indicator)
        this._indicator = null;
    });

    this._indicator = indicator;
    Main.panel.addToStatusArea(this.uuid, indicator, 1, 'right');
    indicator.enableKeybindings();
  }

  _removeIndicator() {
    // If the app dies while a region selector is open, close the modal so the
    // desktop does not stay captured by an orphaned overlay.
    this._clipboardService?.cancelSelection();

    const indicator = this._indicator;
    this._indicator = null;
    if (!indicator)
      return;

    try {
      indicator.destroy();
    } catch (error) {
      // On logout the panel can be disposed before the bus watch fires.
      console.debug(`clipshot: indicator already disposed: ${error.message}`);
    }
  }

  disable() {
    if (this._appWatchId) {
      Gio.bus_unwatch_name(this._appWatchId);
      this._appWatchId = 0;
    }

    this._removeIndicator();

    this._clipboardService?.disable();
    this._clipboardService = null;
  }
}
