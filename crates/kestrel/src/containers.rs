//! Container tabs (like Firefox Multi-Account Containers): named, coloured groups of tabs,
//! each with its own cookies and site storage, so you can be signed in to the same site
//! twice, keep banking away from shopping trackers, and so on.
//!
//! The list lives in data_dir()/containers.json; each container's WebKit context (made on
//! first use, see engine::container_context) keeps its data in data_dir()/containers/<id>/.
//! History and bookmarks stay shared. Private windows never use containers.

use crate::browser::{Act, BrowserWindow, Suggestion, windows};
use crate::tab::Tab;
use crate::{engine, settings};
use gtk::glib;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{ContextMenu, ContextMenuItem};

/// The colours a container can have (Firefox's set), name → hex.
pub const COLORS: &[(&str, &str)] = &[
    ("blue", "#37adff"),
    ("turquoise", "#00c79a"),
    ("green", "#51cd00"),
    ("yellow", "#ffcb00"),
    ("orange", "#ff9f00"),
    ("red", "#ff613d"),
    ("pink", "#ff4bda"),
    ("purple", "#af51f5"),
];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub color: String,
}

fn defaults() -> Vec<Container> {
    [("personal", "Personal", "blue"), ("work", "Work", "orange"), ("banking", "Banking", "green"), ("shopping", "Shopping", "pink")]
        .into_iter()
        .map(|(id, name, color)| Container { id: id.into(), name: name.into(), color: color.into() })
        .collect()
}

thread_local! {
    static LIST: RefCell<Option<Vec<Container>>> = const { RefCell::new(None) };
}

fn path() -> std::path::PathBuf {
    settings::data_dir().join("containers.json")
}

pub fn all() -> Vec<Container> {
    LIST.with(|l| {
        l.borrow_mut()
            .get_or_insert_with(|| {
                let list = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice::<Vec<Container>>(&b).ok()).unwrap_or_else(defaults);
                sweep(&list);
                list
            })
            .clone()
    })
}

pub fn get(id: &str) -> Option<Container> {
    all().into_iter().find(|c| c.id == id)
}

fn store(list: Vec<Container>) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(&list).map_err(|e| e.to_string())?;
    let tmp = path().with_extension("json.tmp");
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path())).map_err(|e| format!("Couldn't save containers: {e}"))?;
    LIST.with(|l| *l.borrow_mut() = Some(list));
    Ok(())
}

/// Remove data left behind by deleted containers (once, before any container context exists).
fn sweep(list: &[Container]) {
    for root in [settings::data_dir().join("containers"), settings::cache_dir().join("containers")] {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !list.iter().any(|c| c.id == name) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

fn hex(color: &str) -> &'static str {
    COLORS.iter().find(|(n, _)| *n == color).map(|(_, h)| *h).unwrap_or(COLORS[0].1)
}

fn clean_color(color: &str) -> String {
    if COLORS.iter().any(|(n, _)| *n == color) { color.to_string() } else { COLORS[0].0.to_string() }
}

// ---------- look ----------

/// Tab stripes, the address-bar label and menu dots, one rule set per colour.
fn ensure_css() {
    thread_local! { static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let mut css = String::from(
        ".kestrel box.ctr-tab { padding-bottom: 2px; }\n\
         .kestrel notebook > header.left box.ctr-tab, .kestrel notebook > header.right box.ctr-tab { padding-bottom: 0; padding-left: 6px; }\n\
         .kestrel label.ctr-pill { padding: 0 8px; margin: 4px 6px 4px 0; border-radius: 7px; font-size: 0.85em; font-weight: 600; }\n\
         .ctr-dot { font-size: 1.1em; }\n",
    );
    for (name, h) in COLORS {
        css.push_str(&format!(
            ".kestrel box.ctr-tab.ctr-{name} {{ box-shadow: inset 0 -2px 0 0 {h}; }}\n\
             .kestrel notebook > header.left box.ctr-tab.ctr-{name}, .kestrel notebook > header.right box.ctr-tab.ctr-{name} {{ box-shadow: inset 3px 0 0 0 {h}; }}\n\
             .kestrel label.ctr-pill.ctr-{name} {{ color: {h}; background-color: alpha({h}, 0.16); box-shadow: inset 0 0 0 1px alpha({h}, 0.55); }}\n\
             .ctr-dot.ctr-{name} {{ color: {h}; }}\n"
        ));
    }
    let provider = gtk::CssProvider::new();
    if provider.load_from_data(css.as_bytes()).is_ok() {
        if let Some(screen) = gtk::gdk::Screen::default() {
            // Above the theme (theme.rs, USER): its `popover label` colour would grey the dots.
            gtk::StyleContext::add_provider_for_screen(&screen, &provider, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
        }
    }
}

/// The container label at the start of the address bar.
pub fn sync_pill(holder: &gtk::Box, tab: &Tab) {
    let c = tab.container.borrow().as_deref().and_then(get);
    let existing = holder.children().into_iter().find(|w| w.widget_name() == "container-pill").and_then(|w| w.downcast::<gtk::Label>().ok());
    let Some(c) = c else {
        if let Some(p) = existing {
            p.hide();
        }
        return;
    };
    ensure_css();
    let pill = existing.unwrap_or_else(|| {
        let l = gtk::Label::new(None);
        l.set_widget_name("container-pill");
        l.set_valign(gtk::Align::Center);
        l.set_no_show_all(true);
        holder.pack_start(&l, false, false, 0);
        holder.reorder_child(&l, 0);
        l
    });
    let sc = pill.style_context();
    for class in sc.list_classes() {
        sc.remove_class(&class);
    }
    sc.add_class("ctr-pill");
    sc.add_class(&format!("ctr-{}", c.color));
    pill.set_text(&c.name);
    pill.set_tooltip_text(Some(&format!("This tab is in the {} container: it has its own cookies and site data", c.name)));
    pill.show();
}

/// Re-colour every tab and address bar after a container was renamed or recoloured.
fn restyle_all() {
    ensure_css();
    for w in windows() {
        for t in w.tabs.borrow().iter() {
            let id = t.container.borrow().clone();
            if id.is_some() {
                t.set_container(id);
            }
        }
        w.sync_chrome();
    }
}

// ---------- opening tabs ----------

/// Open `uri` in a new tab in container `id` (None = no container).
pub fn open(win: &Rc<BrowserWindow>, id: Option<&str>, uri: &str, background: bool, opener: Option<&Rc<Tab>>) -> Rc<Tab> {
    ensure_css();
    let tab = Tab::new(win, win.private);
    if !win.private {
        tab.set_container(id.map(String::from));
    }
    let pos = opener.and_then(|o| win.notebook.page_num(&o.root)).map(|n| n + 1);
    win.attach_tab(&tab, pos, !background);
    tab.load(uri);
    tab
}

/// Links opened from a container tab stay in that container (web pages only).
pub fn inherit(tab: &Rc<Tab>, opener: Option<&Rc<Tab>>, uri: &str) {
    let Some(o) = opener else { return };
    let id = o.container.borrow().clone();
    if id.is_some() && (uri.starts_with("http://") || uri.starts_with("https://")) {
        tab.set_container(id);
    }
}

/// Replace a tab by one showing the same page in another container.
pub fn reopen_in(tab: &Rc<Tab>, id: Option<String>) {
    let Some(win) = tab.window() else { return };
    if win.private || *tab.container.borrow() == id {
        return;
    }
    let uri = tab.uri();
    let uri = if uri.is_empty() { "kestrel://newtab".to_string() } else { uri };
    let new = Tab::new(&win, false);
    new.set_container(id);
    let pos = win.notebook.page_num(&tab.root);
    win.attach_tab(&new, pos, true);
    if tab.pinned.get() {
        new.set_pinned(true);
    }
    new.load(&uri);
    win.close_tab(tab);
}

pub fn command(win: &Rc<BrowserWindow>, name: &str, arg: &str) {
    if win.private {
        win.toast("Containers aren't used in private windows");
        return;
    }
    let find = |arg: &str| all().into_iter().find(|c| c.id == arg || c.name.eq_ignore_ascii_case(arg));
    match name {
        "containers" => win.open_in_new_tab("kestrel://containers", false, win.current().as_ref()),
        "container" if arg.is_empty() => win.open_palette("container "),
        "container" => match find(arg) {
            Some(c) => {
                open(win, Some(&c.id), &settings::get().homepage, false, None);
                win.focus_url();
            }
            None => win.toast(&format!("No container called {arg}")),
        },
        "container-reopen" => {
            let Some(t) = win.current() else { return };
            if arg.is_empty() || arg == "none" {
                reopen_in(&t, None);
            } else if let Some(c) = find(arg) {
                reopen_in(&t, Some(c.id));
            }
        }
        _ => {}
    }
}

/// Palette rows for "container …": a new tab in each container, and moving this tab.
pub fn palette_items(query: &str) -> Vec<Suggestion> {
    let mut words = query.split_whitespace();
    if !words.next().is_some_and(|w| w == "container" || w == "containers") {
        return Vec::new();
    }
    let rest: Vec<String> = words.map(str::to_lowercase).collect();
    let mut out = Vec::new();
    for c in all() {
        if !rest.iter().all(|w| c.name.to_lowercase().contains(w)) {
            continue;
        }
        out.push(Suggestion { kind: "Container", title: format!("New tab in {}", c.name), sub: format!(":container {}", c.id), action: Act::Cmd(format!("container {}", c.id)) });
    }
    for c in all() {
        if !rest.iter().all(|w| c.name.to_lowercase().contains(w)) {
            continue;
        }
        out.push(Suggestion { kind: "Container", title: format!("Reopen this tab in {}", c.name), sub: format!(":container-reopen {}", c.id), action: Act::Cmd(format!("container-reopen {}", c.id)) });
    }
    if rest.is_empty() {
        out.push(Suggestion { kind: "Container", title: "Reopen this tab without a container".into(), sub: ":container-reopen none".into(), action: Act::Cmd("container-reopen none".into()) });
        out.push(Suggestion { kind: "Container", title: "Manage containers".into(), sub: ":containers".into(), action: Act::Cmd("containers".into()) });
    }
    out
}

// ---------- menus ----------

/// The window action behind "Open link in container ▸" (target: "<id>\n<url>").
pub fn install_actions(win: &Rc<BrowserWindow>) {
    let a = gtk::gio::SimpleAction::new("open-in-container", Some(glib::VariantTy::STRING));
    let w = Rc::downgrade(win);
    a.connect_activate(move |_, p| {
        let Some(me) = w.upgrade() else { return };
        let Some(arg) = p.and_then(|v| v.str().map(String::from)) else { return };
        let Some((id, url)) = arg.split_once('\n') else { return };
        let cur = me.current();
        open(&me, Some(id), url, false, cur.as_ref());
    });
    win.win.add_action(&a);
}

pub fn link_submenu(win: &Rc<BrowserWindow>, link: &str) -> Option<ContextMenuItem> {
    if win.private {
        return None;
    }
    let action = win.win.lookup_action("open-in-container")?;
    let sub = ContextMenu::new();
    for c in all() {
        let target = format!("{}\n{}", c.id, link);
        sub.append(&ContextMenuItem::from_gaction(&action, &c.name, Some(&target.to_variant())));
    }
    Some(ContextMenuItem::with_submenu("Open link in container", &sub))
}

pub(crate) fn menu_button(label: &str, color: Option<&str>) -> gtk::Button {
    let b = gtk::Button::new();
    b.set_relief(gtk::ReliefStyle::None);
    b.style_context().add_class("kmenu-item");
    let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let dot = gtk::Label::new(Some(if color.is_some() { "●" } else { "" }));
    dot.set_width_chars(2);
    dot.style_context().add_class("ctr-dot");
    if let Some(c) = color {
        dot.style_context().add_class(&format!("ctr-{c}"));
    }
    h.pack_start(&dot, false, false, 0);
    let l = gtk::Label::new(Some(label));
    l.set_xalign(0.0);
    h.pack_start(&l, true, true, 0);
    b.add(&h);
    b
}

pub(crate) fn popover(relative: &impl IsA<gtk::Widget>) -> (gtk::Popover, gtk::Box) {
    ensure_css();
    let pop = gtk::Popover::new(Some(relative));
    pop.style_context().add_class("kestrel-pop");
    pop.style_context().add_class("kmenu");
    let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
    col.set_margin_top(6);
    col.set_margin_bottom(6);
    col.set_margin_start(6);
    col.set_margin_end(6);
    col.set_size_request(230, -1);
    (pop, col)
}

fn heading(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l.style_context().add_class("kmenu-small");
    l.set_margin_start(10);
    l.set_margin_top(4);
    l.set_margin_bottom(4);
    l
}

/// Right-click on "+": a new tab in a container.
pub fn picker(win: &Rc<BrowserWindow>) {
    if win.private {
        return;
    }
    let anchor = win.strip.plus.clone();
    if !anchor.is_mapped() {
        win.open_palette("container ");
        return;
    }
    let (pop, col) = popover(&anchor);
    col.pack_start(&heading("New tab in container"), false, false, 0);
    for c in all() {
        let b = menu_button(&c.name, Some(&c.color));
        let (w, p, id) = (Rc::downgrade(win), pop.clone(), c.id.clone());
        b.connect_clicked(move |_| {
            p.popdown();
            if let Some(me) = w.upgrade() {
                open(&me, Some(&id), &settings::get().homepage, false, None);
                me.focus_url();
            }
        });
        col.pack_start(&b, false, false, 0);
    }
    col.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);
    let b = menu_button("Manage containers…", None);
    let (w, p) = (Rc::downgrade(win), pop.clone());
    b.connect_clicked(move |_| {
        p.popdown();
        if let Some(me) = w.upgrade() {
            command(&me, "containers", "");
        }
    });
    col.pack_start(&b, false, false, 0);
    col.show_all();
    pop.add(&col);
    pop.popup();
}

/// Right-click on a tab.
pub fn tab_menu(tab: &Rc<Tab>) {
    let Some(win) = tab.window() else { return };
    let (pop, col) = popover(&tab.label);
    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_vhomogeneous(false);
    stack.set_hhomogeneous(true);
    stack.set_interpolate_size(true);
    let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let add = |b: &gtk::Box, label: &str, f: Box<dyn Fn()>| {
        let btn = menu_button(label, None);
        let p = pop.clone();
        btn.connect_clicked(move |_| {
            p.popdown();
            f();
        });
        b.pack_start(&btn, false, false, 0);
    };
    let t = Rc::downgrade(tab);
    add(&main, "Reload", Box::new(move || {
        if let Some(v) = t.upgrade().and_then(|t| t.view()) {
            v.reload();
        }
    }));
    let (t, w) = (Rc::downgrade(tab), Rc::downgrade(&win));
    add(&main, "Duplicate", Box::new(move || {
        if let (Some(t), Some(w)) = (t.upgrade(), w.upgrade()) {
            w.open_in_new_tab(&t.uri(), false, Some(&t));
        }
    }));
    let (t, w) = (Rc::downgrade(tab), Rc::downgrade(&win));
    add(&main, if tab.pinned.get() { "Unpin tab" } else { "Pin tab" }, Box::new(move || {
        let (Some(t), Some(w)) = (t.upgrade(), w.upgrade()) else { return };
        t.set_pinned(!t.pinned.get());
        if t.pinned.get() {
            let n = w.tabs.borrow().iter().filter(|x| x.pinned.get() && !Rc::ptr_eq(x, &t)).count();
            w.notebook.reorder_child(&t.root, Some(n as u32));
        }
        crate::session::mark_dirty();
    }));
    if !win.private {
        let more = menu_button("Reopen in container", None);
        if let Some(h) = more.child().and_then(|c| c.downcast::<gtk::Box>().ok()) {
            let arrow = gtk::Label::new(Some("▸"));
            arrow.style_context().add_class("kmenu-accel");
            h.pack_end(&arrow, false, false, 0);
        }
        let s = stack.clone();
        more.connect_clicked(move |_| s.set_visible_child_name("containers"));
        main.pack_start(&more, false, false, 0);
    }
    main.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);
    let (t, w) = (Rc::downgrade(tab), Rc::downgrade(&win));
    add(&main, "Close tab", Box::new(move || {
        if let (Some(t), Some(w)) = (t.upgrade(), w.upgrade()) {
            w.close_tab(&t);
        }
    }));
    stack.add_named(&main, "main");

    if !win.private {
        let sub = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let back = menu_button("Back", None);
        if let Some(h) = back.child().and_then(|c| c.downcast::<gtk::Box>().ok()) {
            if let Some(dot) = h.children().first().and_then(|c| c.clone().downcast::<gtk::Label>().ok()) {
                dot.set_text("‹");
            }
        }
        let s = stack.clone();
        back.connect_clicked(move |_| s.set_visible_child_name("main"));
        sub.pack_start(&back, false, false, 0);
        sub.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);
        let current = tab.container.borrow().clone();
        let mut entries: Vec<(Option<Container>, String)> = vec![(None, "No container".into())];
        entries.extend(all().into_iter().map(|c| { let n = c.name.clone(); (Some(c), n) }));
        for (c, label) in entries {
            let id = c.as_ref().map(|c| c.id.clone());
            let shown = if id == current { format!("{label}  ✓") } else { label };
            let btn = menu_button(&shown, c.as_ref().map(|c| c.color.as_str()));
            btn.set_sensitive(id != current);
            let (p, t) = (pop.clone(), Rc::downgrade(tab));
            btn.connect_clicked(move |_| {
                p.popdown();
                if let Some(t) = t.upgrade() {
                    reopen_in(&t, id.clone());
                }
            });
            sub.pack_start(&btn, false, false, 0);
        }
        stack.add_named(&sub, "containers");
    }
    col.pack_start(&stack, false, false, 0);
    col.show_all();
    stack.set_visible_child_name("main");
    pop.add(&col);
    pop.popup();
}

// ---------- kestrel://containers ----------

fn tab_counts() -> std::collections::HashMap<String, usize> {
    let mut m = std::collections::HashMap::new();
    for t in crate::browser::all_tabs() {
        if let Some(id) = t.container.borrow().as_ref() {
            *m.entry(id.clone()).or_insert(0) += 1;
        }
    }
    m
}

fn new_id(name: &str, list: &[Container]) -> String {
    let base: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).flat_map(|c| c.to_lowercase()).take(16).collect();
    let base = if base.is_empty() { "container".to_string() } else { base };
    // Never reuse an id (old data may still be on disk until the next start).
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let mut id = format!("{base}-{stamp:x}");
    while list.iter().any(|c| c.id == id) {
        id.push('x');
    }
    id
}

pub fn api(method: &str, p: &Value) -> Result<Value, String> {
    let s = |k: &str| p[k].as_str().unwrap_or("").trim().to_string();
    match method {
        "list" => {
            let counts = tab_counts();
            let list: Vec<Value> = all()
                .into_iter()
                .map(|c| json!({"id": c.id, "name": c.name, "color": c.color, "hex": hex(&c.color), "tabs": counts.get(&c.id).copied().unwrap_or(0)}))
                .collect();
            let colors: Vec<Value> = COLORS.iter().map(|(n, h)| json!({"name": n, "hex": h})).collect();
            Ok(json!({"containers": list, "colors": colors}))
        }
        "save" => {
            let name = s("name");
            if name.is_empty() {
                return Err("Give the container a name.".into());
            }
            let mut list = all();
            let id = s("id");
            let color = clean_color(&s("color"));
            let id = match list.iter_mut().find(|c| c.id == id && !id.is_empty()) {
                Some(c) => {
                    c.name = name;
                    c.color = color;
                    c.id.clone()
                }
                None => {
                    let id = new_id(&name, &list);
                    list.push(Container { id: id.clone(), name, color });
                    id
                }
            };
            store(list)?;
            restyle_all();
            Ok(json!(id))
        }
        "move" => {
            // Reorder: {id, delta}
            let mut list = all();
            let id = s("id");
            let Some(i) = list.iter().position(|c| c.id == id) else { return Ok(Value::Null) };
            let j = (i as i64 + p["delta"].as_i64().unwrap_or(0)).clamp(0, list.len() as i64 - 1) as usize;
            let c = list.remove(i);
            list.insert(j, c);
            store(list)?;
            Ok(Value::Null)
        }
        "delete" => {
            let id = s("id");
            let mut list = all();
            if !list.iter().any(|c| c.id == id) {
                return Ok(Value::Null);
            }
            list.retain(|c| c.id != id);
            store(list)?;
            delete_data(&id);
            Ok(Value::Null)
        }
        "open" => {
            let id = s("id");
            if get(&id).is_none() {
                return Err("That container doesn't exist any more.".into());
            }
            if let Some(w) = crate::browser::active_window().filter(|w| !w.private) {
                open(&w, Some(&id), &settings::get().homepage, false, None);
            }
            Ok(Value::Null)
        }
        _ => Err("unknown containers method".into()),
    }
}

/// Close a deleted container's tabs and remove its cookies, storage and cache.
fn delete_data(id: &str) {
    for w in windows() {
        for t in w.ordered_tabs() {
            if t.container.borrow().as_deref() == Some(id) {
                w.close_tab(&t);
            }
        }
    }
    if let Some(ctx) = engine::forget_container_context(id) {
        if let Some(dm) = ctx.website_data_manager() {
            engine::clear_website_data(&dm, webkit2gtk::WebsiteDataTypes::ALL, 0);
        }
    }
    let (data, cache) = engine::container_dirs(id);
    // Give WebKit a moment to finish clearing; anything still left is swept on next start.
    glib::timeout_add_seconds_local_once(2, move || {
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cache);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_colours() {
        let d = defaults();
        assert_eq!(d.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Personal", "Work", "Banking", "Shopping"]);
        assert_eq!(d.iter().map(|c| c.color.as_str()).collect::<Vec<_>>(), ["blue", "orange", "green", "pink"]);
        for c in &d {
            assert!(COLORS.iter().any(|(n, _)| *n == c.color));
        }
        assert_eq!(clean_color("nope"), "blue");
        assert_eq!(hex("green"), "#51cd00");
    }

    #[test]
    fn new_ids_are_safe_and_unique() {
        let list = defaults();
        let id = new_id("My Bank / Ünïcode!", &list);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{id}");
        assert!(!list.iter().any(|c| c.id == id));
        assert!(new_id("", &list).starts_with("container-"));
    }

    #[test]
    fn palette_needs_the_word_container() {
        assert!(palette_items("work").is_empty());
        assert!(palette_items("cont").is_empty());
    }
}
