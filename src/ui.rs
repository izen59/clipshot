use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tokio::sync::mpsc::UnboundedReceiver;

use clipshot::db::{Db, Item};
use clipshot::dbus::{AppHandle, UiCommand};

pub fn build(
    app: &adw::Application,
    mut receiver: UnboundedReceiver<UiCommand>,
    handle: AppHandle,
    start_hidden: bool,
) {
    let db = handle.db().clone();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("clipshot")
        .default_width(660)
        .default_height(480)
        .build();
    window.set_hide_on_close(true);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    top.set_margin_top(8);
    top.set_margin_bottom(8);
    top.set_margin_start(10);
    top.set_margin_end(10);

    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search clipboard history")
        .hexpand(true)
        .build();

    let pin = gtk::Button::with_label("Pin");
    pin.set_tooltip_text(Some("Pin or unpin the selected item"));
    let forget = gtk::Button::with_label("Forget");
    forget.set_tooltip_text(Some("Delete the selected item"));

    let expand = gtk::ToggleButton::with_label("Expand");
    top.append(&search);
    top.append(&pin);
    top.append(&forget);
    top.append(&expand);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_show_separators(true);

    let scrolled = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .child(&list)
        .build();

    let status = gtk::Label::new(Some("Loading…"));
    status.set_xalign(0.0);
    status.set_margin_top(6);
    status.set_margin_bottom(6);
    status.set_margin_start(12);
    status.set_margin_end(12);
    status.add_css_class("dim-label");

    root.append(&top);
    root.append(&scrolled);
    root.append(&status);
    window.set_content(Some(&root));

    let items: Rc<RefCell<Vec<Item>>> = Rc::new(RefCell::new(Vec::new()));
    let generation = Rc::new(Cell::new(0u64));
    let preview: Rc<RefCell<Option<gtk::Window>>> = Rc::new(RefCell::new(None));

    {
        let db = db.clone();
        let list = list.clone();
        let status = status.clone();
        let items = items.clone();
        let handle = handle.clone();
        let generation = generation.clone();
        search.connect_search_changed(move |entry| {
            refresh_view(
                &db,
                &handle,
                entry.text().as_str(),
                &generation,
                &list,
                &items,
                &status,
            );
        });
    }

    {
        let list = list.clone();
        let items = items.clone();
        let db = db.clone();
        let search = search.clone();
        let status = status.clone();
        let handle = handle.clone();
        let generation = generation.clone();
        pin.connect_clicked(move |_| {
            if let Some(item) = selected_item(&list, &items) {
                if let Err(error) = db.set_pinned(item.id, !item.pinned) {
                    eprintln!("clipshot: set_pinned failed: {error}");
                    return;
                }
                refresh_view(
                    &db,
                    &handle,
                    search.text().as_str(),
                    &generation,
                    &list,
                    &items,
                    &status,
                );
            }
        });
    }

    {
        let list = list.clone();
        let items = items.clone();
        let db = db.clone();
        let search = search.clone();
        let status = status.clone();
        let handle = handle.clone();
        let generation = generation.clone();
        forget.connect_clicked(move |_| {
            if let Some(item) = selected_item(&list, &items) {
                if let Err(error) = handle.forget(item.id) {
                    eprintln!("clipshot: forget failed: {error}");
                    return;
                }
                refresh_view(
                    &db,
                    &handle,
                    search.text().as_str(),
                    &generation,
                    &list,
                    &items,
                    &status,
                );
            }
        });
    }

    {
        let items = items.clone();
        let window = window.clone();
        let handle = handle.clone();
        let preview = preview.clone();
        list.connect_row_activated(move |_, row| {
            let index = row.index();
            if index < 0 {
                return;
            }
            let item = items.borrow().get(index as usize).cloned();
            if let Some(item) = item {
                if item.kind == "image" {
                    show_preview(&item, &window, &preview);
                } else {
                    copy_item(&item, &window, &handle);
                }
            }
        });
    }

    {
        let items = items.clone();
        let window = window.clone();
        let handle = handle.clone();
        let preview = preview.clone();
        search.connect_activate(move |_| {
            let item = items.borrow().first().cloned();
            if let Some(item) = item {
                if item.kind == "image" {
                    show_preview(&item, &window, &preview);
                } else {
                    copy_item(&item, &window, &handle);
                }
            }
        });
    }

    {
        let window_for_key = window.clone();
        let controller = gtk::EventControllerKey::new();
        controller.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gtk::gdk::Key::Escape {
                window_for_key.set_visible(false);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        window.add_controller(controller);
    }

    {
        let window = window.clone();
        expand.connect_toggled(move |button| {
            if button.is_active() {
                button.set_label("Collapse");
                window.set_default_size(1000, 700);
            } else {
                button.set_label("Expand");
                window.set_default_size(660, 480);
            }
            window.queue_resize();
        });
    }

    {
        let window = window.clone();
        window.connect_close_request(move |window| {
            window.set_visible(false);
            glib::Propagation::Stop
        });
    }

    let app = app.clone();
    let window_for_commands = window.clone();
    let search_for_commands = search.clone();
    let list_for_commands = list.clone();
    let status_for_commands = status.clone();
    let items_for_commands = items.clone();
    let db_for_commands = db.clone();
    let handle_for_commands = handle.clone();
    let generation_for_commands = generation.clone();

    glib::MainContext::default().spawn_local(async move {
        while let Some(command) = receiver.recv().await {
            match command {
                UiCommand::ShowHistory(query) => {
                    if let Some(query) = query {
                        search_for_commands.set_text(&query);
                    } else {
                        refresh_view(
                            &db_for_commands,
                            &handle_for_commands,
                            search_for_commands.text().as_str(),
                            &generation_for_commands,
                            &list_for_commands,
                            &items_for_commands,
                            &status_for_commands,
                        );
                    }
                    window_for_commands.present();
                    search_for_commands.grab_focus();
                }
                UiCommand::Capture(mode) => {
                    window_for_commands.set_visible(false);
                    status_for_commands
                        .set_text(&format!("screenshot requested: {}", mode.as_str()));
                }
                UiCommand::OcrRegion => {
                    window_for_commands.set_visible(false);
                    status_for_commands.set_text("OCR region requested");
                }
                UiCommand::SetPaused(paused) => {
                    status_for_commands.set_text(if paused {
                        "Paused — clipboard recording is off"
                    } else {
                        "Recording"
                    });
                }
                UiCommand::SetPinned(id, pinned) => {
                    if let Ok(id) = id.parse::<i64>() {
                        if let Err(error) = db_for_commands.set_pinned(id, pinned) {
                            eprintln!("clipshot: set_pinned failed: {error}");
                        }
                    }
                    refresh_view(
                        &db_for_commands,
                        &handle_for_commands,
                        search_for_commands.text().as_str(),
                        &generation_for_commands,
                        &list_for_commands,
                        &items_for_commands,
                        &status_for_commands,
                    );
                }
                UiCommand::Forget(id) => {
                    if let Ok(id) = id.parse::<i64>() {
                        if let Err(error) = handle_for_commands.forget(id) {
                            eprintln!("clipshot: forget failed: {error}");
                        }
                    }
                    refresh_view(
                        &db_for_commands,
                        &handle_for_commands,
                        search_for_commands.text().as_str(),
                        &generation_for_commands,
                        &list_for_commands,
                        &items_for_commands,
                        &status_for_commands,
                    );
                }
                UiCommand::Refresh => {
                    refresh_view(
                        &db_for_commands,
                        &handle_for_commands,
                        search_for_commands.text().as_str(),
                        &generation_for_commands,
                        &list_for_commands,
                        &items_for_commands,
                        &status_for_commands,
                    );
                }
                UiCommand::SearchResults {
                    generation: result_generation,
                    items: found,
                } => {
                    if result_generation == generation_for_commands.get() {
                        populate(
                            found,
                            &list_for_commands,
                            &items_for_commands,
                            &status_for_commands,
                        );
                    }
                }
                UiCommand::Quit => {
                    app.quit();
                    break;
                }
            }
        }
    });

    refresh(&db, "", &list, &items, &status);

    if !start_hidden {
        window.present();
    }
}

/// FTS first for instant feedback, then hybrid FTS+vector results when ready.
fn refresh_view(
    db: &Db,
    handle: &AppHandle,
    query: &str,
    generation: &Rc<Cell<u64>>,
    list: &gtk::ListBox,
    items: &Rc<RefCell<Vec<Item>>>,
    status: &gtk::Label,
) {
    let next = generation.get().wrapping_add(1);
    generation.set(next);

    refresh(db, query, list, items, status);
    if !query.trim().is_empty() {
        handle.request_search(query.to_owned(), next);
    }
}

fn refresh(
    db: &Db,
    query: &str,
    list: &gtk::ListBox,
    items: &Rc<RefCell<Vec<Item>>>,
    status: &gtk::Label,
) {
    let result = if query.trim().is_empty() {
        db.recent(50)
    } else {
        db.search_fts(query, 50)
    };

    match result {
        Ok(found) => populate(found, list, items, status),
        Err(error) => {
            eprintln!("clipshot: search failed: {error}");
            status.set_text("Database error");
            items.borrow_mut().clear();
        }
    }
}

fn selected_item(list: &gtk::ListBox, items: &Rc<RefCell<Vec<Item>>>) -> Option<Item> {
    let row = list.selected_row()?;
    let index = row.index();
    if index < 0 {
        return None;
    }
    items.borrow().get(index as usize).cloned()
}

fn populate(
    found: Vec<Item>,
    list: &gtk::ListBox,
    items: &Rc<RefCell<Vec<Item>>>,
    status: &gtk::Label,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    *items.borrow_mut() = found.clone();

    if found.is_empty() {
        let empty = gtk::ListBoxRow::new();
        empty.set_activatable(false);
        let label = gtk::Label::new(Some("No clipboard history yet"));
        label.set_margin_top(24);
        label.set_margin_bottom(24);
        empty.set_child(Some(&label));
        list.append(&empty);
    } else {
        for item in &found {
            list.append(&row_for(item));
        }
    }

    status.set_text(&format!("{} item(s)", found.len()));
}

fn row_for(item: &Item) -> gtk::ListBoxRow {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
    body.set_margin_top(6);
    body.set_margin_bottom(6);
    body.set_margin_start(10);
    body.set_margin_end(10);

    let mut text = item.display_text();
    if item.pinned {
        text.insert_str(0, "📌 ");
    }

    let primary = gtk::Label::new(Some(&text));
    primary.set_xalign(0.0);
    primary.set_ellipsize(gtk::pango::EllipsizeMode::End);
    primary.set_lines(2);
    primary.set_wrap(true);

    let source = item.source_app.as_deref().unwrap_or("unknown");
    let secondary = gtk::Label::new(Some(&format!("#{} · {}", item.id, source)));
    secondary.set_xalign(0.0);
    secondary.add_css_class("dim-label");

    body.append(&primary);
    body.append(&secondary);

    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    if let Some(thumb) = &item.thumb {
        if let Ok(texture) =
            gtk::gdk::Texture::from_bytes(&gtk::glib::Bytes::from_owned(thumb.clone()))
        {
            let picture = gtk::Picture::for_paintable(&texture);
            picture.set_content_fit(gtk::ContentFit::Cover);
            picture.set_size_request(96, 64);
            picture.set_can_shrink(true);
            content.append(&picture);
        }
    }
    content.append(&body);

    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row.set_activatable(true);
    row
}

fn show_preview(
    item: &Item,
    parent: &adw::ApplicationWindow,
    holder: &Rc<RefCell<Option<gtk::Window>>>,
) {
    let picture = if let Some(path) = item
        .path
        .as_deref()
        .filter(|path| std::path::Path::new(path).is_file())
    {
        gtk::Picture::for_filename(path)
    } else if let Some(thumb) = &item.thumb {
        let Ok(texture) =
            gtk::gdk::Texture::from_bytes(&gtk::glib::Bytes::from_owned(thumb.clone()))
        else {
            return;
        };
        gtk::Picture::for_paintable(&texture)
    } else {
        return;
    };

    picture.set_content_fit(gtk::ContentFit::Contain);
    let preview = gtk::Window::builder()
        .title("Screenshot preview")
        .transient_for(parent)
        .default_width(900)
        .default_height(650)
        .build();
    preview.set_child(Some(&picture));
    preview.present();
    *holder.borrow_mut() = Some(preview);
}

fn copy_item(item: &Item, window: &adw::ApplicationWindow, handle: &AppHandle) {
    // Never paste screenshot OCR text; image rows open a preview instead.
    if item.kind == "image" {
        return;
    }
    let Some(text) = item.text.as_deref() else {
        return;
    };

    // The extension sets the clipboard while unfocused, restores the remembered
    // window and injects the paste shortcut. Hide first so focus returns.
    window.set_visible(false);
    handle.paste_text(text.to_owned());
}
