use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::glib;
use tokio::sync::mpsc::UnboundedReceiver;

use clipshot::db::{Db, Item};
use clipshot::dbus::{AppHandle, EmbeddingState, SettingsEvent, UiCommand};
use clipshot::image_edit::{
    clipboard_image, fit_zoom, normalize_save_path, save_image_file, source_crop_rect, CropRect,
};
use clipshot::secrets::{normalize_excluded_apps, FilterKind};
use clipshot::settings::{HealthReport, HotkeyBinding, SettingsSnapshot};
use clipshot::vlm::ImageAction;

const LIMIT: u32 = 100;
const IMAGE_ROW_PREVIEW_LINES: i32 = 5;
const IMAGE_ROW_PREVIEW_CHARS: usize = 320;
const TEXT_ROW_PREVIEW_LINES: i32 = 2;
const TEXT_ROW_PREVIEW_CHARS: usize = 600;

const VLM_ACTIONS: [(&str, &str, ImageAction); 6] = [
    ("vlm-markdown", "Copy as Markdown", ImageAction::Markdown),
    ("vlm-code", "Copy as code", ImageAction::Code),
    ("vlm-latex", "Copy as LaTeX", ImageAction::Latex),
    ("vlm-json", "Copy as JSON", ImageAction::Json),
    ("vlm-read", "Read text again", ImageAction::ReadText),
    ("vlm-describe", "Describe image", ImageAction::Describe),
];

const HOTKEY_ACTIONS: [(&str, &str); 5] = [
    ("history-hotkey", "Clipboard manager"),
    ("capture-region-hotkey", "Screenshot region"),
    ("capture-window-hotkey", "Screenshot window"),
    ("capture-monitor-hotkey", "Screenshot monitor"),
    ("ocr-region-hotkey", "OCR region"),
];

const FILTER_ROWS: [(FilterKind, &str, &str); 6] = [
    (
        FilterKind::ExcludedApps,
        "Filter excluded applications",
        "Skip items copied from the applications listed below",
    ),
    (
        FilterKind::ApiKeys,
        "API keys",
        "Detect common cloud and developer API-key formats",
    ),
    (
        FilterKind::PemKeys,
        "Private-key blocks",
        "Detect PEM private-key headers",
    ),
    (
        FilterKind::Jwts,
        "JSON Web Tokens",
        "Detect three-part JWT-looking strings",
    ),
    (
        FilterKind::PasswordAssignments,
        "Password assignments",
        "Detect password: … and api_key=… style assignments",
    ),
    (
        FilterKind::CardNumbers,
        "Payment card numbers",
        "Detect 13–19 digit Luhn-valid card numbers",
    ),
];

const CSS: &str = r#"
.clipshot-list {
  background-color: transparent;
  background-image: none;
  padding: 2px 0;
}
.clipshot-list > row {
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  border-radius: 12px;
  margin: 2px 0;
  padding: 0;
  transition: background-color 120ms ease-out;
}
.clipshot-list > row:hover {
  background-image: none;
  background-color: alpha(@theme_fg_color, 0.045);
}
.clipshot-list > row:selected {
  background-image: none;
  background-color: alpha(@accent_color, 0.16);
  color: @theme_fg_color;
  box-shadow: none;
}
.clipshot-list > row:selected:hover {
  background-image: none;
  background-color: alpha(@accent_color, 0.22);
  color: @theme_fg_color;
}
.clipshot-list > row.clipshot-selected {
  background-image: none;
  background-color: alpha(@accent_color, 0.18);
  color: @theme_fg_color;
  box-shadow: none;
}
.clipshot-list > row.clipshot-selected:hover {
  background-image: none;
  background-color: alpha(@accent_color, 0.24);
  color: @theme_fg_color;
}
.clipshot-type-icon {
  background-color: alpha(@accent_color, 0.14);
  border-radius: 10px;
  color: @accent_color;
}
.clipshot-thumb {
  border-radius: 9px;
  border: 1px solid alpha(@borders, 0.9);
  background-color: alpha(@theme_fg_color, 0.04);
}
button.clipshot-filter {
  border-radius: 999px;
  padding: 4px 14px;
  background-image: none;
  background-color: transparent;
  box-shadow: none;
  transition: background-color 120ms ease-out;
}
button.clipshot-filter:hover {
  background-image: none;
  background-color: alpha(@theme_fg_color, 0.06);
}
button.clipshot-filter:checked {
  background-image: none;
  background-color: alpha(@accent_color, 0.20);
  color: @accent_color;
  box-shadow: none;
}
button.clipshot-filter:checked:hover {
  background-image: none;
  background-color: alpha(@accent_color, 0.20);
}
button.clipshot-filter.clipshot-active {
  background-image: none;
  background-color: alpha(@accent_color, 0.20);
  color: @accent_color;
  box-shadow: none;
}
button.clipshot-filter.clipshot-active:hover {
  background-image: none;
  background-color: alpha(@accent_color, 0.24);
}
.clipshot-row-title {
  font-weight: 500;
  color: @theme_fg_color;
}
.clipshot-meta {
  color: alpha(@theme_fg_color, 0.64);
}
.clipshot-pinned {
  color: @accent_color;
}
.clipshot-index-status {
  color: alpha(@theme_fg_color, 0.62);
}
.clipshot-index-warning {
  color: @warning_color;
}
.clipshot-described {
  color: @accent_color;
}
.clipshot-info-mono subtitle {
  font-family: monospace;
}
.clipshot-row-menu {
  color: @theme_fg_color;
  opacity: 0.55;
  transition: opacity 120ms ease-out;
}
row:hover .clipshot-row-menu,
row:selected .clipshot-row-menu {
  opacity: 1;
}
.clipshot-footer {
  border-top: 1px solid alpha(@borders, 0.7);
}
.clipshot-selection-bar {
  background-color: alpha(@accent_color, 0.10);
  border-top: 1px solid alpha(@borders, 0.9);
  padding-top: 4px;
  padding-bottom: 4px;
}
.clipshot-selection-label {
  font-weight: 600;
}
.clipshot-preview {
  background-color: #151517;
}
.clipshot-image-toolbar {
  background-color: alpha(@headerbar_bg_color, 0.86);
  border: 1px solid alpha(@borders, 0.8);
  border-radius: 999px;
  padding: 4px 8px;
}
.clipshot-zoom-label {
  min-width: 48px;
  font-feature-settings: "tnum";
}
.clipshot-crop-selection {
  border: 2px solid @accent_color;
  background-color: alpha(@accent_color, 0.16);
}
.clipshot-preview-text {
  font-size: 1.05em;
}
.clipshot-preview-mono {
  font-family: monospace;
}

.clipshot-status image {
  -gtk-icon-size: 48px;
  min-width: 48px;
  min-height: 48px;
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Text,
    Images,
    Pinned,
}

impl Filter {
    fn kind(self) -> Option<&'static str> {
        match self {
            Self::Text => Some("text"),
            Self::Images => Some("image"),
            Self::All | Self::Pinned => None,
        }
    }

    fn pinned_only(self) -> bool {
        matches!(self, Self::Pinned)
    }

    fn matches(self, item: &Item) -> bool {
        match self {
            Self::All => true,
            Self::Text => item.kind == "text",
            Self::Images => item.kind == "image",
            Self::Pinned => item.pinned,
        }
    }
}

struct Ui {
    window: adw::ApplicationWindow,
    nav: adw::NavigationView,
    search: gtk::SearchEntry,
    list: gtk::ListBox,
    scrolled: gtk::ScrolledWindow,
    stack: gtk::Stack,
    empty: adw::StatusPage,
    count: gtk::Label,
    hint: gtk::Label,
    selection_bar: gtk::Box,
    selection_label: gtk::Label,
    selection_copy: gtk::Button,
    selection_pin: gtk::Button,
    selection_forget: gtk::Button,
    spinner: gtk::Spinner,
    banner: adw::Banner,
    pause_button: gtk::Button,
    toast: adw::ToastOverlay,
    filter_all: gtk::ToggleButton,
    filter_text: gtk::ToggleButton,
    filter_images: gtk::ToggleButton,
    filter_pinned: gtk::ToggleButton,
    items: RefCell<Vec<Item>>,
    embedding_badges: RefCell<HashMap<i64, EmbeddingBadge>>,
    described_badges: RefCell<HashMap<i64, gtk::Box>>,
    thumbnails: RefCell<HashMap<i64, ThumbCacheEntry>>,
    search_timer: RefCell<Option<glib::SourceId>>,
    generation: Cell<u64>,
    filter: Cell<Filter>,
    paused: Cell<bool>,
    search_pending: Cell<bool>,
    suppress_activation: Cell<bool>,
    selection_anchor: Cell<Option<i64>>,
    pending_click: Cell<Option<PendingClick>>,
    settings_page: RefCell<Option<adw::NavigationPage>>,
    settings: RefCell<Option<SettingsWidgets>>,
    reindex_active: Cell<bool>,
    settings_idle_loading: Cell<bool>,
    privacy_loading: Cell<bool>,
    privacy_local_change: Cell<bool>,
    hotkeys: RefCell<Vec<HotkeyBinding>>,
    hotkey_recording: RefCell<Option<String>>,
    vlm_busy: Cell<bool>,
    vlm_loading: Cell<bool>,
    preview_generation: Cell<u64>,
    db: Arc<Db>,
    handle: AppHandle,
}

#[derive(Clone)]
struct EmbeddingBadge {
    container: gtk::Box,
    spinner: gtk::Spinner,
    label: gtk::Label,
}

#[derive(Clone, Copy)]
struct PendingClick {
    item_id: i64,
    ctrl: bool,
    shift: bool,
}

/// Decoded thumbnail textures keyed by item id. The fingerprint detects a
/// refreshed thumbnail without keeping the full bytes around.
struct ThumbCacheEntry {
    fingerprint: (usize, u64),
    texture: gtk::gdk::Texture,
}

#[derive(Clone)]
struct SettingsWidgets {
    toast: adw::ToastOverlay,
    db_summary: adw::ActionRow,
    db_storage: adw::ActionRow,
    db_integrity: adw::ActionRow,
    db_integrity_button: gtk::Button,
    db_embeddings: adw::ActionRow,
    db_reindex_button: gtk::Button,
    db_maintenance: adw::ActionRow,
    privacy_filters: HashMap<FilterKind, adw::SwitchRow>,
    privacy_excluded: adw::EntryRow,
    hotkeys: HashMap<String, HotkeyRowWidgets>,
    hotkey_system: adw::ActionRow,
    llama_runtime: adw::ActionRow,
    llama_model: adw::ActionRow,
    llama_mmproj: adw::ActionRow,
    llama_server: adw::ActionRow,
    llama_idle: adw::SpinRow,
    llama_restart_button: gtk::Button,
    llama_stop_button: gtk::Button,
    vlm_model: adw::ActionRow,
    vlm_server: adw::ActionRow,
    vlm_actions: adw::SwitchRow,
    vlm_captions: adw::SwitchRow,
    vlm_caption_all: adw::SwitchRow,
    vlm_metadata: adw::ActionRow,
    vlm_idle: adw::SpinRow,
    vlm_restart_button: gtk::Button,
    vlm_stop_button: gtk::Button,
    vlm_generate_button: gtk::Button,
    vlm_clear_button: gtk::Button,
}

#[derive(Clone)]
struct HotkeyRowWidgets {
    row: adw::ActionRow,
    value: gtk::Label,
    edit: gtk::Button,
    reset: gtk::Button,
}

#[derive(Clone)]
struct SystemBinding {
    label: String,
    accelerator: String,
}

pub fn build(
    app: &adw::Application,
    mut receiver: UnboundedReceiver<UiCommand>,
    handle: AppHandle,
    start_hidden: bool,
) {
    install_css();
    gtk::Window::set_default_icon_name(clipshot::APP_ID);

    let db = handle.db().clone();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Clipboard")
        .default_width(760)
        .default_height(600)
        .build();
    window.set_icon_name(Some(clipshot::APP_ID));
    window.set_hide_on_close(true);
    window.set_size_request(560, 380);

    let header = adw::HeaderBar::new();
    let title = adw::WindowTitle::new("Clipboard", "");
    header.set_title_widget(Some(&title));

    let pause_button = gtk::Button::builder()
        .icon_name("media-playback-pause-symbolic")
        .tooltip_text("Pause recording")
        .build();
    pause_button.add_css_class("flat");
    header.pack_end(&pause_button);

    let menu = gtk::gio::Menu::new();
    let app_section = gtk::gio::Menu::new();
    app_section.append(Some("Settings"), Some("win.settings"));
    menu.append_section(None, &app_section);
    let quit_section = gtk::gio::Menu::new();
    quit_section.append(Some("Quit clipshot"), Some("win.quit"));
    menu.append_section(None, &quit_section);
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .tooltip_text("Main menu")
        .build();
    menu_button.add_css_class("flat");
    header.pack_start(&menu_button);

    let banner = adw::Banner::new("Clipboard recording is paused");
    banner.set_button_label(Some("Resume"));
    banner.set_revealed(false);

    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search text and images")
        .hexpand(true)
        .build();
    search.add_css_class("clipshot-search");

    let search_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
    search_wrap.set_margin_top(12);
    search_wrap.set_margin_start(14);
    search_wrap.set_margin_end(14);
    search_wrap.set_margin_bottom(8);
    search_wrap.append(&search);

    let filters = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    filters.set_margin_start(14);
    filters.set_margin_end(14);
    filters.set_margin_bottom(8);

    let filter_all = chip("All");
    let filter_text = chip("Text");
    let filter_images = chip("Images");
    let filter_pinned = chip("Pinned");
    filter_text.set_group(Some(&filter_all));
    filter_images.set_group(Some(&filter_all));
    filter_pinned.set_group(Some(&filter_all));
    filter_all.set_active(true);
    filters.append(&filter_all);
    filters.append(&filter_text);
    filters.append(&filter_images);
    filters.append(&filter_pinned);

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Multiple)
        .show_separators(false)
        .build();
    list.add_css_class("clipshot-list");

    let scrolled = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list)
        .build();
    scrolled.set_margin_start(12);
    scrolled.set_margin_end(12);
    scrolled.set_margin_bottom(8);

    let empty = adw::StatusPage::new();
    empty.set_vexpand(true);
    empty.set_hexpand(true);
    empty.add_css_class("clipshot-status");

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_transition_duration(120);
    stack.set_vexpand(true);
    stack.add_named(&scrolled, Some("list"));
    stack.add_named(&empty, Some("empty"));

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.add_css_class("clipshot-footer");
    footer.set_margin_start(14);
    footer.set_margin_end(14);
    footer.set_margin_top(6);
    footer.set_margin_bottom(8);

    let spinner = gtk::Spinner::new();
    spinner.set_visible(false);
    spinner.set_valign(gtk::Align::Center);

    let count = gtk::Label::new(None);
    count.set_xalign(0.0);
    count.set_hexpand(true);
    count.add_css_class("caption");
    count.add_css_class("dim-label");

    let hint = gtk::Label::new(Some("↑↓ select · Enter paste · Ctrl+P pin"));
    hint.set_xalign(1.0);
    hint.add_css_class("caption");
    hint.add_css_class("dim-label");

    footer.append(&spinner);
    footer.append(&count);
    footer.append(&hint);

    let selection_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    selection_bar.add_css_class("clipshot-selection-bar");
    selection_bar.set_margin_start(14);
    selection_bar.set_margin_end(14);
    selection_bar.set_visible(false);

    let selection_label = gtk::Label::new(None);
    selection_label.set_xalign(0.0);
    selection_label.set_hexpand(true);
    selection_label.add_css_class("caption");
    selection_label.add_css_class("clipshot-selection-label");

    let selection_copy = gtk::Button::with_label("Copy");
    selection_copy.add_css_class("flat");
    let selection_pin = gtk::Button::with_label("Pin");
    selection_pin.add_css_class("flat");
    let selection_forget = gtk::Button::with_label("Forget");
    selection_forget.add_css_class("destructive-action");

    selection_bar.append(&selection_label);
    selection_bar.append(&selection_copy);
    selection_bar.append(&selection_pin);
    selection_bar.append(&selection_forget);

    let main_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_box.append(&banner);
    main_box.append(&search_wrap);
    main_box.append(&filters);
    main_box.append(&stack);
    main_box.append(&selection_bar);
    main_box.append(&footer);

    let toast = adw::ToastOverlay::new();
    toast.set_child(Some(&main_box));

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&toast));

    let nav = adw::NavigationView::new();
    let main_page = adw::NavigationPage::builder()
        .tag("main")
        .title("Clipboard")
        .child(&toolbar)
        .build();
    nav.add(&main_page);
    window.set_content(Some(&nav));

    let ui = Rc::new(Ui {
        window: window.clone(),
        nav,
        search,
        list,
        scrolled,
        stack,
        empty,
        count,
        hint,
        selection_bar,
        selection_label,
        selection_copy,
        selection_pin,
        selection_forget,
        spinner,
        banner,
        pause_button,
        toast,
        filter_all,
        filter_text,
        filter_images,
        filter_pinned,
        items: RefCell::new(Vec::new()),
        embedding_badges: RefCell::new(HashMap::new()),
        described_badges: RefCell::new(HashMap::new()),
        thumbnails: RefCell::new(HashMap::new()),
        search_timer: RefCell::new(None),
        generation: Cell::new(0),
        filter: Cell::new(Filter::All),
        paused: Cell::new(handle.paused()),
        search_pending: Cell::new(false),
        suppress_activation: Cell::new(false),
        selection_anchor: Cell::new(None),
        pending_click: Cell::new(None),
        settings_page: RefCell::new(None),
        settings: RefCell::new(None),
        reindex_active: Cell::new(false),
        settings_idle_loading: Cell::new(false),
        privacy_loading: Cell::new(false),
        privacy_local_change: Cell::new(false),
        hotkeys: RefCell::new(Vec::new()),
        hotkey_recording: RefCell::new(None),
        vlm_busy: Cell::new(false),
        vlm_loading: Cell::new(false),
        preview_generation: Cell::new(0),
        db,
        handle,
    });

    ui.bind_events();
    {
        let weak = Rc::downgrade(&ui);
        ui.nav.connect_popped(move |_nav, page| {
            if page.tag().as_deref() == Some("settings") {
                if let Some(ui) = weak.upgrade() {
                    ui.cancel_hotkey_record();
                }
            }
        });
    }
    ui.update_filter_styles();
    ui.update_pause_controls();
    ui.refresh_view(true);

    let app_for_commands = app.clone();
    let ui_for_commands = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        while let Some(command) = receiver.recv().await {
            match command {
                UiCommand::ShowHistory(query) => {
                    if let Some(query) = query {
                        if ui_for_commands.search.text().as_str() != query {
                            ui_for_commands.search.set_text(&query);
                        } else {
                            ui_for_commands.refresh_view(true);
                        }
                    } else {
                        ui_for_commands.refresh_view(true);
                    }
                    ui_for_commands.present_history();
                }
                UiCommand::Capture(_) | UiCommand::OcrRegion => {
                    ui_for_commands.window.set_visible(false);
                }
                UiCommand::SetPaused(paused) => ui_for_commands.apply_paused(paused),
                UiCommand::SetPinned(id, pinned) => {
                    if let Ok(id) = id.parse::<i64>() {
                        if let Err(error) = ui_for_commands.db.set_pinned(id, pinned) {
                            eprintln!("clipshot: set_pinned failed: {error}");
                        }
                    }
                    ui_for_commands.refresh(false);
                }
                UiCommand::Forget(id) => {
                    if let Ok(id) = id.parse::<i64>() {
                        if let Err(error) = ui_for_commands.handle.forget(id) {
                            eprintln!("clipshot: forget failed: {error}");
                        }
                    }
                    ui_for_commands.refresh(false);
                }
                UiCommand::Refresh => ui_for_commands.refresh(false),
                UiCommand::SearchResults { generation, items } => {
                    if generation == ui_for_commands.generation.get() {
                        ui_for_commands.stop_search_indicator();
                        ui_for_commands.populate(items, false);
                    }
                }
                UiCommand::SearchFailed { generation } => {
                    if generation == ui_for_commands.generation.get() {
                        ui_for_commands.stop_search_indicator();
                    }
                }
                UiCommand::EmbeddingChanged { id, state } => {
                    let badge = ui_for_commands.embedding_badges.borrow().get(&id).cloned();
                    if let Some(badge) = badge {
                        set_embedding_badge(&badge, state);
                    }
                    ui_for_commands.sync_activity_indicator();
                }
                UiCommand::VlmResult { item, action, text } => {
                    ui_for_commands.vlm_busy.set(false);
                    ui_for_commands.show_vlm_result(&item, action, &text);
                }
                UiCommand::VlmFailed {
                    id: _,
                    action,
                    message,
                } => {
                    ui_for_commands.vlm_busy.set(false);
                    ui_for_commands.show_toast(format!("{} failed: {message}", action.label()));
                }
                UiCommand::CaptionIndexed { id } => {
                    if let Some(badge) = ui_for_commands.described_badges.borrow().get(&id).cloned()
                    {
                        badge.set_visible(true);
                    }
                    if let Some(item) = ui_for_commands
                        .items
                        .borrow_mut()
                        .iter_mut()
                        .find(|item| item.id == id)
                    {
                        item.described = true;
                    }
                }
                UiCommand::Toast(text) => ui_for_commands.show_toast(text),
                UiCommand::Settings(event) => ui_for_commands.handle_settings_event(event),
                UiCommand::Quit => {
                    app_for_commands.quit();
                    break;
                }
            }
        }
    });

    if !start_hidden {
        ui.present_history();
    }
}

impl Ui {
    fn bind_events(self: &Rc<Self>) {
        {
            let weak = Rc::downgrade(self);
            self.search.connect_search_changed(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.refresh_view(true);
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.search.connect_activate(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.activate_selected();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.list.connect_row_activated(move |_, row| {
                if let Some(ui) = weak.upgrade() {
                    if ui.suppress_activation.replace(false) {
                        return;
                    }
                    if ui.selected_items().len() > 1 {
                        ui.select_only_row(row);
                    }
                    let index = row.index();
                    if index >= 0 {
                        if let Some(item) = ui.items.borrow().get(index as usize).cloned() {
                            ui.activate_item(item);
                        }
                    }
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.list.connect_selected_rows_changed(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.update_hint_text();
                    ui.update_selection_styles();
                    ui.update_selection_actions();
                }
            });
        }

        {
            let weak_press = Rc::downgrade(self);
            let weak_release = Rc::downgrade(self);
            let gesture = gtk::GestureClick::new();
            gesture.set_button(1);
            gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
            gesture.connect_pressed(move |gesture, _n_press, _x, y| {
                let Some(ui) = weak_press.upgrade() else {
                    return;
                };
                let state = gesture.current_event_state();
                let ctrl = state.contains(gtk::gdk::ModifierType::CONTROL_MASK);
                let shift = state.contains(gtk::gdk::ModifierType::SHIFT_MASK);
                let extend = ctrl || shift;
                // GTK only applies Ctrl/Shift selection when single-click
                // activation is off; it also activates on Ctrl+click otherwise.
                ui.list.set_activate_on_single_click(!extend);
                ui.suppress_activation.set(extend);
                ui.pending_click
                    .set(ui.clicked_item_id(y).map(|item_id| PendingClick {
                        item_id,
                        ctrl,
                        shift,
                    }));
                if !extend && ui.list.row_at_y(y as i32).is_none() {
                    ui.list.unselect_all();
                }
            });
            gesture.connect_released(move |_gesture, _n_press, _x, _y| {
                let Some(ui) = weak_release.upgrade() else {
                    return;
                };
                let Some(click) = ui.pending_click.take() else {
                    ui.suppress_activation.set(false);
                    return;
                };
                // GTK's internal Shift anchor is not updated by Ctrl+click.
                // Track our own anchor so Shift extends from the row the user
                // last clicked instead of row 1.
                if click.shift {
                    let anchor = ui.selection_anchor.get();
                    let weak = Rc::downgrade(&ui);
                    glib::idle_add_local_once(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.apply_shift_selection(anchor, click.item_id);
                            ui.suppress_activation.set(false);
                        }
                    });
                } else {
                    ui.selection_anchor.set(Some(click.item_id));
                    if click.ctrl {
                        let weak = Rc::downgrade(&ui);
                        glib::idle_add_local_once(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.suppress_activation.set(false);
                            }
                        });
                    }
                }
            });
            self.list.add_controller(gesture);
        }

        for (button, filter) in [
            (&self.filter_all, Filter::All),
            (&self.filter_text, Filter::Text),
            (&self.filter_images, Filter::Images),
            (&self.filter_pinned, Filter::Pinned),
        ] {
            let weak = Rc::downgrade(self);
            button.connect_toggled(move |button| {
                if button.is_active() {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_filter(filter);
                    }
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.pause_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.toggle_pause();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.banner.connect_button_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.apply_paused(false);
                    ui.handle.set_paused(false);
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.selection_copy.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.copy_selected_text();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.selection_pin.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.toggle_selected_pin();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.selection_forget.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.forget_selected();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            let controller = gtk::EventControllerKey::new();
            controller.set_propagation_phase(gtk::PropagationPhase::Capture);
            controller.connect_key_pressed(move |_, key, _, modifiers| {
                let Some(ui) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let ctrl = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
                let lower = key.to_lower();
                let main = ui.on_main_page();

                let recording = ui.hotkey_recording.borrow().clone();
                if let Some(name) = recording {
                    if key == gtk::gdk::Key::Escape {
                        ui.cancel_hotkey_record();
                    } else if key == gtk::gdk::Key::BackSpace || key == gtk::gdk::Key::Delete {
                        ui.commit_hotkey(&name, Vec::new());
                    } else if matches!(
                        key,
                        gtk::gdk::Key::Control_L
                            | gtk::gdk::Key::Control_R
                            | gtk::gdk::Key::Shift_L
                            | gtk::gdk::Key::Shift_R
                            | gtk::gdk::Key::Alt_L
                            | gtk::gdk::Key::Alt_R
                            | gtk::gdk::Key::Super_L
                            | gtk::gdk::Key::Super_R
                            | gtk::gdk::Key::Meta_L
                            | gtk::gdk::Key::Meta_R
                    ) {
                        // Wait for the non-modifier key.
                    } else {
                        let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
                        if gtk::accelerator_valid(key, modifiers) {
                            let bare = key == gtk::gdk::Key::Print
                                || matches!(
                                    key,
                                    gtk::gdk::Key::F1
                                        | gtk::gdk::Key::F2
                                        | gtk::gdk::Key::F3
                                        | gtk::gdk::Key::F4
                                        | gtk::gdk::Key::F5
                                        | gtk::gdk::Key::F6
                                        | gtk::gdk::Key::F7
                                        | gtk::gdk::Key::F8
                                        | gtk::gdk::Key::F9
                                        | gtk::gdk::Key::F10
                                        | gtk::gdk::Key::F11
                                        | gtk::gdk::Key::F12
                                );
                            let has_modifier = !modifiers.is_empty();
                            if bare || has_modifier {
                                let accelerator = gtk::accelerator_name(key, modifiers).to_string();
                                ui.commit_hotkey(&name, vec![accelerator]);
                            } else {
                                ui.hotkey_message(
                                    "Use Shift, Ctrl, Alt or Super plus a key, or a function key",
                                    true,
                                );
                            }
                        }
                    }
                    return glib::Propagation::Stop;
                }

                if key == gtk::gdk::Key::Escape {
                    if main {
                        if ui.selected_items().len() > 1 {
                            ui.unselect_all_items();
                        } else {
                            ui.window.set_visible(false);
                        }
                    } else {
                        ui.pop_subpage();
                    }
                    return glib::Propagation::Stop;
                }
                if !main {
                    return glib::Propagation::Proceed;
                }
                if ctrl && key == gtk::gdk::Key::comma {
                    ui.show_settings();
                    return glib::Propagation::Stop;
                }
                if ctrl && lower == gtk::gdk::Key::a {
                    // Let the search entry keep Ctrl+A when it has text to select.
                    if ui.search.has_focus() && !ui.search.text().is_empty() {
                        return glib::Propagation::Proceed;
                    }
                    ui.select_all_items();
                    return glib::Propagation::Stop;
                }
                if key == gtk::gdk::Key::Up {
                    ui.move_selection(-1);
                    return glib::Propagation::Stop;
                }
                if key == gtk::gdk::Key::Down {
                    ui.move_selection(1);
                    return glib::Propagation::Stop;
                }
                if key == gtk::gdk::Key::Return || key == gtk::gdk::Key::KP_Enter {
                    ui.activate_selected();
                    return glib::Propagation::Stop;
                }
                if ctrl && lower == gtk::gdk::Key::p {
                    ui.toggle_selected_pin();
                    return glib::Propagation::Stop;
                }
                if ctrl && lower == gtk::gdk::Key::f {
                    ui.search.grab_focus();
                    ui.search.select_region(0, -1);
                    return glib::Propagation::Stop;
                }
                if key == gtk::gdk::Key::Delete
                    && (ctrl || ui.list.has_focus() || ui.search.text().trim().is_empty())
                {
                    ui.forget_selected();
                    return glib::Propagation::Stop;
                }

                glib::Propagation::Proceed
            });
            self.window.add_controller(controller);
        }

        {
            let weak = Rc::downgrade(self);
            let controller = gtk::EventControllerKey::new();
            controller.connect_key_pressed(move |_, key, _, _| {
                let Some(ui) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if key == gtk::gdk::Key::Delete || key == gtk::gdk::Key::BackSpace {
                    ui.forget_selected();
                    glib::Propagation::Stop
                } else if key == gtk::gdk::Key::space {
                    ui.preview_selected();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            self.list.add_controller(controller);
        }

        {
            let weak = Rc::downgrade(self);
            self.window.connect_close_request(move |window| {
                if let Some(ui) = weak.upgrade() {
                    ui.cancel_hotkey_record();
                    ui.cancel_search_timer();
                }
                window.set_visible(false);
                glib::Propagation::Stop
            });
        }

        let actions = gtk::gio::SimpleActionGroup::new();

        let settings = gtk::gio::SimpleAction::new("settings", None);
        {
            let weak = Rc::downgrade(self);
            settings.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.show_settings();
                }
            });
        }
        actions.add_action(&settings);

        let quit = gtk::gio::SimpleAction::new("quit", None);
        {
            let handle = self.handle.clone();
            quit.connect_activate(move |_, _| handle.quit());
        }
        actions.add_action(&quit);

        self.window.insert_action_group("win", Some(&actions));
    }

    fn present_history(self: &Rc<Self>) {
        self.close_subpage();
        self.window.present();
        self.search.grab_focus();
        self.search.select_region(0, -1);
        self.scroll_top();
    }

    fn scroll_top(&self) {
        self.scrolled.vadjustment().set_value(0.0);
    }

    fn refresh_view(self: &Rc<Self>, select_first: bool) {
        let next = self.generation.get().wrapping_add(1);
        self.generation.set(next);

        let query = self.search.text();
        if query.trim().is_empty() {
            self.stop_search_indicator();
        } else {
            self.start_search_indicator();
        }

        self.refresh(select_first);
        self.cancel_search_timer();

        if !query.trim().is_empty() {
            let filter = self.filter.get();
            let query = query.to_string();
            let weak = Rc::downgrade(self);
            // Debounce the semantic query so typing does not queue one model
            // embedding per keystroke. Local FTS results are already visible.
            let timer = glib::timeout_add_local(std::time::Duration::from_millis(140), move || {
                let Some(ui) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                ui.search_timer.borrow_mut().take();
                if ui.generation.get() == next {
                    ui.handle.request_search(
                        query.clone(),
                        filter.kind().map(str::to_owned),
                        filter.pinned_only(),
                        next,
                    );
                }
                glib::ControlFlow::Break
            });
            *self.search_timer.borrow_mut() = Some(timer);
        }
    }

    fn cancel_search_timer(&self) {
        if let Some(timer) = self.search_timer.borrow_mut().take() {
            timer.remove();
        }
    }

    fn refresh(self: &Rc<Self>, select_first: bool) {
        let query = self.search.text();
        let filter = self.filter.get();

        let result = if query.trim().is_empty() {
            self.db
                .recent_filtered(LIMIT, filter.kind(), filter.pinned_only())
        } else {
            self.db
                .search_fts_filtered(query.as_str(), LIMIT, filter.kind(), filter.pinned_only())
        };

        match result {
            Ok(found) => self.populate(found, select_first),
            Err(error) => {
                eprintln!("clipshot: search failed: {error}");
                self.stop_search_indicator();
                self.show_error_state();
            }
        }
    }

    fn start_search_indicator(&self) {
        self.search_pending.set(true);
        self.sync_activity_indicator();
    }

    fn stop_search_indicator(&self) {
        self.search_pending.set(false);
        self.sync_activity_indicator();
    }

    /// The footer spinner covers both hybrid search and item indexing.
    fn sync_activity_indicator(&self) {
        let indexing = self.handle.embedding_indexing_count();
        let active = self.search_pending.get() || indexing > 0;
        if active {
            self.spinner.set_visible(true);
            self.spinner.start();
        } else {
            self.spinner.stop();
            self.spinner.set_visible(false);
        }
    }

    fn set_filter(self: &Rc<Self>, filter: Filter) {
        if self.filter.get() == filter {
            return;
        }
        self.filter.set(filter);
        self.update_filter_styles();
        self.refresh_view(true);
    }

    fn populate(self: &Rc<Self>, found: Vec<Item>, select_first: bool) {
        let filter = self.filter.get();
        let found: Vec<Item> = found
            .into_iter()
            .filter(|item| filter.matches(item))
            .collect();

        let previous: Vec<i64> = if select_first {
            Vec::new()
        } else {
            self.selected_items().iter().map(|item| item.id).collect()
        };

        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        self.embedding_badges.borrow_mut().clear();
        self.described_badges.borrow_mut().clear();

        if found.is_empty() {
            *self.items.borrow_mut() = Vec::new();
            self.thumbnails.borrow_mut().clear();
            self.selection_anchor.set(None);
            self.update_count(0);
            self.show_empty_state();
            self.update_selection_actions();
            self.update_hint_text();
            return;
        }

        for item in &found {
            self.list.append(&self.row_for(item));
        }

        *self.items.borrow_mut() = found;
        let live: HashSet<i64> = self.items.borrow().iter().map(|item| item.id).collect();
        self.thumbnails
            .borrow_mut()
            .retain(|id, _| live.contains(id));
        self.stack.set_visible_child_name("list");
        self.update_count(self.items.borrow().len());

        let indices: Vec<i32> = self
            .items
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, item)| previous.contains(&item.id))
            .map(|(index, _)| index as i32)
            .collect();

        let mut first_target = None;
        for index in indices {
            if let Some(row) = self.list.row_at_index(index) {
                self.list.select_row(Some(&row));
                first_target.get_or_insert(row);
            }
        }

        if first_target.is_none() {
            first_target = self.list.row_at_index(0);
            if let Some(row) = &first_target {
                self.list.select_row(Some(row));
            }
        }

        let first_selected_id = first_target
            .as_ref()
            .and_then(|row| self.item_id_for_row(row));
        let anchor = if select_first {
            self.items.borrow().first().map(|item| item.id)
        } else {
            self.selection_anchor
                .get()
                .filter(|id| live.contains(id))
                .or(first_selected_id)
                .or_else(|| self.items.borrow().first().map(|item| item.id))
        };
        self.selection_anchor.set(anchor);

        if let Some(row) = first_target {
            self.scroll_to_row(&row);
        }
        self.update_selection_styles();
        self.update_selection_actions();
        self.update_hint_text();
    }

    fn embedding_badge(&self, item: &Item) -> EmbeddingBadge {
        let container = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        container.set_valign(gtk::Align::Center);
        container.add_css_class("clipshot-index-status");

        let separator = gtk::Label::new(Some("·"));
        separator.add_css_class("caption");

        let spinner = gtk::Spinner::new();
        spinner.set_size_request(12, 12);
        spinner.set_valign(gtk::Align::Center);

        let label = gtk::Label::new(None);
        label.add_css_class("caption");

        container.append(&separator);
        container.append(&spinner);
        container.append(&label);

        let badge = EmbeddingBadge {
            container,
            spinner,
            label,
        };
        set_embedding_badge(&badge, self.handle.embedding_state(item.id, item.embedded));
        badge
    }

    fn row_for(self: &Rc<Self>, item: &Item) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_activatable(true);
        row.set_selectable(true);

        let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        content.set_margin_top(9);
        content.set_margin_bottom(9);
        content.set_margin_start(12);
        content.set_margin_end(8);

        if item.kind == "image" {
            content.append(&self.thumb_for(item));
        } else {
            content.append(&type_icon("insert-text-symbolic"));
        }

        let body = gtk::Box::new(gtk::Orientation::Vertical, 3);
        body.set_hexpand(true);
        body.set_valign(gtk::Align::Center);

        let image = item.kind == "image";
        let preview_lines = if image {
            IMAGE_ROW_PREVIEW_LINES
        } else {
            TEXT_ROW_PREVIEW_LINES
        };
        let preview_chars = if image {
            IMAGE_ROW_PREVIEW_CHARS
        } else {
            TEXT_ROW_PREVIEW_CHARS
        };
        let title = gtk::Label::new(Some(&preview_text(
            &item.row_text(),
            preview_lines as usize,
            preview_chars,
        )));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_lines(preview_lines);
        title.set_wrap(true);
        title.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        title.add_css_class("clipshot-row-title");
        body.append(&title);

        let meta = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let meta_label = gtk::Label::new(Some(&item_meta(item)));
        meta_label.set_xalign(0.0);
        meta_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        meta_label.add_css_class("caption");
        meta_label.add_css_class("clipshot-meta");
        meta.append(&meta_label);

        let badge = self.embedding_badge(item);
        meta.append(&badge.container);
        self.embedding_badges.borrow_mut().insert(item.id, badge);

        let described = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        described.add_css_class("clipshot-described");
        described.set_tooltip_text(Some(
            "Search description available — open More Info to view it",
        ));
        let described_icon = gtk::Image::from_icon_name("object-select-symbolic");
        described_icon.set_pixel_size(12);
        described.append(&described_icon);
        let described_label = gtk::Label::new(Some("Described"));
        described_label.add_css_class("caption");
        described.append(&described_label);
        described.set_visible(item.described);
        meta.append(&described);
        self.described_badges
            .borrow_mut()
            .insert(item.id, described);

        if item.pinned {
            let pinned = gtk::Box::new(gtk::Orientation::Horizontal, 3);
            pinned.add_css_class("clipshot-pinned");
            let icon = gtk::Image::from_icon_name("view-pin-symbolic");
            icon.set_pixel_size(12);
            pinned.append(&icon);
            let label = gtk::Label::new(Some("Pinned"));
            label.add_css_class("caption");
            pinned.append(&label);
            meta.append(&pinned);
        }

        body.append(&meta);
        content.append(&body);

        let menu_button = self.row_menu_button(&row, item);
        content.append(&menu_button);
        row.set_child(Some(&content));

        let gesture = gtk::GestureClick::new();
        gesture.set_button(3);
        let button = menu_button.clone();
        let weak_row = row.downgrade();
        let weak_ui = Rc::downgrade(self);
        gesture.connect_pressed(move |_, _, _, _| {
            let (Some(row), Some(ui)) = (weak_row.upgrade(), weak_ui.upgrade()) else {
                return;
            };
            if !row.is_selected() {
                ui.select_only_row(&row);
            }
            button.popup();
        });
        row.add_controller(gesture);

        row
    }

    fn thumb_for(&self, item: &Item) -> gtk::Widget {
        let wrapper = gtk::Box::new(gtk::Orientation::Vertical, 0);
        wrapper.set_size_request(104, 68);
        wrapper.set_hexpand(false);
        wrapper.set_halign(gtk::Align::Start);
        wrapper.set_valign(gtk::Align::Center);
        wrapper.set_overflow(gtk::Overflow::Hidden);
        wrapper.add_css_class("clipshot-thumb");

        if let Some(thumb) = &item.thumb {
            let fingerprint = thumb_fingerprint(thumb);
            let cached = self
                .thumbnails
                .borrow()
                .get(&item.id)
                .filter(|entry| entry.fingerprint == fingerprint)
                .map(|entry| entry.texture.clone());
            let texture = match cached {
                Some(texture) => Some(texture),
                None => {
                    match gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(thumb.clone())) {
                        Ok(texture) => {
                            self.thumbnails.borrow_mut().insert(
                                item.id,
                                ThumbCacheEntry {
                                    fingerprint,
                                    texture: texture.clone(),
                                },
                            );
                            Some(texture)
                        }
                        Err(_) => None,
                    }
                }
            };
            if let Some(texture) = texture {
                let picture = gtk::Picture::for_paintable(&texture);
                picture.set_content_fit(gtk::ContentFit::Cover);
                picture.set_can_shrink(true);
                picture.set_hexpand(true);
                picture.set_vexpand(true);
                wrapper.append(&picture);
                return wrapper.upcast::<gtk::Widget>();
            }
        }

        wrapper.append(&gtk::Image::from_icon_name("insert-image-symbolic"));
        wrapper.upcast::<gtk::Widget>()
    }

    fn row_menu_button(self: &Rc<Self>, row: &gtk::ListBoxRow, item: &Item) -> gtk::MenuButton {
        let actions = gtk::gio::SimpleActionGroup::new();
        let id = item.id;

        let paste = gtk::gio::SimpleAction::new("paste", None);
        {
            let weak = Rc::downgrade(self);
            paste.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    if let Some(item) = ui.item_by_id(id) {
                        ui.activate_item(item);
                    }
                }
            });
        }
        actions.add_action(&paste);

        let copy = gtk::gio::SimpleAction::new("copy", None);
        {
            let weak = Rc::downgrade(self);
            copy.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.copy_item_by_id(id);
                }
            });
        }
        actions.add_action(&copy);

        let info = gtk::gio::SimpleAction::new("info", None);
        {
            let weak = Rc::downgrade(self);
            info.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.show_item_info(id);
                }
            });
        }
        actions.add_action(&info);

        let copy_ocr = gtk::gio::SimpleAction::new("copy-ocr", None);
        {
            let weak = Rc::downgrade(self);
            copy_ocr.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    if let Some(item) = ui.item_by_id(id) {
                        if item.kind != "image" {
                            return;
                        }
                        match item.text.filter(|text| !text.trim().is_empty()) {
                            Some(text) => {
                                ui.handle.copy_text(text);
                                ui.show_toast("OCR text copied");
                            }
                            None => ui.show_toast("No OCR text for this image"),
                        }
                    }
                }
            });
        }
        actions.add_action(&copy_ocr);

        let preview = gtk::gio::SimpleAction::new("preview", None);
        {
            let weak = Rc::downgrade(self);
            preview.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    if let Some(item) = ui.item_by_id(id) {
                        ui.show_preview(item);
                    }
                }
            });
        }
        actions.add_action(&preview);

        let pin = gtk::gio::SimpleAction::new("pin", None);
        {
            let weak = Rc::downgrade(self);
            pin.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.toggle_pin_by_id(id);
                }
            });
        }
        actions.add_action(&pin);

        let forget = gtk::gio::SimpleAction::new("forget", None);
        {
            let weak = Rc::downgrade(self);
            forget.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.forget_by_id(id);
                }
            });
        }
        actions.add_action(&forget);

        let copy_selected = gtk::gio::SimpleAction::new("copy-selected", None);
        {
            let weak = Rc::downgrade(self);
            copy_selected.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.copy_selected_text();
                }
            });
        }
        actions.add_action(&copy_selected);

        let pin_selected = gtk::gio::SimpleAction::new("pin-selected", None);
        {
            let weak = Rc::downgrade(self);
            pin_selected.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.set_selected_pinned(true);
                }
            });
        }
        actions.add_action(&pin_selected);

        let unpin_selected = gtk::gio::SimpleAction::new("unpin-selected", None);
        {
            let weak = Rc::downgrade(self);
            unpin_selected.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.set_selected_pinned(false);
                }
            });
        }
        actions.add_action(&unpin_selected);

        let forget_selected = gtk::gio::SimpleAction::new("forget-selected", None);
        {
            let weak = Rc::downgrade(self);
            forget_selected.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.forget_selected();
                }
            });
        }
        actions.add_action(&forget_selected);

        for (name, _, action) in VLM_ACTIONS {
            let simple = gtk::gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            simple.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.start_vlm_action(id, action);
                }
            });
            actions.add_action(&simple);
        }

        row.insert_action_group("item", Some(&actions));

        let menu = gtk::gio::Menu::new();
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Actions")
            .popover(&popover)
            .build();
        button.set_has_frame(false);
        button.set_valign(gtk::Align::Center);
        button.add_css_class("clipshot-row-menu");

        let weak_row = row.downgrade();
        let weak_ui = Rc::downgrade(self);
        let menu_item = item.clone();
        popover.connect_show(move |popover| {
            let (Some(row), Some(ui)) = (weak_row.upgrade(), weak_ui.upgrade()) else {
                return;
            };
            if !row.is_selected() {
                ui.select_only_row(&row);
            }
            popover.set_menu_model(Some(&ui.build_row_menu(&menu_item)));
        });

        button
    }

    /// Rebuild the row menu just before it opens, so a multi-selection offers
    /// batch actions and a single selection keeps the item-specific ones.
    fn build_row_menu(&self, item: &Item) -> gtk::gio::Menu {
        let selected = self.selected_items();
        let menu = gtk::gio::Menu::new();

        if selected.len() > 1 {
            let count = selected.len();
            let text_count = selected
                .iter()
                .filter(|item| item.kind == "text" && item.text.is_some())
                .count();

            let actions = gtk::gio::Menu::new();
            if text_count > 0 {
                let label = if text_count == 1 {
                    "Copy 1 Text Item".to_owned()
                } else {
                    format!("Copy {text_count} Text Items")
                };
                actions.append(Some(&label), Some("item.copy-selected"));
            }

            let all_pinned = selected.iter().all(|item| item.pinned);
            let label = if all_pinned {
                format!("Unpin {count} Items")
            } else {
                format!("Pin {count} Items")
            };
            let action = if all_pinned {
                "item.unpin-selected"
            } else {
                "item.pin-selected"
            };
            actions.append(Some(&label), Some(action));
            menu.append_section(None, &actions);

            let manage = gtk::gio::Menu::new();
            manage.append(
                Some(&format!("Forget {count} Items")),
                Some("item.forget-selected"),
            );
            menu.append_section(None, &manage);
            return menu;
        }

        let item_actions = gtk::gio::Menu::new();
        if item.kind == "image" {
            item_actions.append(Some("Open Preview"), Some("item.preview"));
            if item
                .text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
            {
                item_actions.append(Some("Copy text (OCR)"), Some("item.copy-ocr"));
            }
            if let Some(vlm) = self.vlm_menu() {
                item_actions.append_submenu(Some("Extract with VLM"), &vlm);
            }
        } else {
            item_actions.append(Some("Paste"), Some("item.paste"));
            item_actions.append(Some("Copy"), Some("item.copy"));
            item_actions.append(Some("Preview"), Some("item.preview"));
        }
        item_actions.append(Some("More Info"), Some("item.info"));

        let manage = gtk::gio::Menu::new();
        manage.append(
            Some(if item.pinned { "Unpin" } else { "Pin" }),
            Some("item.pin"),
        );
        manage.append(Some("Forget"), Some("item.forget"));

        menu.append_section(None, &item_actions);
        menu.append_section(None, &manage);
        menu
    }

    fn vlm_menu(&self) -> Option<gtk::gio::Menu> {
        if !self.handle.vlm_actions_enabled() {
            return None;
        }
        let menu = gtk::gio::Menu::new();
        for (name, label, _) in VLM_ACTIONS {
            menu.append(Some(label), Some(&format!("item.{name}")));
        }
        Some(menu)
    }

    fn item_by_id(&self, id: i64) -> Option<Item> {
        self.items
            .borrow()
            .iter()
            .find(|item| item.id == id)
            .cloned()
    }

    fn selected_items(&self) -> Vec<Item> {
        let items = self.items.borrow();
        self.list
            .selected_rows()
            .into_iter()
            .filter_map(|row| {
                let index = row.index();
                if index < 0 {
                    None
                } else {
                    items.get(index as usize).cloned()
                }
            })
            .collect()
    }

    /// The single selected item; multiple selections deliberately return none
    /// so Enter and Space cannot act on an ambiguous target.
    fn selected_item(&self) -> Option<Item> {
        let mut items = self.selected_items();
        if items.len() == 1 {
            items.pop()
        } else {
            None
        }
    }

    fn clicked_item_id(&self, y: f64) -> Option<i64> {
        let row = self.list.row_at_y(y as i32)?;
        self.item_id_for_row(&row)
    }

    fn item_id_for_row(&self, row: &gtk::ListBoxRow) -> Option<i64> {
        let index = row.index();
        if index < 0 {
            return None;
        }
        self.items.borrow().get(index as usize).map(|item| item.id)
    }

    fn apply_shift_selection(&self, anchor_id: Option<i64>, clicked_id: i64) {
        let items = self.items.borrow();
        let Some(clicked_index) = items.iter().position(|item| item.id == clicked_id) else {
            return;
        };
        let anchor_index = anchor_id.and_then(|id| items.iter().position(|item| item.id == id));
        let (first, last) = selection_range(anchor_index, clicked_index);
        drop(items);

        self.list.unselect_all();
        for index in first..=last {
            if let Some(row) = self.list.row_at_index(index as i32) {
                self.list.select_row(Some(&row));
            }
        }

        if anchor_index.is_none() {
            self.selection_anchor.set(Some(clicked_id));
        }
    }

    fn select_only_row(&self, row: &gtk::ListBoxRow) {
        self.list.unselect_all();
        self.list.select_row(Some(row));
        self.selection_anchor.set(self.item_id_for_row(row));
    }

    fn select_all_items(&self) {
        let Some(first) = self.list.row_at_index(0) else {
            return;
        };
        // select_row sets GTK's anchor for a later Shift+click.
        self.list.select_row(Some(&first));
        self.list.select_all();
        self.list.grab_focus();
        self.selection_anchor.set(self.item_id_for_row(&first));
    }

    fn unselect_all_items(&self) {
        self.list.unselect_all();
    }

    fn move_selection(&self, delta: i32) {
        let len = self.items.borrow().len();
        if len == 0 {
            return;
        }
        let current = self
            .list
            .selected_row()
            .map(|row| row.index())
            .unwrap_or(-1);
        let next = (current + delta).clamp(0, len as i32 - 1);
        if let Some(row) = self.list.row_at_index(next) {
            self.select_only_row(&row);
            self.scroll_to_row(&row);
        }
    }

    fn update_selection_styles(&self) {
        let mut child = self.list.first_child();
        while let Some(widget) = child {
            if let Ok(row) = widget.clone().downcast::<gtk::ListBoxRow>() {
                if row.is_selected() {
                    row.add_css_class("clipshot-selected");
                } else {
                    row.remove_css_class("clipshot-selected");
                }
            }
            child = widget.next_sibling();
        }
    }

    fn update_filter_styles(&self) {
        for (button, filter) in [
            (&self.filter_all, Filter::All),
            (&self.filter_text, Filter::Text),
            (&self.filter_images, Filter::Images),
            (&self.filter_pinned, Filter::Pinned),
        ] {
            if self.filter.get() == filter {
                button.add_css_class("clipshot-active");
            } else {
                button.remove_css_class("clipshot-active");
            }
        }
    }

    fn scroll_to_row(&self, row: &gtk::ListBoxRow) {
        let Some(bounds) = row.compute_bounds(&self.scrolled) else {
            return;
        };
        let adjustment = self.scrolled.vadjustment();
        let top = bounds.y() as f64;
        let bottom = top + bounds.height() as f64;
        if top < adjustment.value() {
            adjustment.set_value(top);
        } else if bottom > adjustment.value() + adjustment.page_size() {
            adjustment.set_value(bottom - adjustment.page_size());
        }
    }

    fn activate_selected(self: &Rc<Self>) {
        if let Some(item) = self.selected_item() {
            self.activate_item(item);
        }
    }

    fn activate_item(self: &Rc<Self>, item: Item) {
        if item.kind == "image" {
            self.show_preview(item);
            return;
        }
        let Some(text) = item.text else {
            return;
        };
        self.window.set_visible(false);
        self.handle.paste_text(text);
    }

    fn toggle_selected_pin(self: &Rc<Self>) {
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let all_pinned = items.iter().all(|item| item.pinned);
        self.set_selected_pinned(!all_pinned);
    }

    fn set_selected_pinned(self: &Rc<Self>, pinned: bool) {
        let ids: Vec<i64> = self.selected_items().iter().map(|item| item.id).collect();
        if ids.is_empty() {
            return;
        }
        if let Err(error) = self.db.set_pinned_many(&ids, pinned) {
            eprintln!("clipshot: set_pinned failed: {error}");
            return;
        }
        let count = ids.len();
        self.show_toast(match (count, pinned) {
            (1, true) => "Pinned".to_owned(),
            (1, false) => "Unpinned".to_owned(),
            (_, true) => format!("Pinned {count} items"),
            (_, false) => format!("Unpinned {count} items"),
        });
        self.refresh(false);
    }

    fn toggle_pin(self: &Rc<Self>, item: Item) {
        let pinned = !item.pinned;
        if let Err(error) = self.db.set_pinned(item.id, pinned) {
            eprintln!("clipshot: set_pinned failed: {error}");
            return;
        }
        self.show_toast(if pinned { "Pinned" } else { "Unpinned" });
        self.refresh(false);
    }

    fn toggle_pin_by_id(self: &Rc<Self>, id: i64) {
        if let Some(item) = self.item_by_id(id) {
            self.toggle_pin(item);
        }
    }

    fn forget_selected(self: &Rc<Self>) {
        let ids: Vec<i64> = self.selected_items().iter().map(|item| item.id).collect();
        if ids.is_empty() {
            return;
        }
        if let Err(error) = self.handle.forget_many(&ids) {
            eprintln!("clipshot: forget failed: {error}");
            self.show_toast("Could not forget items");
            return;
        }
        let count = ids.len();
        self.show_toast(if count == 1 {
            "Item forgotten".to_owned()
        } else {
            format!("{count} items forgotten")
        });
        self.refresh(false);
    }

    fn forget_item(self: &Rc<Self>, item: Item) {
        if let Err(error) = self.handle.forget(item.id) {
            eprintln!("clipshot: forget failed: {error}");
            return;
        }
        self.show_toast("Item forgotten");
        self.refresh(false);
    }

    fn forget_by_id(self: &Rc<Self>, id: i64) {
        if let Some(item) = self.item_by_id(id) {
            self.forget_item(item);
        }
    }

    fn copy_item_by_id(self: &Rc<Self>, id: i64) {
        if let Some(item) = self.item_by_id(id) {
            let Some(text) = item.text else {
                return;
            };
            self.handle.copy_text(text);
            self.show_toast("Copied to clipboard");
        }
    }

    fn copy_selected_text(self: &Rc<Self>) {
        let texts: Vec<String> = self
            .selected_items()
            .into_iter()
            .filter(|item| item.kind == "text")
            .filter_map(|item| item.text)
            .collect();
        if texts.is_empty() {
            return;
        }
        let count = texts.len();
        self.handle.copy_text(texts.join("\n"));
        self.show_toast(if count == 1 {
            "Copied to clipboard".to_owned()
        } else {
            format!("Copied {count} text items")
        });
    }

    fn preview_selected(self: &Rc<Self>) {
        if let Some(item) = self.selected_item() {
            self.show_preview(item);
        }
    }

    fn show_preview(self: &Rc<Self>, item: Item) {
        if item.kind == "image" {
            self.show_image_preview(&item);
        } else {
            self.show_text_preview(&item);
        }
    }

    fn close_subpage(self: &Rc<Self>) {
        self.cancel_hotkey_record();
        if !self.on_main_page() {
            self.nav.pop_to_tag("main");
            self.search.grab_focus();
        }
    }

    /// Close one navigation level. Used by Escape so a VLM result returns to
    /// the image preview that opened it instead of jumping to the list.
    fn pop_subpage(self: &Rc<Self>) {
        self.cancel_hotkey_record();
        if !self.on_main_page() {
            self.nav.pop();
        }
    }

    fn on_main_page(&self) -> bool {
        self.nav
            .visible_page()
            .and_then(|page| page.tag())
            .as_deref()
            == Some("main")
    }

    fn present_preview(self: &Rc<Self>, page: adw::NavigationPage) {
        // Push on top of the current page. A VLM result opened from an image
        // preview must return to that preview when the user presses Back.
        self.nav.push(&page);
    }

    fn show_settings(self: &Rc<Self>) {
        let page = self.ensure_settings_page();
        if self
            .nav
            .visible_page()
            .and_then(|page| page.tag())
            .as_deref()
            != Some("settings")
        {
            self.close_subpage();
            self.nav.push(&page);
        }
        self.privacy_local_change.set(false);
        self.handle.settings_snapshot();
        self.handle.request_hotkeys();
        self.refresh_hotkey_rows();
    }

    fn ensure_settings_page(self: &Rc<Self>) -> adw::NavigationPage {
        if let Some(page) = self.settings_page.borrow().as_ref() {
            return page.clone();
        }
        let (page, widgets) = self.build_settings_page();
        *self.settings_page.borrow_mut() = Some(page.clone());
        *self.settings.borrow_mut() = Some(widgets);
        page
    }

    fn build_settings_page(self: &Rc<Self>) -> (adw::NavigationPage, SettingsWidgets) {
        let preferences = adw::PreferencesPage::new();

        let hotkeys_group = adw::PreferencesGroup::builder()
            .title("Hotkeys")
            .description(
                "Global clipshot shortcuts. GNOME/system conflicts are warned here; other apps cannot be checked.",
            )
            .build();
        let mut hotkey_rows = HashMap::new();
        for (name, title) in HOTKEY_ACTIONS {
            let row = settings_row(title, "Loading…");
            let value = gtk::Label::new(Some("…"));
            value.add_css_class("dim-label");
            let edit = gtk::Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text("Change shortcut · Backspace clears")
                .build();
            edit.add_css_class("flat");
            let reset = gtk::Button::builder()
                .icon_name("edit-undo-symbolic")
                .tooltip_text("Reset to clipshot default")
                .build();
            reset.add_css_class("flat");
            let suffix = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            suffix.append(&value);
            suffix.append(&edit);
            suffix.append(&reset);
            row.add_suffix(&suffix);
            hotkeys_group.add(&row);
            hotkey_rows.insert(
                name.to_owned(),
                HotkeyRowWidgets {
                    row,
                    value,
                    edit,
                    reset,
                },
            );
        }
        let hotkey_system = settings_row("GNOME screenshot shortcuts", "Checking…");
        let hotkey_system_button = gtk::Button::with_label("Restore");
        hotkey_system_button.add_css_class("flat");
        hotkey_system_button.set_tooltip_text(Some(
            "Restore GNOME's screenshot keybindings and clear conflicting clipshot screenshot hotkeys",
        ));
        hotkey_system.add_suffix(&hotkey_system_button);
        hotkeys_group.add(&hotkey_system);
        preferences.add(&hotkeys_group);

        let privacy_group = adw::PreferencesGroup::builder()
            .title("Privacy and filtering")
            .description(
                "Clipboard text is checked before it is stored. Disable a group if its false positives are worse than the risk.",
            )
            .build();
        let mut privacy_filters = HashMap::new();
        for (kind, title, subtitle) in FILTER_ROWS {
            let row = adw::SwitchRow::builder()
                .title(title)
                .subtitle(subtitle)
                .build();
            privacy_group.add(&row);
            privacy_filters.insert(kind, row);
        }
        let privacy_excluded = adw::EntryRow::builder()
            .title("Excluded applications")
            .show_apply_button(true)
            .build();
        privacy_excluded.set_tooltip_text(Some(
            "Comma-separated WM class substrings, e.g. keepassxc, 1password. The filter above must be enabled.",
        ));
        privacy_group.add(&privacy_excluded);
        let initial_privacy = self.handle.privacy_snapshot();
        for (kind, _, _) in FILTER_ROWS {
            if let Some(row) = privacy_filters.get(&kind) {
                row.set_active(initial_privacy.is_enabled(kind));
            }
        }
        privacy_excluded.set_text(&initial_privacy.excluded_apps.join(", "));
        preferences.add(&privacy_group);

        let db_group = adw::PreferencesGroup::builder().title("Database").build();
        let db_summary = settings_row("History", "Loading…");
        let db_storage = settings_row("Storage", "Loading…");
        let db_integrity = settings_row("Integrity", "Not checked");
        let db_integrity_button = gtk::Button::with_label("Check");
        db_integrity_button.add_css_class("flat");
        db_integrity.add_suffix(&db_integrity_button);
        let db_embeddings = settings_row("Embeddings", "Loading…");
        let db_reindex_button = gtk::Button::with_label("Reindex");
        db_reindex_button.add_css_class("flat");
        db_embeddings.add_suffix(&db_reindex_button);
        let db_maintenance = settings_row(
            "Maintenance",
            "Optimize the database or rebuild the full-text index.",
        );
        let db_optimize_button = gtk::Button::with_label("Optimize");
        db_optimize_button.add_css_class("flat");
        let db_fts_button = gtk::Button::with_label("Rebuild Index");
        db_fts_button.add_css_class("flat");
        let maintenance_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        maintenance_actions.append(&db_optimize_button);
        maintenance_actions.append(&db_fts_button);
        db_maintenance.add_suffix(&maintenance_actions);

        db_group.add(&db_summary);
        db_group.add(&db_storage);
        db_group.add(&db_integrity);
        db_group.add(&db_embeddings);
        db_group.add(&db_maintenance);
        preferences.add(&db_group);

        let llama_group = adw::PreferencesGroup::builder()
            .title("Embedding server")
            .build();
        let llama_runtime = settings_row("llama-server", "Checking…");
        let llama_model = settings_row("Embedding model", "Checking…");
        let llama_mmproj = settings_row("Image projector", "Checking…");
        let llama_server = settings_row("Server", "Checking…");
        let idle_adjustment = gtk::Adjustment::new(10.0, 0.0, 1440.0, 1.0, 10.0, 0.0);
        let llama_idle = adw::SpinRow::builder()
            .title("Sleep after")
            .subtitle("Minutes without embedding requests · 0 disables")
            .adjustment(&idle_adjustment)
            .climb_rate(1.0)
            .digits(0)
            .build();
        llama_idle.set_tooltip_text(Some(
            "The embedding server stops after this quiet period and starts again on demand.",
        ));
        let llama_restart_button = gtk::Button::with_label("Start");
        llama_restart_button.add_css_class("flat");
        let llama_stop_button = gtk::Button::with_label("Stop");
        llama_stop_button.add_css_class("flat");
        llama_stop_button.set_sensitive(false);
        let server_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        server_actions.append(&llama_restart_button);
        server_actions.append(&llama_stop_button);
        llama_server.add_suffix(&server_actions);

        llama_group.add(&llama_runtime);
        llama_group.add(&llama_model);
        llama_group.add(&llama_mmproj);
        llama_group.add(&llama_server);
        llama_group.add(&llama_idle);
        preferences.add(&llama_group);

        let vlm_group = adw::PreferencesGroup::builder()
            .title("Image understanding")
            .description(
                "Optional VisionPsy2 model. Actions open a preview before copying; descriptions are used for search and can be inspected in More Info.",
            )
            .build();
        let vlm_model = settings_row("VLM model", "Checking…");
        let vlm_server = settings_row("VLM server", "Stopped");
        let vlm_restart_button = gtk::Button::with_label("Start");
        vlm_restart_button.add_css_class("flat");
        let vlm_stop_button = gtk::Button::with_label("Stop");
        vlm_stop_button.add_css_class("flat");
        vlm_stop_button.set_sensitive(false);
        let vlm_server_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        vlm_server_actions.append(&vlm_restart_button);
        vlm_server_actions.append(&vlm_stop_button);
        vlm_server.add_suffix(&vlm_server_actions);

        let vlm_actions = adw::SwitchRow::builder()
            .title("Image actions")
            .subtitle("Offer extract and copy actions on image rows")
            .build();
        let vlm_captions = adw::SwitchRow::builder()
            .title("Search descriptions")
            .subtitle("Generate a hidden phrase so images match natural-language search")
            .build();
        let vlm_caption_all = adw::SwitchRow::builder()
            .title("Describe every image")
            .subtitle("Off: only images with little or no OCR text")
            .build();
        let vlm_metadata = settings_row("Descriptions", "Loading…");
        let vlm_generate_button = gtk::Button::with_label("Generate");
        vlm_generate_button.add_css_class("flat");
        let vlm_clear_button = gtk::Button::with_label("Clear");
        vlm_clear_button.add_css_class("destructive-action");
        let vlm_metadata_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        vlm_metadata_actions.append(&vlm_generate_button);
        vlm_metadata_actions.append(&vlm_clear_button);
        vlm_metadata.add_suffix(&vlm_metadata_actions);

        let vlm_idle_adjustment = gtk::Adjustment::new(3.0, 0.0, 1440.0, 1.0, 10.0, 0.0);
        let vlm_idle = adw::SpinRow::builder()
            .title("Sleep after")
            .subtitle("Minutes without VLM requests · 0 disables")
            .adjustment(&vlm_idle_adjustment)
            .climb_rate(1.0)
            .digits(0)
            .build();
        vlm_idle.set_tooltip_text(Some(
            "The VLM server stops after this quiet period and starts again on demand.",
        ));

        vlm_group.add(&vlm_model);
        vlm_group.add(&vlm_server);
        vlm_group.add(&vlm_actions);
        vlm_group.add(&vlm_captions);
        vlm_group.add(&vlm_caption_all);
        vlm_group.add(&vlm_metadata);
        vlm_group.add(&vlm_idle);
        preferences.add(&vlm_group);

        let toast = adw::ToastOverlay::new();
        for (kind, _, _) in FILTER_ROWS {
            let Some(row) = privacy_filters.get(&kind).cloned() else {
                continue;
            };
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            row.connect_active_notify(move |row| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.privacy_loading.get() {
                    return;
                }
                if let Err(error) = ui.handle.set_filter_enabled(kind, row.is_active()) {
                    ui.privacy_loading.set(true);
                    row.set_active(!row.is_active());
                    ui.privacy_loading.set(false);
                    let toast = adw::Toast::new(&format!("Could not save filter setting: {error}"));
                    toast.set_timeout(4);
                    overlay.add_toast(toast);
                } else {
                    ui.privacy_local_change.set(true);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            let row = privacy_excluded.clone();
            privacy_excluded.connect_apply(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.save_excluded_apps(&row, &overlay);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            let row = privacy_excluded.clone();
            privacy_excluded.connect_entry_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.save_excluded_apps(&row, &overlay);
                }
            });
        }
        toast.set_child(Some(&preferences));

        let header = preview_header("Settings", "Storage, search and embeddings");
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Refresh status")
            .build();
        refresh.add_css_class("flat");
        header.pack_end(&refresh);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_top_bar_style(adw::ToolbarStyle::Raised);
        toolbar.set_content(Some(&toast));

        let page = adw::NavigationPage::builder()
            .tag("settings")
            .title("Settings")
            .child(&toolbar)
            .build();

        {
            let weak = Rc::downgrade(self);
            refresh.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.privacy_local_change.set(false);
                    ui.handle.settings_snapshot();
                    ui.handle.request_hotkeys();
                    ui.refresh_hotkey_rows();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = db_integrity.clone();
            let button = db_integrity_button.clone();
            db_integrity_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    row.set_subtitle("Checking…");
                    button.set_sensitive(false);
                    ui.handle.check_database();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = db_embeddings.clone();
            let button = db_reindex_button.clone();
            db_reindex_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.reindex_active.set(true);
                    button.set_sensitive(false);
                    row.set_subtitle("Starting reindex…");
                    ui.handle.reindex_embeddings();
                }
            });
        }
        {
            let handle = self.handle.clone();
            let row = db_maintenance.clone();
            db_optimize_button.connect_clicked(move |_| {
                row.set_subtitle("Optimizing database…");
                handle.optimize_database();
            });
        }
        {
            let handle = self.handle.clone();
            let row = db_maintenance.clone();
            db_fts_button.connect_clicked(move |_| {
                row.set_subtitle("Rebuilding search index…");
                handle.rebuild_search_index();
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = llama_server.clone();
            let stop = llama_stop_button.clone();
            let restart = llama_restart_button.clone();
            llama_restart_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    row.set_subtitle("Starting embedding server…");
                    restart.set_sensitive(false);
                    stop.set_sensitive(false);
                    ui.handle.restart_embedding_server();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = llama_server.clone();
            let stop = llama_stop_button.clone();
            let restart = llama_restart_button.clone();
            llama_stop_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    row.set_subtitle("Stopping embedding server…");
                    restart.set_sensitive(false);
                    stop.set_sensitive(false);
                    ui.handle.stop_embedding_server();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            llama_idle.connect_value_notify(move |row| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.settings_idle_loading.get() {
                    return;
                }
                let minutes = row.value().round().max(0.0) as u64;
                if let Err(error) = ui.handle.set_idle_minutes(minutes) {
                    ui.settings_idle_loading.set(true);
                    row.set_value(ui.handle.idle_minutes() as f64);
                    ui.settings_idle_loading.set(false);
                    let toast = adw::Toast::new(&format!("Could not save idle timeout: {error}"));
                    toast.set_timeout(4);
                    overlay.add_toast(toast);
                }
            });
        }

        for (name, row) in &hotkey_rows {
            let weak = Rc::downgrade(self);
            let action = name.clone();
            row.edit.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.begin_hotkey_record(&action);
                }
            });

            let weak = Rc::downgrade(self);
            let action = name.clone();
            row.reset.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.reset_hotkey(&action);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            hotkey_system_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.restore_system_shortcuts();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            vlm_actions.connect_active_notify(move |row| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.vlm_loading.get() {
                    return;
                }
                if let Err(error) = ui.handle.set_vlm_actions(row.is_active()) {
                    ui.vlm_loading.set(true);
                    row.set_active(!row.is_active());
                    ui.vlm_loading.set(false);
                    let toast =
                        adw::Toast::new(&format!("Could not save image action setting: {error}"));
                    toast.set_timeout(4);
                    overlay.add_toast(toast);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            let caption_all = vlm_caption_all.clone();
            vlm_captions.connect_active_notify(move |row| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.vlm_loading.get() {
                    return;
                }
                let active = row.is_active();
                if let Err(error) = ui.handle.set_vlm_captions(active) {
                    ui.vlm_loading.set(true);
                    row.set_active(!active);
                    ui.vlm_loading.set(false);
                    let toast =
                        adw::Toast::new(&format!("Could not save description setting: {error}"));
                    toast.set_timeout(4);
                    overlay.add_toast(toast);
                    return;
                }
                caption_all.set_sensitive(active);
                ui.handle.settings_snapshot();
            });
        }
        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            vlm_caption_all.connect_active_notify(move |row| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.vlm_loading.get() {
                    return;
                }
                if let Err(error) = ui.handle.set_vlm_caption_all(row.is_active()) {
                    ui.vlm_loading.set(true);
                    row.set_active(!row.is_active());
                    ui.vlm_loading.set(false);
                    let toast =
                        adw::Toast::new(&format!("Could not save description scope: {error}"));
                    toast.set_timeout(4);
                    overlay.add_toast(toast);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            vlm_idle.connect_value_notify(move |row| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.vlm_loading.get() {
                    return;
                }
                let minutes = row.value().round().max(0.0) as u64;
                if let Err(error) = ui.handle.set_vlm_idle_minutes(minutes) {
                    ui.vlm_loading.set(true);
                    row.set_value(ui.handle.vlm_idle_minutes() as f64);
                    ui.vlm_loading.set(false);
                    let toast =
                        adw::Toast::new(&format!("Could not save VLM idle timeout: {error}"));
                    toast.set_timeout(4);
                    overlay.add_toast(toast);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = vlm_server.clone();
            let stop = vlm_stop_button.clone();
            let restart = vlm_restart_button.clone();
            vlm_restart_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    row.set_subtitle("Starting VLM server…");
                    restart.set_sensitive(false);
                    stop.set_sensitive(false);
                    ui.handle.restart_vlm_server();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = vlm_server.clone();
            let stop = vlm_stop_button.clone();
            let restart = vlm_restart_button.clone();
            vlm_stop_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    row.set_subtitle("Stopping VLM server…");
                    restart.set_sensitive(false);
                    stop.set_sensitive(false);
                    ui.handle.stop_vlm_server();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = vlm_metadata.clone();
            let generate = vlm_generate_button.clone();
            let clear = vlm_clear_button.clone();
            vlm_generate_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    row.set_subtitle("Generating descriptions…");
                    generate.set_sensitive(false);
                    clear.set_sensitive(false);
                    ui.handle.generate_captions();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let row = vlm_metadata.clone();
            let clear = vlm_clear_button.clone();
            vlm_clear_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    row.set_subtitle("Clearing descriptions…");
                    clear.set_sensitive(false);
                    ui.handle.clear_captions();
                }
            });
        }

        let widgets = SettingsWidgets {
            toast,
            db_summary,
            db_storage,
            db_integrity,
            db_integrity_button,
            db_embeddings,
            db_reindex_button,
            db_maintenance,
            privacy_filters,
            privacy_excluded,
            hotkeys: hotkey_rows,
            hotkey_system,
            llama_runtime,
            llama_model,
            llama_mmproj,
            llama_server,
            llama_idle,
            llama_restart_button,
            llama_stop_button,
            vlm_model,
            vlm_server,
            vlm_actions,
            vlm_captions,
            vlm_caption_all,
            vlm_metadata,
            vlm_idle,
            vlm_restart_button,
            vlm_stop_button,
            vlm_generate_button,
            vlm_clear_button,
        };

        (page, widgets)
    }

    fn handle_settings_event(self: &Rc<Self>, event: SettingsEvent) {
        let Some(widgets) = self.settings.borrow().as_ref().cloned() else {
            return;
        };

        match event {
            SettingsEvent::Snapshot(snapshot) => {
                self.apply_settings_snapshot(&widgets, &snapshot);
            }
            SettingsEvent::Health(report) => {
                self.apply_settings_health(&widgets, &report);
            }
            SettingsEvent::Hotkeys(bindings) => {
                *self.hotkeys.borrow_mut() = bindings;
                self.refresh_hotkey_rows();
            }
            SettingsEvent::ReindexProgress {
                done,
                total,
                failed,
            } => {
                let suffix = if failed > 0 {
                    format!(" · {failed} failed")
                } else {
                    String::new()
                };
                widgets
                    .db_embeddings
                    .set_subtitle(&format!("Reindexing {done} of {total}…{suffix}"));
                widgets.db_reindex_button.set_sensitive(false);
            }
            SettingsEvent::ReindexFinished {
                indexed,
                failed,
                total,
                error,
            } => {
                self.reindex_active.set(false);
                widgets.db_reindex_button.set_sensitive(true);
                let text = if let Some(ref error) = error {
                    format!("Reindex failed: {error}")
                } else if total == 0 {
                    "Nothing to reindex".to_owned()
                } else if failed > 0 {
                    format!("Reindexed {indexed} of {total} · {failed} failed")
                } else {
                    format!("Reindexed {indexed} of {total}")
                };
                widgets.db_embeddings.set_subtitle(&text);
                self.settings_toast(&widgets, &text, failed > 0 || error.is_some());
                self.refresh(false);
            }
            SettingsEvent::CaptionProgress {
                done,
                total,
                failed,
            } => {
                let suffix = if failed > 0 {
                    format!(" · {failed} failed")
                } else {
                    String::new()
                };
                widgets
                    .vlm_metadata
                    .set_subtitle(&format!("Generating {done} of {total}…{suffix}"));
                widgets.vlm_generate_button.set_sensitive(false);
                widgets.vlm_clear_button.set_sensitive(false);
            }
            SettingsEvent::CaptionFinished {
                added,
                failed,
                total,
                error,
            } => {
                widgets.vlm_generate_button.set_sensitive(true);
                widgets.vlm_clear_button.set_sensitive(true);
                let text = if let Some(ref error) = error {
                    format!("Description generation failed: {error}")
                } else if total == 0 {
                    "No images need descriptions".to_owned()
                } else if failed > 0 {
                    format!("Described {added} of {total} · {failed} failed")
                } else {
                    format!("Described {added} of {total}")
                };
                widgets.vlm_metadata.set_subtitle(&text);
                self.settings_toast(&widgets, &text, failed > 0 || error.is_some());
                self.refresh(false);
            }
            SettingsEvent::Message { text, error } => {
                if self.reindex_active.get() && text.contains("Reindex") {
                    self.reindex_active.set(false);
                    widgets.db_reindex_button.set_sensitive(true);
                    widgets.db_embeddings.set_subtitle(&text);
                }
                if text.starts_with("Cleared ") || text.starts_with("Could not clear ") {
                    widgets.vlm_metadata.set_subtitle(&text);
                    widgets.vlm_generate_button.set_sensitive(true);
                    widgets.vlm_clear_button.set_sensitive(true);
                }
                if text.starts_with("Caption generation")
                    || text.starts_with("Captions need")
                    || text.starts_with("Enable Search descriptions")
                    || text.starts_with("Wait for caption")
                {
                    widgets.vlm_metadata.set_subtitle(&text);
                    widgets.vlm_generate_button.set_sensitive(true);
                    widgets.vlm_clear_button.set_sensitive(true);
                }
                if text.starts_with("Database check failed") {
                    widgets.db_integrity.set_subtitle("Check failed");
                    widgets.db_integrity_button.set_sensitive(true);
                }
                if text.starts_with("Could not read clipshot hotkeys") {
                    for row in widgets.hotkeys.values() {
                        row.row.set_subtitle("Unavailable");
                    }
                    widgets
                        .hotkey_system
                        .set_subtitle(&screenshot_system_state());
                }
                if text.starts_with("Database optimized")
                    || text.starts_with("Optimize failed")
                    || text.starts_with("Search index rebuilt")
                    || text.starts_with("Search index rebuild failed")
                {
                    widgets
                        .db_maintenance
                        .set_subtitle("Optimize the database or rebuild the full-text index.");
                }
                self.settings_toast(&widgets, &text, error);
            }
        }
    }

    fn begin_hotkey_record(self: &Rc<Self>, name: &str) {
        self.hotkey_recording.replace(Some(name.to_owned()));
        self.handle.pause_hotkeys(true);
        self.refresh_hotkey_rows();
    }

    fn cancel_hotkey_record(self: &Rc<Self>) {
        let was_recording = self.hotkey_recording.borrow_mut().take().is_some();
        if was_recording {
            self.handle.pause_hotkeys(false);
            self.refresh_hotkey_rows();
        }
    }

    fn commit_hotkey(self: &Rc<Self>, name: &str, accelerators: Vec<String>) {
        self.hotkey_recording.borrow_mut().take();
        self.handle.set_hotkey(name.to_owned(), accelerators);
        if let Some(widgets) = self.settings.borrow().as_ref() {
            if let Some(row) = widgets.hotkeys.get(name) {
                row.row.set_subtitle("Saving…");
            }
        }
    }

    fn reset_hotkey(self: &Rc<Self>, name: &str) {
        self.cancel_hotkey_record();
        self.handle.reset_hotkey(name.to_owned());
        if let Some(widgets) = self.settings.borrow().as_ref() {
            if let Some(row) = widgets.hotkeys.get(name) {
                row.row.set_subtitle("Resetting…");
            }
        }
    }

    fn restore_system_shortcuts(self: &Rc<Self>) {
        self.cancel_hotkey_record();
        let Some(settings) = system_settings("org.gnome.shell.keybindings") else {
            self.hotkey_message("Could not open GNOME keybinding settings", true);
            return;
        };
        for key in ["show-screenshot-ui", "screenshot", "screenshot-window"] {
            settings.reset(key);
        }

        self.handle.set_hotkeys(vec![
            ("capture-region-hotkey".to_owned(), Vec::new()),
            ("capture-window-hotkey".to_owned(), Vec::new()),
            ("capture-monitor-hotkey".to_owned(), Vec::new()),
        ]);
        self.refresh_hotkey_rows();
        self.hotkey_message(
            "GNOME screenshot shortcuts restored; clipshot screenshot hotkeys cleared",
            false,
        );
    }

    fn hotkey_message(self: &Rc<Self>, text: &str, error: bool) {
        if let Some(widgets) = self.settings.borrow().as_ref().cloned() {
            self.settings_toast(&widgets, text, error);
        }
    }

    fn refresh_hotkey_rows(self: &Rc<Self>) {
        let Some(widgets) = self.settings.borrow().as_ref().cloned() else {
            return;
        };
        let bindings = self.hotkeys.borrow().clone();
        let system = system_bindings();
        let recording = self.hotkey_recording.borrow().clone();

        for (name, row) in &widgets.hotkeys {
            let accelerators = bindings
                .iter()
                .find(|binding| binding.name == *name)
                .map(|binding| binding.accelerators.clone())
                .unwrap_or_default();

            if accelerators.is_empty() {
                row.value.set_text("Disabled");
                row.value.add_css_class("dim-label");
            } else {
                let display = accelerators
                    .iter()
                    .map(|accelerator| format_accelerator(accelerator))
                    .collect::<Vec<_>>()
                    .join(" / ");
                row.value.set_text(&display);
                row.value.remove_css_class("dim-label");
            }

            let subtitle = if recording.as_deref() == Some(name.as_str()) {
                "Press a shortcut… Escape cancels · Backspace clears · modifier-only keys are reserved"
                    .to_owned()
            } else {
                hotkey_status(name, &accelerators, &bindings, &system)
            };
            row.row.set_subtitle(&subtitle);
        }

        widgets
            .hotkey_system
            .set_subtitle(&screenshot_system_state());
    }

    fn apply_settings_snapshot(&self, widgets: &SettingsWidgets, snapshot: &SettingsSnapshot) {
        let stats = &snapshot.db.stats;
        widgets.db_summary.set_subtitle(&format!(
            "{} items · {} text · {} images · {} pinned",
            stats.items, stats.text_items, stats.image_items, stats.pinned
        ));
        widgets.db_storage.set_subtitle(&format!(
            "Database {} · images {} ({} files, {} missing)",
            format_bytes(snapshot.db.db_bytes),
            format_bytes(snapshot.db.image_bytes),
            snapshot.db.image_files,
            snapshot.db.missing_image_files
        ));
        widgets.db_storage.set_tooltip_text(Some(&snapshot.db.path));
        widgets.db_integrity_button.set_sensitive(true);
        if !self.reindex_active.get() {
            widgets.db_embeddings.set_subtitle(&format!(
                "{} vectors · {} missing",
                stats.vectors, stats.missing_vectors
            ));
            widgets.db_reindex_button.set_sensitive(true);
        }

        let llama = &snapshot.llama;
        widgets.llama_runtime.set_subtitle(
            llama
                .binary
                .as_deref()
                .unwrap_or("Not found — run ./scripts/fetch-llama.sh"),
        );
        widgets
            .llama_runtime
            .set_tooltip_text(llama.binary.as_deref());
        widgets.llama_model.set_subtitle(&format!(
            "{} · {}",
            file_label(&llama.embedder),
            if llama.embedder_ready {
                "ready"
            } else {
                "missing"
            }
        ));
        widgets.llama_model.set_tooltip_text(Some(&llama.embedder));
        widgets.llama_mmproj.set_subtitle(&format!(
            "{} · {}",
            file_label(&llama.mmproj),
            if llama.mmproj_ready {
                "ready"
            } else {
                "missing"
            }
        ));
        widgets.llama_mmproj.set_tooltip_text(Some(&format!(
            "{}\nImage embeddings fall back to OCR text when the projector is missing.\nLog: {}",
            llama.mmproj, llama.log_path
        )));

        let server = &llama.server;
        let server_text = if llama.binary.is_none() {
            "llama-server is not installed".to_owned()
        } else if server.running {
            let health = match server.healthy {
                Some(true) => "healthy",
                Some(false) => "unhealthy",
                None => "checking health",
            };
            format!(
                "Running on 127.0.0.1:{} · {} · {}",
                server.port.unwrap_or(0),
                if server.gpu { "GPU" } else { "CPU" },
                health
            )
        } else if !llama.embedder_ready {
            "Stopped · embedding model missing".to_owned()
        } else {
            "Stopped · starts on the next embedding/search".to_owned()
        };
        widgets.llama_server.set_subtitle(&server_text);
        widgets
            .llama_server
            .set_tooltip_text(Some(&format!("Log: {}", llama.log_path)));

        let can_start = llama.binary.is_some() && llama.embedder_ready;
        widgets.llama_restart_button.set_sensitive(can_start);
        widgets
            .llama_restart_button
            .set_label(if server.running { "Restart" } else { "Start" });
        widgets.llama_stop_button.set_sensitive(server.running);

        if !self.settings_idle_loading.get() && !widgets.llama_idle.has_focus() {
            let current = widgets.llama_idle.value().round() as u64;
            if current != snapshot.idle_minutes {
                self.settings_idle_loading.set(true);
                widgets.llama_idle.set_value(snapshot.idle_minutes as f64);
                self.settings_idle_loading.set(false);
            }
        }

        let vlm = &snapshot.vlm;
        widgets.vlm_model.set_subtitle(&format!(
            "{} · {}",
            file_label(&vlm.model),
            if vlm.model_ready {
                "ready"
            } else {
                "missing — run ./scripts/fetch-models.sh --vlm"
            }
        ));
        widgets.vlm_model.set_tooltip_text(Some(&format!(
            "{}\nProjector: {}\nLog: {}",
            vlm.model, vlm.mmproj, vlm.log_path
        )));

        let vlm_server_text = if vlm.binary.is_none() {
            "llama-server is not installed".to_owned()
        } else if vlm.server.running {
            let health = match vlm.server.healthy {
                Some(true) => "healthy",
                Some(false) => "unhealthy",
                None => "checking health",
            };
            format!(
                "Running on 127.0.0.1:{} · {} · {}",
                vlm.server.port.unwrap_or(0),
                if vlm.server.gpu { "GPU" } else { "CPU" },
                health
            )
        } else if !vlm.model_ready || !vlm.mmproj_ready {
            "Stopped · VLM model or projector missing".to_owned()
        } else {
            "Stopped · starts on the next action or description".to_owned()
        };
        widgets.vlm_server.set_subtitle(&vlm_server_text);
        widgets
            .vlm_server
            .set_tooltip_text(Some(&format!("Log: {}", vlm.log_path)));

        let vlm_can_start = vlm.binary.is_some() && vlm.model_ready && vlm.mmproj_ready;
        widgets.vlm_restart_button.set_sensitive(vlm_can_start);
        widgets.vlm_restart_button.set_label(if vlm.server.running {
            "Restart"
        } else {
            "Start"
        });
        widgets.vlm_stop_button.set_sensitive(vlm.server.running);

        self.vlm_loading.set(true);
        if widgets.vlm_actions.is_active() != vlm.actions {
            widgets.vlm_actions.set_active(vlm.actions);
        }
        if widgets.vlm_captions.is_active() != vlm.captions {
            widgets.vlm_captions.set_active(vlm.captions);
        }
        if widgets.vlm_caption_all.is_active() != vlm.caption_all {
            widgets.vlm_caption_all.set_active(vlm.caption_all);
        }
        self.vlm_loading.set(false);
        widgets.vlm_caption_all.set_sensitive(vlm.captions);

        widgets.vlm_metadata.set_subtitle(&format!(
            "{} of {} images described",
            vlm.caption_count, vlm.image_count
        ));
        widgets
            .vlm_generate_button
            .set_sensitive(vlm.model_ready && vlm.mmproj_ready && vlm.captions);
        widgets
            .vlm_clear_button
            .set_sensitive(vlm.caption_count > 0);

        if !self.vlm_loading.get() && !widgets.vlm_idle.has_focus() {
            let current = widgets.vlm_idle.value().round() as u64;
            if current != vlm.idle_minutes {
                self.vlm_loading.set(true);
                widgets.vlm_idle.set_value(vlm.idle_minutes as f64);
                self.vlm_loading.set(false);
            }
        }

        if !self.privacy_local_change.get() {
            self.privacy_loading.set(true);
            for (kind, _, _) in FILTER_ROWS {
                if let Some(row) = widgets.privacy_filters.get(&kind) {
                    let enabled = snapshot.privacy.is_enabled(kind);
                    if row.is_active() != enabled {
                        row.set_active(enabled);
                    }
                }
            }
            if !widgets.privacy_excluded.has_focus() {
                let expected = snapshot.privacy.excluded_apps.join(", ");
                if widgets.privacy_excluded.text().as_str() != expected {
                    widgets.privacy_excluded.set_text(&expected);
                }
            }
            self.privacy_loading.set(false);
        }
    }

    fn apply_settings_health(&self, widgets: &SettingsWidgets, report: &HealthReport) {
        widgets.db_integrity.set_subtitle(&report.summary);
        widgets.db_integrity_button.set_sensitive(true);
        self.settings_toast(
            widgets,
            if report.ok {
                "Database healthy"
            } else {
                "Database check found issues"
            },
            !report.ok,
        );
    }

    fn settings_toast(&self, widgets: &SettingsWidgets, text: &str, error: bool) {
        let toast = adw::Toast::new(text);
        toast.set_timeout(if error { 4 } else { 2 });
        widgets.toast.add_toast(toast);
    }

    fn save_excluded_apps(self: &Rc<Self>, row: &adw::EntryRow, overlay: &adw::ToastOverlay) {
        if self.privacy_loading.get() {
            return;
        }
        let apps = normalize_excluded_apps(parse_excluded_apps(&row.text()));
        row.set_text(&apps.join(", "));
        match self.handle.set_excluded_apps(apps) {
            Ok(()) => {
                self.privacy_local_change.set(true);
                let toast = adw::Toast::new("Excluded applications saved");
                toast.set_timeout(2);
                overlay.add_toast(toast);
            }
            Err(error) => {
                row.set_text(&self.handle.excluded_apps().join(", "));
                let toast = adw::Toast::new(&format!("Could not save exclusions: {error}"));
                toast.set_timeout(4);
                overlay.add_toast(toast);
            }
        }
        // Reload the normalized list (trimmed/deduplicated) or restore the old
        // one after a failure.
        self.handle.settings_snapshot();
    }

    fn vlm_menu_button(self: &Rc<Self>, item: &Item) -> gtk::MenuButton {
        let actions = gtk::gio::SimpleActionGroup::new();
        let id = item.id;
        for (name, _, action) in VLM_ACTIONS {
            let simple = gtk::gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            simple.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.start_vlm_action(id, action);
                }
            });
            actions.add_action(&simple);
        }

        let menu = gtk::gio::Menu::new();
        for (name, label, _) in VLM_ACTIONS {
            menu.append(Some(label), Some(&format!("preview.{name}")));
        }

        let button = gtk::MenuButton::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Extract with VLM")
            .build();
        button.insert_action_group("preview", Some(&actions));
        button.set_menu_model(Some(&menu));
        button.add_css_class("flat");
        button
    }

    fn start_vlm_action(self: &Rc<Self>, id: i64, action: ImageAction) {
        if self.vlm_busy.replace(true) {
            self.show_toast("An image action is already running");
            return;
        }
        self.show_toast(format!("Extracting {}…", action.label()));
        self.handle.run_vlm_action(id, action);
    }

    fn show_item_info(self: &Rc<Self>, id: i64) {
        let details = match self.db.item_details(id) {
            Ok(Some(details)) => details,
            Ok(None) => {
                self.show_toast("That item no longer exists");
                return;
            }
            Err(error) => {
                eprintln!("clipshot: reading item {id} details failed: {error}");
                self.show_toast("Could not read item details");
                return;
            }
        };

        let source = details
            .source_app
            .as_deref()
            .map(pretty_source)
            .unwrap_or_else(|| "Clipboard".to_owned());
        let subtitle = format!("{source} · {}", pretty_time(details.ts));
        let header = preview_header("More Info", &subtitle);

        let preferences = adw::PreferencesPage::new();
        let toast = adw::ToastOverlay::new();

        let item_group = adw::PreferencesGroup::builder().title("Item").build();
        item_group.add(&settings_row(
            "Type",
            if details.kind == "image" {
                "Image"
            } else {
                "Text"
            },
        ));
        item_group.add(&settings_row("Source", &source));
        item_group.add(&settings_row("Captured", &pretty_time(details.ts)));
        item_group.add(&settings_row(
            "Pinned",
            if details.pinned { "Yes" } else { "No" },
        ));
        item_group.add(&settings_row("Database ID", &details.id.to_string()));
        let hash = info_selectable_row("SHA-256", &details.sha256);
        hash.add_css_class("clipshot-info-mono");
        item_group.add(&hash);
        preferences.add(&item_group);

        if details.kind == "image" {
            let storage_group = adw::PreferencesGroup::builder().title("Storage").build();
            if let Some(path) = details.path.as_deref() {
                let path_row = info_selectable_row("Stored file", path);
                path_row.add_css_class("clipshot-info-mono");
                path_row.set_tooltip_text(Some(path));
                storage_group.add(&path_row);

                let metadata = std::fs::metadata(path);
                let file_size = metadata
                    .as_ref()
                    .map(|meta| format_bytes(meta.len()))
                    .unwrap_or_else(|_| "Missing file".to_owned());
                storage_group.add(&settings_row("File size", &file_size));

                let dimensions = image::image_dimensions(path)
                    .map(|(width, height)| format!("{width} × {height} px"))
                    .unwrap_or_else(|_| "Unavailable".to_owned());
                storage_group.add(&settings_row("Image size", &dimensions));
            } else {
                storage_group.add(&settings_row("Stored file", "Not stored"));
            }
            storage_group.add(&settings_row(
                "Thumbnail",
                &format_bytes(details.thumb_bytes as u64),
            ));
            preferences.add(&storage_group);
        }

        let index_group = adw::PreferencesGroup::builder()
            .title("Search indexes")
            .build();
        index_group.add(&settings_row(
            "Text embedding",
            &match details.vector_dims {
                Some(dims) => format!("{dims} dimensions"),
                None => "Missing".to_owned(),
            },
        ));

        if details.kind == "image" {
            if let Some(ocr) = details.ocr_text.as_deref() {
                let ocr_row = info_selectable_row("OCR text", ocr);
                ocr_row.set_subtitle_lines(0);
                let copy = gtk::Button::builder()
                    .icon_name("edit-copy-symbolic")
                    .tooltip_text("Copy OCR text")
                    .build();
                copy.add_css_class("flat");
                {
                    let weak = Rc::downgrade(self);
                    let overlay = toast.clone();
                    let text = ocr.to_owned();
                    copy.connect_clicked(move |_| {
                        if let Some(ui) = weak.upgrade() {
                            ui.handle.copy_text(text.clone());
                            let toast = adw::Toast::new("OCR text copied");
                            toast.set_timeout(2);
                            overlay.add_toast(toast);
                        }
                    });
                }
                ocr_row.add_suffix(&copy);
                index_group.add(&ocr_row);
            } else {
                index_group.add(&settings_row("OCR text", "None"));
            }

            if let Some(caption) = details.caption.as_deref() {
                let caption_row = info_selectable_row("Search description", caption);
                caption_row.set_subtitle_lines(0);
                let copy = gtk::Button::builder()
                    .icon_name("edit-copy-symbolic")
                    .tooltip_text("Copy description")
                    .build();
                copy.add_css_class("flat");
                {
                    let weak = Rc::downgrade(self);
                    let overlay = toast.clone();
                    let text = caption.to_owned();
                    copy.connect_clicked(move |_| {
                        if let Some(ui) = weak.upgrade() {
                            ui.handle.copy_text(text.clone());
                            let toast = adw::Toast::new("Description copied");
                            toast.set_timeout(2);
                            overlay.add_toast(toast);
                        }
                    });
                }
                caption_row.add_suffix(&copy);
                index_group.add(&caption_row);

                let model = format!(
                    "{} · prompt v{}",
                    details.caption_model.as_deref().unwrap_or("unknown"),
                    details.caption_prompt_version.unwrap_or(0)
                );
                index_group.add(&settings_row("Description model", &model));
                if let Some(created) = details.caption_created_at {
                    index_group.add(&settings_row("Described", &pretty_time(created)));
                }
                index_group.add(&settings_row(
                    "Description embedding",
                    &match details.caption_vector_dims {
                        Some(dims) => format!("{dims} dimensions"),
                        None => "Missing".to_owned(),
                    },
                ));
            } else {
                index_group.add(&settings_row("Search description", "Not described"));
            }
        } else {
            index_group.add(&settings_row(
                "Text",
                &format!(
                    "{} characters · {} bytes",
                    details.text_chars, details.text_bytes
                ),
            ));
        }
        preferences.add(&index_group);

        toast.set_child(Some(&preferences));
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_top_bar_style(adw::ToolbarStyle::Raised);
        toolbar.set_content(Some(&toast));

        let generation = self.preview_generation.get().wrapping_add(1);
        self.preview_generation.set(generation);
        let tag = format!("info-{generation}");
        let page = adw::NavigationPage::builder()
            .tag(&tag)
            .title("More Info")
            .child(&toolbar)
            .build();
        self.present_preview(page);
    }

    fn show_text_preview(self: &Rc<Self>, item: &Item) {
        let Some(text) = item.text.clone() else {
            return;
        };

        let header = preview_header("Text preview", &item_meta(item));
        let copy_button = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text("Copy text")
            .build();
        copy_button.add_css_class("flat");
        header.pack_end(&copy_button);

        let view = gtk::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(16)
            .bottom_margin(16)
            .left_margin(16)
            .right_margin(16)
            .build();
        view.buffer().set_text(&text);
        view.add_css_class("clipshot-preview-text");

        let scrolled = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .child(&view)
            .build();
        let toast = adw::ToastOverlay::new();
        toast.set_child(Some(&scrolled));

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_top_bar_style(adw::ToolbarStyle::Raised);
        toolbar.set_content(Some(&toast));

        let page = adw::NavigationPage::builder()
            .tag("preview")
            .title("Text preview")
            .child(&toolbar)
            .build();

        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            copy_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.handle.copy_text(text.clone());
                    let toast = adw::Toast::new("Copied to clipboard");
                    toast.set_timeout(2);
                    overlay.add_toast(toast);
                }
            });
        }

        self.present_preview(page);
    }

    fn show_vlm_result(self: &Rc<Self>, item: &Item, action: ImageAction, text: &str) {
        let title = format!("VLM · {}", action.label());
        let header = preview_header(&title, &item_meta(item));
        let copy_button = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text("Copy result")
            .build();
        copy_button.add_css_class("flat");
        header.pack_end(&copy_button);

        let view = gtk::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(16)
            .bottom_margin(16)
            .left_margin(16)
            .right_margin(16)
            .build();
        view.buffer().set_text(text);
        view.add_css_class("clipshot-preview-text");
        if matches!(
            action,
            ImageAction::Code | ImageAction::Latex | ImageAction::Json
        ) {
            view.add_css_class("clipshot-preview-mono");
        }

        let scrolled = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .child(&view)
            .build();
        let toast = adw::ToastOverlay::new();
        toast.set_child(Some(&scrolled));

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_top_bar_style(adw::ToolbarStyle::Raised);
        toolbar.set_content(Some(&toast));

        let generation = self.preview_generation.get().wrapping_add(1);
        self.preview_generation.set(generation);
        let tag = format!("vlm-{generation}");
        let page = adw::NavigationPage::builder()
            .tag(&tag)
            .title(action.label())
            .child(&toolbar)
            .build();

        {
            let weak = Rc::downgrade(self);
            let overlay = toast.clone();
            let copy_text = text.to_owned();
            copy_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.handle.copy_text(copy_text.clone());
                    let toast = adw::Toast::new("Copied to clipboard");
                    toast.set_timeout(2);
                    overlay.add_toast(toast);
                }
            });
        }

        self.present_preview(page);
    }
    fn show_image_preview(self: &Rc<Self>, item: &Item) {
        let Some(path) = item
            .path
            .as_deref()
            .filter(|path| std::path::Path::new(path).is_file())
            .map(str::to_owned)
        else {
            self.show_image_preview_fallback(item);
            return;
        };
        let Ok((image_w, image_h)) = image::image_dimensions(&path) else {
            self.show_image_preview_fallback(item);
            return;
        };

        let picture = gtk::Picture::for_filename(&path);
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.set_can_shrink(true);
        picture.set_halign(gtk::Align::Center);
        picture.set_valign(gtk::Align::Center);
        picture.set_size_request(image_w as i32, image_h as i32);
        picture.set_cursor_from_name(Some("grab"));

        let zoom = Rc::new(Cell::new(1.0f64));
        let crop_mode = Rc::new(Cell::new(false));
        let crop_display = Rc::new(Cell::new(None::<(f64, f64, f64, f64)>));
        let crop_start = Rc::new(Cell::new(None::<(f64, f64)>));

        let selection = gtk::Box::new(gtk::Orientation::Vertical, 0);
        selection.add_css_class("clipshot-crop-selection");
        selection.set_visible(false);
        let crop_fixed = gtk::Fixed::new();
        crop_fixed.set_halign(gtk::Align::Fill);
        crop_fixed.set_valign(gtk::Align::Fill);
        crop_fixed.set_hexpand(true);
        crop_fixed.set_vexpand(true);
        crop_fixed.set_size_request(image_w as i32, image_h as i32);
        crop_fixed.set_can_target(false);
        crop_fixed.set_cursor_from_name(Some("crosshair"));
        crop_fixed.put(&selection, 0.0, 0.0);

        let content = gtk::Overlay::new();
        content.set_child(Some(&picture));
        content.add_overlay(&crop_fixed);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&content)
            .build();
        scrolled.set_hexpand(true);
        scrolled.set_vexpand(true);
        scrolled.set_kinetic_scrolling(false);
        scrolled.add_css_class("clipshot-preview");

        let zoom_out = preview_tool_button("zoom-out-symbolic", "Zoom out");
        let zoom_label = gtk::Label::new(Some("100%"));
        zoom_label.add_css_class("caption");
        zoom_label.add_css_class("clipshot-zoom-label");
        let zoom_in = preview_tool_button("zoom-in-symbolic", "Zoom in");
        let fit = gtk::Button::with_label("Fit");
        fit.add_css_class("flat");
        let one_to_one = gtk::Button::with_label("1:1");
        one_to_one.add_css_class("flat");
        let copy = preview_tool_button("edit-copy-symbolic", "Copy image");
        let crop = preview_tool_button("crop-symbolic", "Crop image");
        let save = preview_tool_button("document-save-symbolic", "Save image as…");
        let crop_size = gtk::Label::new(Some("Drag to select"));
        crop_size.add_css_class("caption");
        crop_size.add_css_class("clipshot-zoom-label");
        crop_size.set_visible(false);
        let cancel_crop = gtk::Button::with_label("Cancel");
        cancel_crop.add_css_class("flat");
        cancel_crop.set_visible(false);

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        bar.add_css_class("clipshot-image-toolbar");
        bar.set_halign(gtk::Align::Center);
        bar.set_valign(gtk::Align::End);
        bar.set_margin_bottom(18);
        bar.set_margin_start(12);
        bar.set_margin_end(12);
        bar.append(&zoom_out);
        bar.append(&zoom_label);
        bar.append(&zoom_in);
        bar.append(&fit);
        bar.append(&one_to_one);
        bar.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        bar.append(&copy);
        bar.append(&crop);
        bar.append(&save);
        bar.append(&crop_size);
        bar.append(&cancel_crop);

        let toolbar_overlay = gtk::Overlay::new();
        toolbar_overlay.set_child(Some(&scrolled));
        toolbar_overlay.add_overlay(&bar);

        let apply_zoom: Rc<dyn Fn(f64)> = {
            let picture = picture.clone();
            let crop_fixed = crop_fixed.clone();
            let zoom_label = zoom_label.clone();
            let zoom = zoom.clone();
            let crop_display = crop_display.clone();
            let selection = selection.clone();
            let crop_size = crop_size.clone();
            Rc::new(move |next: f64| {
                let value = next.clamp(0.02, 8.0);
                zoom.set(value);
                let width = ((image_w as f64 * value).round() as i32).max(1);
                let height = ((image_h as f64 * value).round() as i32).max(1);
                picture.set_size_request(width, height);
                crop_fixed.set_size_request(width, height);
                zoom_label.set_text(&format!("{:.0}%", value * 100.0));
                crop_display.set(None);
                selection.set_visible(false);
                crop_size.set_text("");
            })
        };

        let initialized = Rc::new(Cell::new(false));
        {
            let weak_zoom = Rc::downgrade(&initialized);
            let apply = apply_zoom.clone();
            let attempts = Rc::new(Cell::new(0u32));
            scrolled.connect_map(move |scrolled| {
                if weak_zoom.upgrade().is_some_and(|flag| flag.get()) {
                    return;
                }
                let scrolled = scrolled.clone();
                let initialized = weak_zoom.clone();
                let apply = apply.clone();
                let attempts = attempts.clone();
                glib::timeout_add_local(std::time::Duration::from_millis(30), move || {
                    attempts.set(attempts.get() + 1);
                    if initialized.upgrade().is_some_and(|flag| flag.get())
                        || !scrolled.is_mapped()
                        || attempts.get() > 40
                    {
                        return glib::ControlFlow::Break;
                    }
                    let width = scrolled.width();
                    let height = scrolled.height();
                    if width > 80 && height > 80 {
                        if let Some(flag) = initialized.upgrade() {
                            flag.set(true);
                        }
                        apply(fit_zoom(
                            (width - 32).max(1) as f64,
                            (height - 32).max(1) as f64,
                            image_w,
                            image_h,
                        ));
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                });
            });
        }

        {
            let apply = apply_zoom.clone();
            let scrolled = scrolled.clone();
            fit.connect_clicked(move |_| {
                let width = (scrolled.width() - 32).max(1) as f64;
                let height = (scrolled.height() - 32).max(1) as f64;
                apply(fit_zoom(width, height, image_w, image_h));
            });
        }
        {
            let apply = apply_zoom.clone();
            let zoom = zoom.clone();
            zoom_out.connect_clicked(move |_| apply(zoom.get() / 1.25));
        }
        {
            let apply = apply_zoom.clone();
            let zoom = zoom.clone();
            zoom_in.connect_clicked(move |_| apply(zoom.get() * 1.25));
        }
        {
            let apply = apply_zoom.clone();
            one_to_one.connect_clicked(move |_| apply(1.0));
        }

        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let drag_start = Rc::new(Cell::new((0.0f64, 0.0f64)));
        {
            let hadjustment = scrolled.hadjustment();
            let vadjustment = scrolled.vadjustment();
            let start = drag_start.clone();
            let crop_mode = crop_mode.clone();
            let start_begin = start.clone();
            let hadjustment_begin = hadjustment.clone();
            let vadjustment_begin = vadjustment.clone();
            let crop_mode_begin = crop_mode.clone();
            drag.connect_drag_begin(move |gesture, _, _| {
                if crop_mode_begin.get() {
                    return;
                }
                let _ = gesture.set_state(gtk::EventSequenceState::Claimed);
                start_begin.set((hadjustment_begin.value(), vadjustment_begin.value()));
            });
            drag.connect_drag_update(move |_, offset_x, offset_y| {
                if crop_mode.get() {
                    return;
                }
                hadjustment.set_value((start.get().0 - offset_x).round().max(hadjustment.lower()));
                vadjustment.set_value((start.get().1 - offset_y).round().max(vadjustment.lower()));
            });
        }
        // Attach the pan gesture to the stationary scrolled window, not the
        // moving picture. A gesture on the picture changes its own coordinate
        // basis as it scrolls, which makes the image appear to chase itself.
        scrolled.add_controller(drag);

        let crop_gesture = gtk::GestureDrag::new();
        {
            let crop_mode_begin = crop_mode.clone();
            let crop_start_begin = crop_start.clone();
            let crop_display_begin = crop_display.clone();
            let selection_begin = selection.clone();
            let crop_size_begin = crop_size.clone();
            crop_gesture.connect_drag_begin(move |_, x, y| {
                if !crop_mode_begin.get() {
                    return;
                }
                crop_start_begin.set(Some((x, y)));
                crop_display_begin.set(None);
                selection_begin.set_visible(false);
                crop_size_begin.set_text("Drag to select");
            });

            let crop_mode_update = crop_mode.clone();
            let crop_start_update = crop_start.clone();
            let crop_display_update = crop_display.clone();
            let selection_update = selection.clone();
            let crop_fixed_update = crop_fixed.clone();
            let crop_size_update = crop_size.clone();
            let zoom_update = zoom.clone();
            crop_gesture.connect_drag_update(move |_, offset_x, offset_y| {
                if !crop_mode_update.get() {
                    return;
                }
                let Some((start_x, start_y)) = crop_start_update.get() else {
                    return;
                };
                let scale = zoom_update.get();
                let display_w = image_w as f64 * scale;
                let display_h = image_h as f64 * scale;
                let x0 = start_x.min(start_x + offset_x).clamp(0.0, display_w);
                let y0 = start_y.min(start_y + offset_y).clamp(0.0, display_h);
                let x1 = start_x.max(start_x + offset_x).clamp(0.0, display_w);
                let y1 = start_y.max(start_y + offset_y).clamp(0.0, display_h);
                let width = x1 - x0;
                let height = y1 - y0;
                if width < 1.0 || height < 1.0 {
                    crop_display_update.set(None);
                    selection_update.set_visible(false);
                    return;
                }
                crop_display_update.set(Some((x0, y0, width, height)));
                crop_fixed_update.move_(&selection_update, x0.round(), y0.round());
                selection_update.set_size_request(width.round() as i32, height.round() as i32);
                selection_update.set_visible(true);
                if let Some(source) =
                    source_crop_rect((x0, y0, width, height), scale, image_w, image_h)
                {
                    crop_size_update.set_text(&format!("{} × {}", source.width, source.height));
                }
            });

            let crop_mode_end = crop_mode.clone();
            let crop_display_end = crop_display.clone();
            let selection_end = selection.clone();
            let crop_size_end = crop_size.clone();
            crop_gesture.connect_drag_end(move |_, _, _| {
                if !crop_mode_end.get() {
                    return;
                }
                if let Some((_, _, width, height)) = crop_display_end.get() {
                    if width < 4.0 || height < 4.0 {
                        crop_display_end.set(None);
                        selection_end.set_visible(false);
                        crop_size_end.set_text("Drag to select");
                    }
                }
            });
        }
        crop_fixed.add_controller(crop_gesture);

        let set_crop_mode: Rc<dyn Fn(bool)> = {
            let crop_mode = crop_mode.clone();
            let crop_fixed = crop_fixed.clone();
            let crop_display = crop_display.clone();
            let selection = selection.clone();
            let crop_size = crop_size.clone();
            let cancel_crop = cancel_crop.clone();
            let copy = copy.clone();
            let save = save.clone();
            let zoom_controls = vec![
                zoom_out.clone(),
                zoom_in.clone(),
                fit.clone(),
                one_to_one.clone(),
            ];
            Rc::new(move |active: bool| {
                crop_mode.set(active);
                crop_fixed.set_can_target(active);
                cancel_crop.set_visible(active);
                crop_size.set_visible(active);
                for control in &zoom_controls {
                    control.set_sensitive(!active);
                }
                if active {
                    crop_size.set_text("Drag to select");
                } else {
                    crop_display.set(None);
                    selection.set_visible(false);
                    crop_size.set_text("");
                }
                copy.set_tooltip_text(Some(if active { "Copy crop" } else { "Copy image" }));
                save.set_tooltip_text(Some(if active {
                    "Save crop as…"
                } else {
                    "Save image as…"
                }));
            })
        };
        {
            let set_crop_mode = set_crop_mode.clone();
            let crop_mode = crop_mode.clone();
            crop.connect_clicked(move |_| set_crop_mode(!crop_mode.get()));
        }
        {
            let set_crop_mode = set_crop_mode.clone();
            cancel_crop.connect_clicked(move |_| set_crop_mode(false));
        }

        let crop_for_action: Rc<dyn Fn() -> Result<Option<CropRect>, &'static str>> = {
            let crop_mode = crop_mode.clone();
            let crop_display = crop_display.clone();
            let zoom = zoom.clone();
            Rc::new(move || {
                if !crop_mode.get() {
                    return Ok(None);
                }
                let Some(display) = crop_display.get() else {
                    return Err("Drag to select an area first");
                };
                source_crop_rect(display, zoom.get(), image_w, image_h)
                    .ok_or("Selection is too small")
                    .map(Some)
            })
        };

        {
            let handle = self.handle.clone();
            let path = path.clone();
            let crop_for_action = crop_for_action.clone();
            copy.connect_clicked(move |_| {
                let crop = match crop_for_action() {
                    Ok(crop) => crop,
                    Err(message) => {
                        handle.toast(message);
                        return;
                    }
                };
                let handle = handle.clone();
                let path = path.clone();
                std::thread::spawn(move || {
                    match clipboard_image(std::path::Path::new(&path), crop) {
                        Ok(image) => handle.copy_image(image.bytes, image.mime),
                        Err(error) => {
                            eprintln!("clipshot: encoding image copy failed: {error}");
                            handle.toast("Could not encode image");
                        }
                    }
                });
            });
        }

        {
            let handle = self.handle.clone();
            let path = path.clone();
            let crop_for_action = crop_for_action.clone();
            let window = self.window.clone();
            let item_id = item.id;
            save.connect_clicked(move |_| {
                let crop = match crop_for_action() {
                    Ok(crop) => crop,
                    Err(message) => {
                        handle.toast(message);
                        return;
                    }
                };
                let default_name = if crop.is_some() {
                    format!("clipshot-{item_id}-crop.png")
                } else {
                    format!("clipshot-{item_id}.png")
                };
                let dialog = gtk::FileDialog::builder()
                    .title("Save image")
                    .initial_name(&default_name)
                    .build();
                let pictures = gtk::glib::user_special_dir(gtk::glib::UserDirectory::Pictures)
                    .unwrap_or_else(|| gtk::glib::home_dir().join("Pictures"));
                let directory = pictures.join("clipshot");
                let _ = std::fs::create_dir_all(&directory);
                dialog.set_initial_folder(Some(&gtk::gio::File::for_path(directory)));
                let handle = handle.clone();
                let path = path.clone();
                let keep_dialog = dialog.clone();
                dialog.save(
                    Some(&window),
                    None::<&gtk::gio::Cancellable>,
                    move |result| {
                        let _keep_dialog = keep_dialog;
                        let Ok(file) = result else {
                            return;
                        };
                        let Some(destination) = file.path() else {
                            handle.toast("Could not choose a file");
                            return;
                        };
                        let destination = normalize_save_path(&destination);
                        if destination == std::path::Path::new(&path) {
                            handle.toast("Choose a different file name");
                            return;
                        }
                        let handle = handle.clone();
                        let path = path.clone();
                        std::thread::spawn(move || {
                            match save_image_file(std::path::Path::new(&path), crop, &destination) {
                                Ok(()) => handle.toast("Image saved"),
                                Err(error) => {
                                    eprintln!("clipshot: saving image failed: {error}");
                                    handle.toast("Could not save image");
                                }
                            }
                        });
                    },
                );
            });
        }

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let apply = apply_zoom.clone();
            let zoom = zoom.clone();
            let crop_mode = crop_mode.clone();
            scroll.connect_scroll(move |_controller, _dx, dy| {
                if crop_mode.get() || dy.abs() < f64::EPSILON {
                    return glib::Propagation::Proceed;
                }
                let factor = (1.0 - dy * 0.12).clamp(0.8, 1.25);
                apply(zoom.get() * factor);
                glib::Propagation::Stop
            });
        }
        scrolled.add_controller(scroll);

        let header = preview_header("Image preview", &item_meta(item));
        if self.handle.vlm_actions_enabled() {
            header.pack_end(&self.vlm_menu_button(item));
        }

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_top_bar_style(adw::ToolbarStyle::Raised);
        toolbar.set_content(Some(&toolbar_overlay));

        let page = adw::NavigationPage::builder()
            .tag("preview")
            .title("Image preview")
            .child(&toolbar)
            .build();

        self.present_preview(page);
    }

    fn show_image_preview_fallback(self: &Rc<Self>, item: &Item) {
        let surface = gtk::Box::new(gtk::Orientation::Vertical, 0);
        surface.add_css_class("clipshot-preview");
        surface.set_vexpand(true);
        surface.set_hexpand(true);

        let texture = item.thumb.as_ref().and_then(|bytes| {
            gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes.clone())).ok()
        });
        if let Some(texture) = texture {
            let picture = gtk::Picture::for_paintable(&texture);
            picture.set_content_fit(gtk::ContentFit::Contain);
            picture.set_hexpand(true);
            picture.set_vexpand(true);
            picture.set_margin_top(12);
            picture.set_margin_bottom(12);
            picture.set_margin_start(12);
            picture.set_margin_end(12);
            surface.append(&picture);
        } else {
            let fallback = adw::StatusPage::new();
            fallback.set_icon_name(Some("image-missing-symbolic"));
            fallback.set_title("Preview unavailable");
            fallback.set_description(Some("The stored image file is missing."));
            fallback.set_vexpand(true);
            surface.append(&fallback);
        }

        let header = preview_header("Image preview", &item_meta(item));
        if self.handle.vlm_actions_enabled() {
            header.pack_end(&self.vlm_menu_button(item));
        }
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_top_bar_style(adw::ToolbarStyle::Raised);
        toolbar.set_content(Some(&surface));

        let page = adw::NavigationPage::builder()
            .tag("preview")
            .title("Image preview")
            .child(&toolbar)
            .build();
        self.present_preview(page);
    }

    fn show_toast(&self, message: impl AsRef<str>) {
        let toast = adw::Toast::new(message.as_ref());
        toast.set_timeout(2);
        self.toast.add_toast(toast);
    }

    fn update_count(&self, n: usize) {
        let noun = if self.search.text().trim().is_empty() {
            "item"
        } else {
            "result"
        };
        let plural = if n == 1 { "" } else { "s" };
        let paused = if self.paused.get() { " · paused" } else { "" };
        self.count.set_text(&format!("{n} {noun}{plural}{paused}"));
    }

    fn update_selection_actions(&self) {
        let items = self.selected_items();
        let count = items.len();
        if count < 2 {
            self.selection_bar.set_visible(false);
            return;
        }

        self.selection_bar.set_visible(true);
        self.selection_label.set_text(&format!("{count} selected"));

        let text_count = items
            .iter()
            .filter(|item| item.kind == "text" && item.text.is_some())
            .count();
        self.selection_copy.set_visible(text_count > 0);

        let all_pinned = items.iter().all(|item| item.pinned);
        self.selection_pin
            .set_label(if all_pinned { "Unpin" } else { "Pin" });
        self.selection_forget.set_label(&format!("Forget {count}"));
    }

    fn update_hint_text(&self) {
        let selected = self.selected_items();
        if selected.len() > 1 {
            self.hint.set_text("Delete to forget · Ctrl+A select all");
            return;
        }
        if selected.is_empty() {
            self.hint.set_text("↑↓ select · Ctrl+A select all");
            return;
        }
        let image = selected
            .first()
            .map(|item| item.kind == "image")
            .unwrap_or(false);
        self.hint.set_text(if image {
            "↑↓ select · Enter preview · Ctrl+P pin"
        } else {
            "↑↓ select · Enter paste · Ctrl+P pin"
        });
    }

    fn show_empty_state(self: &Rc<Self>) {
        let query = self.search.text().trim().to_string();
        let filter = self.filter.get();
        let mut button = None;

        let (icon, title, description) = if !query.is_empty() {
            let shown = truncate(&query, 40);
            button = Some(self.clear_search_button());
            (
                "edit-find-symbolic",
                "No matches".to_owned(),
                format!("Nothing matches “{shown}”. Try another word, or clear the search."),
            )
        } else {
            match filter {
                Filter::All => (
                    "edit-copy-symbolic",
                    "Clipboard history is empty".to_owned(),
                    "Copy text or an image in any app and it will show up here.".to_owned(),
                ),
                Filter::Text => (
                    "insert-text-symbolic",
                    "No text items".to_owned(),
                    "Copy text in any app and it will appear here.".to_owned(),
                ),
                Filter::Images => (
                    "insert-image-symbolic",
                    "No images yet".to_owned(),
                    "Copy an image or take a screenshot. Images are searchable by their contents."
                        .to_owned(),
                ),
                Filter::Pinned => (
                    "view-pin-symbolic",
                    "No pinned items".to_owned(),
                    "Pin an item to keep it at the top. Pinned items are never pruned.".to_owned(),
                ),
            }
        };

        if query.is_empty() && filter != Filter::All {
            button = Some(self.show_all_button());
        }

        self.empty.set_icon_name(Some(icon));
        self.empty.set_title(&title);
        self.empty.set_description(Some(&description));
        match button {
            Some(button) => self.empty.set_child(Some(&button)),
            None => self.empty.set_child(None::<&gtk::Widget>),
        }
        self.stack.set_visible_child_name("empty");
    }

    fn clear_search_button(self: &Rc<Self>) -> gtk::Button {
        let button = gtk::Button::with_label("Clear Search");
        button.set_halign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.search.set_text("");
                ui.search.grab_focus();
            }
        });
        button
    }

    fn show_all_button(self: &Rc<Self>) -> gtk::Button {
        let button = gtk::Button::with_label("Show All Items");
        button.set_halign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.filter_all.set_active(true);
                ui.search.grab_focus();
            }
        });
        button
    }

    fn show_error_state(self: &Rc<Self>) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        *self.items.borrow_mut() = Vec::new();
        self.embedding_badges.borrow_mut().clear();
        self.described_badges.borrow_mut().clear();
        self.thumbnails.borrow_mut().clear();

        self.empty.set_icon_name(Some("dialog-error-symbolic"));
        self.empty.set_title("Couldn't read clipboard history");
        self.empty.set_description(Some(
            "The history database could not be read. Check the journal for details.",
        ));

        let retry = gtk::Button::with_label("Retry");
        retry.set_halign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        retry.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.refresh_view(true);
            }
        });

        self.empty.set_child(Some(&retry));
        self.stack.set_visible_child_name("empty");
        self.count.set_text("History unavailable");
        self.selection_bar.set_visible(false);
    }

    fn toggle_pause(self: &Rc<Self>) {
        let next = !self.paused.get();
        self.apply_paused(next);
        self.handle.set_paused(next);
    }

    fn apply_paused(self: &Rc<Self>, paused: bool) {
        let changed = self.paused.replace(paused) != paused;
        self.update_pause_controls();
        self.update_count(self.items.borrow().len());
        if changed {
            self.show_toast(if paused {
                "Clipboard recording paused"
            } else {
                "Clipboard recording resumed"
            });
        }
    }

    fn update_pause_controls(&self) {
        let paused = self.paused.get();
        self.banner.set_revealed(paused);
        if paused {
            self.pause_button
                .set_icon_name("media-playback-start-symbolic");
            self.pause_button.set_tooltip_text(Some("Resume recording"));
        } else {
            self.pause_button
                .set_icon_name("media-playback-pause-symbolic");
            self.pause_button.set_tooltip_text(Some("Pause recording"));
        }
    }
}

const SYSTEM_SCHEMAS: [&str; 4] = [
    "org.gnome.shell.keybindings",
    "org.gnome.desktop.wm.keybindings",
    "org.gnome.settings-daemon.plugins.media-keys",
    "org.gnome.mutter.keybindings",
];

fn hotkey_label(name: &str) -> &str {
    HOTKEY_ACTIONS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, label)| *label)
        .unwrap_or(name)
}

fn canonical_accelerator(accelerator: &str) -> Option<String> {
    let (key, modifiers) = gtk::accelerator_parse(accelerator)?;
    let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
    Some(gtk::accelerator_name(key, modifiers).to_string())
}

fn format_accelerator(accelerator: &str) -> String {
    match gtk::accelerator_parse(accelerator) {
        Some((key, modifiers)) => gtk::accelerator_get_label(key, modifiers).to_string(),
        None => accelerator.to_owned(),
    }
}

fn hotkey_status(
    name: &str,
    accelerators: &[String],
    bindings: &[HotkeyBinding],
    system: &[SystemBinding],
) -> String {
    if accelerators.is_empty() {
        return "No shortcut assigned".to_owned();
    }
    let own: HashSet<String> = accelerators
        .iter()
        .filter_map(|accelerator| canonical_accelerator(accelerator))
        .collect();
    if own.is_empty() {
        return "Unrecognized shortcut".to_owned();
    }

    for other in bindings {
        if other.name == name {
            continue;
        }
        let other_set: HashSet<String> = other
            .accelerators
            .iter()
            .filter_map(|accelerator| canonical_accelerator(accelerator))
            .collect();
        if own.intersection(&other_set).next().is_some() {
            return format!("Also used by {}", hotkey_label(&other.name));
        }
    }

    for binding in system {
        if let Some(accelerator) = canonical_accelerator(&binding.accelerator) {
            if own.contains(&accelerator) {
                return format!("Conflicts with {}", binding.label);
            }
        }
    }

    "Active".to_owned()
}

fn system_settings(id: &str) -> Option<gtk::gio::Settings> {
    let source = gtk::gio::SettingsSchemaSource::default()?;
    let schema = source.lookup(id, true)?;
    Some(gtk::gio::Settings::new_full(
        &schema,
        None::<&gtk::gio::SettingsBackend>,
        None::<&str>,
    ))
}

fn variant_accels(value: &gtk::glib::Variant) -> Vec<String> {
    match value.type_().as_str() {
        "as" => value.get::<Vec<String>>().unwrap_or_default(),
        "s" => value
            .get::<String>()
            .map(|accelerator| vec![accelerator])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn system_setting_accels(id: &str, key: &str) -> Vec<String> {
    system_settings(id)
        .map(|settings| variant_accels(&settings.value(key)))
        .unwrap_or_default()
}

fn system_bindings() -> Vec<SystemBinding> {
    let mut bindings = Vec::new();
    for schema in SYSTEM_SCHEMAS {
        let Some(settings) = system_settings(schema) else {
            continue;
        };
        let Some(schema_info) = settings.settings_schema() else {
            continue;
        };
        for key in schema_info.list_keys() {
            let key = key.as_str();
            for accelerator in variant_accels(&settings.value(key)) {
                if accelerator.trim().is_empty() {
                    continue;
                }
                bindings.push(SystemBinding {
                    label: system_label(schema, key),
                    accelerator,
                });
            }
        }
    }
    bindings
}

fn system_label(schema: &str, key: &str) -> String {
    let group = match schema {
        "org.gnome.shell.keybindings" => "GNOME Shell",
        "org.gnome.desktop.wm.keybindings" => "GNOME window manager",
        "org.gnome.settings-daemon.plugins.media-keys" => "GNOME media keys",
        "org.gnome.mutter.keybindings" => "GNOME Mutter",
        _ => "GNOME",
    };
    format!("{group}: {}", key.replace('-', " "))
}

fn screenshot_system_state() -> String {
    let mut parts = Vec::new();
    for (key, label) in [
        ("show-screenshot-ui", "UI"),
        ("screenshot", "Screenshot"),
        ("screenshot-window", "Window"),
    ] {
        let accelerators = system_setting_accels("org.gnome.shell.keybindings", key);
        match accelerators.first() {
            Some(accelerator) => {
                parts.push(format!("{label}: {}", format_accelerator(accelerator)))
            }
            None => parts.push(format!("{label}: unbound")),
        }
    }
    parts.join(" · ")
}

fn settings_row(title: &str, subtitle: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .subtitle_lines(2)
        .build()
}

fn info_selectable_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = settings_row(title, subtitle);
    row.set_subtitle_selectable(true);
    row
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn file_label(path: &str) -> &str {
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

fn parse_excluded_apps(text: &str) -> Vec<String> {
    text.split([',', '\n'])
        .map(str::trim)
        .filter(|app| !app.is_empty())
        .map(str::to_owned)
        .collect()
}

fn preview_header(title: &str, subtitle: &str) -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(title, subtitle)));
    header
}

fn preview_tool_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .build();
    button.add_css_class("flat");
    button
}

fn chip(label: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::with_label(label);
    button.set_has_frame(false);
    button.add_css_class("clipshot-filter");
    button
}

fn thumb_fingerprint(bytes: &[u8]) -> (usize, u64) {
    // FNV-1a is enough to notice a replaced thumbnail; this runs over a small
    // WebP (typically well under 50 KiB), not the full image.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (bytes.len(), hash)
}

fn set_embedding_badge(badge: &EmbeddingBadge, state: EmbeddingState) {
    let warning = matches!(state, EmbeddingState::Failed | EmbeddingState::NotIndexed);
    if warning {
        badge.container.add_css_class("clipshot-index-warning");
    } else {
        badge.container.remove_css_class("clipshot-index-warning");
    }
    badge.container.set_visible(true);

    match state {
        EmbeddingState::Ready => {
            badge.spinner.stop();
            badge.spinner.set_visible(false);
            badge.label.set_text("Indexed");
            badge
                .container
                .set_tooltip_text(Some("Indexed for semantic search"));
        }
        EmbeddingState::Indexing => {
            badge.spinner.set_visible(true);
            badge.spinner.start();
            badge.label.set_text("Indexing…");
            badge
                .container
                .set_tooltip_text(Some("Creating the semantic search vector"));
        }
        EmbeddingState::Failed => {
            badge.spinner.stop();
            badge.spinner.set_visible(false);
            badge.label.set_text("Index failed");
            badge.container.set_tooltip_text(Some(
                "Semantic search indexing failed; keyword search still works",
            ));
        }
        EmbeddingState::NotIndexed => {
            badge.spinner.stop();
            badge.spinner.set_visible(false);
            badge.label.set_text("Not indexed");
            badge
                .container
                .set_tooltip_text(Some("No semantic search vector yet"));
        }
    }
}

fn type_icon(name: &str) -> gtk::Box {
    let wrapper = gtk::Box::new(gtk::Orientation::Vertical, 0);
    wrapper.set_size_request(40, 40);
    wrapper.set_halign(gtk::Align::Start);
    wrapper.set_valign(gtk::Align::Center);
    wrapper.add_css_class("clipshot-type-icon");

    let image = gtk::Image::from_icon_name(name);
    image.set_pixel_size(20);
    image.set_hexpand(false);
    image.set_vexpand(false);
    image.set_halign(gtk::Align::Center);
    image.set_valign(gtk::Align::Center);
    image.set_margin_start(10);
    image.set_margin_end(10);
    image.set_margin_top(10);
    image.set_margin_bottom(10);
    wrapper.append(&image);
    wrapper
}

fn selection_range(anchor: Option<usize>, clicked: usize) -> (usize, usize) {
    match anchor {
        Some(anchor) => (anchor.min(clicked), anchor.max(clicked)),
        None => (clicked, clicked),
    }
}

fn preview_text(text: &str, max_lines: usize, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "[empty]".to_owned();
    }

    let lines: Vec<&str> = trimmed.lines().collect();
    let mut out = String::new();
    let mut used = 0usize;
    let mut truncated = lines.len() > max_lines;

    for (index, line) in lines.iter().take(max_lines).enumerate() {
        if index > 0 {
            if used >= max_chars {
                truncated = true;
                break;
            }
            out.push('\n');
            used += 1;
        }
        let mut hit_cap = false;
        for ch in line.trim().chars() {
            if used >= max_chars {
                hit_cap = true;
                break;
            }
            out.push(ch);
            used += 1;
        }
        if hit_cap {
            truncated = true;
            break;
        }
    }

    if truncated {
        out.push('…');
    }
    if out.is_empty() {
        "[empty]".to_owned()
    } else {
        out
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn item_meta(item: &Item) -> String {
    let source = item
        .source_app
        .as_deref()
        .map(pretty_source)
        .unwrap_or_else(|| "Clipboard".to_owned());
    format!("{source} · {}", pretty_time(item.ts))
}

fn pretty_source(raw: &str) -> String {
    let name = raw.rsplit('.').next().unwrap_or(raw);
    let mut out = String::new();

    for word in name.split(['_', '-', ' ']).filter(|word| !word.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut previous = None;
        for (index, ch) in word.chars().enumerate() {
            if index > 0 && ch.is_uppercase() && previous.is_some_and(char::is_lowercase) {
                out.push(' ');
            }
            if index == 0 {
                out.extend(ch.to_uppercase());
            } else {
                out.push(ch);
            }
            previous = Some(ch);
        }
    }

    if out.is_empty() {
        "Clipboard".to_owned()
    } else {
        out
    }
}

fn pretty_time(ts_ms: i64) -> String {
    let secs = ts_ms.div_euclid(1000);
    let Ok(then) = glib::DateTime::from_unix_local(secs) else {
        return "Recently".to_owned();
    };
    let Ok(now) = glib::DateTime::now_local() else {
        return "Recently".to_owned();
    };

    let delta = now.to_unix().saturating_sub(then.to_unix());
    if delta < 60 {
        return "Just now".to_owned();
    }
    if delta < 3600 {
        return format!("{} min ago", delta / 60);
    }

    let clock = then
        .format("%H:%M")
        .map(|value| value.to_string())
        .unwrap_or_else(|_| "later".to_owned());

    if now.ymd() == then.ymd() {
        return format!("Today, {clock}");
    }
    if now.add_days(-1).map(|yesterday| yesterday.ymd()).ok() == Some(then.ymd()) {
        return format!("Yesterday, {clock}");
    }

    let date = then
        .format("%b %e")
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|_| "Earlier".to_owned());

    if then.year() == now.year() {
        date
    } else {
        format!("{date}, {}", then.year())
    }
}

fn install_css() {
    let provider = gtk::CssProvider::new();
    provider.connect_parsing_error(|_, _, error| {
        eprintln!("clipshot: stylesheet error: {error}");
    });
    provider.load_from_string(CSS);
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{preview_text, selection_range};

    #[test]
    fn selection_range_extends_from_the_anchor() {
        assert_eq!(selection_range(Some(5), 2), (2, 5));
        assert_eq!(selection_range(Some(2), 5), (2, 5));
        assert_eq!(selection_range(Some(4), 4), (4, 4));
    }

    #[test]
    fn selection_range_without_anchor_selects_only_the_clicked_row() {
        assert_eq!(selection_range(None, 7), (7, 7));
    }

    #[test]
    fn preview_text_caps_explicit_lines() {
        let text = (1..=10)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = preview_text(&text, 5, 320);
        assert_eq!(preview.lines().count(), 5);
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn preview_text_caps_characters() {
        let text = "a".repeat(1000);
        let preview = preview_text(&text, 5, 20);
        assert_eq!(preview.chars().count(), 21);
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn preview_text_does_not_add_an_ellipsis_when_nothing_is_cut() {
        assert_eq!(preview_text("short text", 5, 320), "short text");
        assert_eq!(preview_text("", 5, 320), "[empty]");
    }
}
