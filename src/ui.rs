use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::glib;
use tokio::sync::mpsc::UnboundedReceiver;

use clipshot::db::{Db, Item};
use clipshot::dbus::{AppHandle, EmbeddingState, UiCommand};

const LIMIT: u32 = 100;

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
.clipshot-preview-text {
  font-size: 1.05em;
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
    generation: Cell<u64>,
    filter: Cell<Filter>,
    paused: Cell<bool>,
    search_pending: Cell<bool>,
    suppress_activation: Cell<bool>,
    db: Arc<Db>,
    handle: AppHandle,
}

#[derive(Clone)]
struct EmbeddingBadge {
    container: gtk::Box,
    spinner: gtk::Spinner,
    label: gtk::Label,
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
    menu.append(Some("Clear Search"), Some("win.clear-search"));
    menu.append(Some("Quit clipshot"), Some("win.quit"));
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .tooltip_text("Main menu")
        .build();
    menu_button.add_css_class("flat");
    header.pack_end(&menu_button);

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
        generation: Cell::new(0),
        filter: Cell::new(Filter::All),
        paused: Cell::new(handle.paused()),
        search_pending: Cell::new(false),
        suppress_activation: Cell::new(false),
        db,
        handle,
    });

    ui.bind_events();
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
            let weak = Rc::downgrade(self);
            let gesture = gtk::GestureClick::new();
            gesture.set_button(1);
            gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
            gesture.connect_pressed(move |gesture, _n_press, _x, y| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let state = gesture.current_event_state();
                let extend = state.intersects(
                    gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::SHIFT_MASK,
                );
                // GTK only applies Ctrl/Shift selection when single-click
                // activation is off; it also activates on Ctrl+click otherwise.
                ui.list.set_activate_on_single_click(!extend);
                ui.suppress_activation.set(extend);
                if extend {
                    ui.list.grab_focus();
                } else if ui.list.row_at_y(y as i32).is_none() {
                    ui.list.unselect_all();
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

                if key == gtk::gdk::Key::Escape {
                    if main {
                        if ui.selected_items().len() > 1 {
                            ui.unselect_all_items();
                        } else {
                            ui.window.set_visible(false);
                        }
                    } else {
                        ui.close_preview();
                    }
                    return glib::Propagation::Stop;
                }
                if !main {
                    return glib::Propagation::Proceed;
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

        self.window.connect_close_request(move |window| {
            window.set_visible(false);
            glib::Propagation::Stop
        });

        let actions = gtk::gio::SimpleActionGroup::new();

        let clear = gtk::gio::SimpleAction::new("clear-search", None);
        {
            let weak = Rc::downgrade(self);
            clear.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.search.set_text("");
                    ui.search.grab_focus();
                }
            });
        }
        actions.add_action(&clear);

        let quit = gtk::gio::SimpleAction::new("quit", None);
        {
            let handle = self.handle.clone();
            quit.connect_activate(move |_, _| handle.quit());
        }
        actions.add_action(&quit);

        self.window.insert_action_group("win", Some(&actions));
    }

    fn present_history(self: &Rc<Self>) {
        self.close_preview();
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

        if !query.trim().is_empty() {
            self.handle.request_search(query.to_string(), next);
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

        if found.is_empty() {
            *self.items.borrow_mut() = Vec::new();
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

        let title = gtk::Label::new(Some(&preview_text(&item.display_text())));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_lines(2);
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
        let menu_item = item.clone();
        gesture.connect_pressed(move |_, _, _, _| {
            let (Some(row), Some(ui)) = (weak_row.upgrade(), weak_ui.upgrade()) else {
                return;
            };
            if !row.is_selected() {
                ui.select_only_row(&row);
            }
            ui.set_row_menu(&button, &menu_item);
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
            if let Ok(texture) =
                gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(thumb.clone()))
            {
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
        button.connect_activate(move |button| {
            let (Some(row), Some(ui)) = (weak_row.upgrade(), weak_ui.upgrade()) else {
                return;
            };
            if !row.is_selected() {
                ui.select_only_row(&row);
            }
            ui.set_row_menu(button, &menu_item);
        });

        button
    }

    /// Rebuild the row menu just before it opens, so a multi-selection offers
    /// batch actions and a single selection keeps the item-specific ones.
    fn set_row_menu(&self, button: &gtk::MenuButton, item: &Item) {
        let Some(popover) = button.popover() else {
            return;
        };
        let Ok(popover) = popover.downcast::<gtk::PopoverMenu>() else {
            return;
        };
        popover.set_menu_model(Some(&self.build_row_menu(item)));
    }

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
        } else {
            item_actions.append(Some("Paste"), Some("item.paste"));
            item_actions.append(Some("Copy"), Some("item.copy"));
            item_actions.append(Some("Preview"), Some("item.preview"));
        }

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

    fn select_only_row(&self, row: &gtk::ListBoxRow) {
        self.list.unselect_all();
        self.list.select_row(Some(row));
    }

    fn select_all_items(&self) {
        let Some(first) = self.list.row_at_index(0) else {
            return;
        };
        // select_row sets GTK's anchor for a later Shift+click.
        self.list.select_row(Some(&first));
        self.list.select_all();
        self.list.grab_focus();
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

    fn close_preview(&self) {
        if !self.on_main_page() {
            self.nav.pop_to_tag("main");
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
        if !self.on_main_page() {
            self.nav.pop_to_tag("main");
        }
        self.nav.push(&page);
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

    fn show_image_preview(self: &Rc<Self>, item: &Item) {
        let surface = gtk::Box::new(gtk::Orientation::Vertical, 0);
        surface.add_css_class("clipshot-preview");
        surface.set_vexpand(true);
        surface.set_hexpand(true);

        let texture = item.thumb.as_ref().and_then(|bytes| {
            gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes.clone())).ok()
        });

        if let Some(path) = item
            .path
            .as_deref()
            .filter(|path| std::path::Path::new(path).is_file())
        {
            let picture = gtk::Picture::for_filename(path);
            picture.set_content_fit(gtk::ContentFit::Contain);
            picture.set_hexpand(true);
            picture.set_vexpand(true);
            picture.set_margin_top(12);
            picture.set_margin_bottom(12);
            picture.set_margin_start(12);
            picture.set_margin_end(12);
            surface.append(&picture);
        } else if let Some(texture) = texture {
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

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&preview_header("Image preview", &item_meta(item)));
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

fn preview_header(title: &str, subtitle: &str) -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(title, subtitle)));
    header
}

fn chip(label: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::with_label(label);
    button.set_has_frame(false);
    button.add_css_class("clipshot-filter");
    button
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

fn preview_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "[empty]".to_owned();
    }

    let mut chars = trimmed.chars();
    let mut out: String = chars.by_ref().take(600).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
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
