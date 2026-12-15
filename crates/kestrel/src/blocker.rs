//! Content blocking (WebKit content filters) and URL tracking-parameter stripping.
//!
//! Lists are downloaded / cached by `kestrel-privacy` (off the main thread) and compiled into a
//! `WebKitUserContentFilterStore` in `data_dir()/filters`. Compiled filters are loaded straight
//! from that store at startup, so blocking is active before any network traffic. Compiles run
//! one at a time (each list part is up to 150k rules) and the new filter is swapped into every
//! attached `UserContentManager` when it's ready.
//!
//! Everything here lives on the GTK main thread (thread-local state). The safe webkit2gtk crate
//! lacks the filter-store API, so that part is raw FFI against `webkit2gtk::ffi`.

use kestrel_privacy::{ClearUrls, ListStatus, Report, lists};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use webkit2gtk::glib::translate::{FromGlibPtrFull, ToGlibPtr};
use webkit2gtk::glib::prelude::*;
use webkit2gtk::{UserContentManager, ffi, gio, glib};

/// Identifier prefix of every filter we put in the store.
const ID_PREFIX: &str = "kestrel-";
/// How often the (24h-rate-limited) update check runs while the browser is open.
const CHECK_INTERVAL_SECS: u32 = 3 * 3600;
const COMPILED_INDEX: &str = "compiled.json";

// ---------------------------------------------------------------------------------------------
// FFI wrappers

/// Owned reference to a `WebKitUserContentFilter` (a ref-counted boxed type).
struct Filter(*mut ffi::WebKitUserContentFilter);

impl Filter {
    /// Takes ownership of a `transfer full` pointer.
    unsafe fn from_full(p: *mut ffi::WebKitUserContentFilter) -> Option<Filter> {
        (!p.is_null()).then_some(Filter(p))
    }
    fn identifier(&self) -> String {
        unsafe {
            let id = ffi::webkit_user_content_filter_get_identifier(self.0);
            if id.is_null() { String::new() } else { CStr::from_ptr(id).to_string_lossy().into_owned() }
        }
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        unsafe { ffi::webkit_user_content_filter_unref(self.0) }
    }
}

/// Owned reference to a `WebKitUserContentFilterStore` (a GObject).
struct Store(*mut ffi::WebKitUserContentFilterStore);

impl Drop for Store {
    fn drop(&mut self) {
        unsafe { glib::gobject_ffi::g_object_unref(self.0 as *mut _) }
    }
}

type AsyncDone = Box<dyn FnOnce(*mut glib::gobject_ffi::GObject, *mut gio::ffi::GAsyncResult)>;

/// Box a Rust closure as GAsyncReadyCallback user data. The trampoline consumes it exactly once.
fn async_cb(f: impl FnOnce(*mut glib::gobject_ffi::GObject, *mut gio::ffi::GAsyncResult) + 'static) -> glib::ffi::gpointer {
    let b: Box<AsyncDone> = Box::new(Box::new(f));
    Box::into_raw(b) as glib::ffi::gpointer
}

unsafe extern "C" fn trampoline(
    source: *mut glib::gobject_ffi::GObject,
    res: *mut gio::ffi::GAsyncResult,
    data: glib::ffi::gpointer,
) {
    let f: Box<AsyncDone> = unsafe { Box::from_raw(data as *mut AsyncDone) };
    f(source, res);
}

fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

unsafe fn take_error(err: *mut glib::ffi::GError) -> String {
    if err.is_null() {
        "unknown error".into()
    } else {
        unsafe { glib::Error::from_glib_full(err) }.message().to_string()
    }
}

impl Store {
    fn new(path: &Path) -> Store {
        let _ = std::fs::create_dir_all(path);
        let c = cstring(&path.to_string_lossy());
        // transfer full
        Store(unsafe { ffi::webkit_user_content_filter_store_new(c.as_ptr()) })
    }

    fn fetch_identifiers(&self, done: impl FnOnce(Vec<String>) + 'static) {
        unsafe {
            ffi::webkit_user_content_filter_store_fetch_identifiers(
                self.0,
                std::ptr::null_mut(),
                Some(trampoline),
                async_cb(move |src, res| {
                    let strv = ffi::webkit_user_content_filter_store_fetch_identifiers_finish(src as *mut _, res);
                    let mut ids = Vec::new();
                    if !strv.is_null() {
                        let mut p = strv;
                        while !(*p).is_null() {
                            ids.push(CStr::from_ptr(*p).to_string_lossy().into_owned());
                            p = p.add(1);
                        }
                        glib::ffi::g_strfreev(strv);
                    }
                    done(ids);
                }),
            );
        }
    }

    fn load(&self, id: &str, done: impl FnOnce(Result<Filter, String>) + 'static) {
        let c = cstring(id);
        unsafe {
            ffi::webkit_user_content_filter_store_load(
                self.0,
                c.as_ptr(),
                std::ptr::null_mut(),
                Some(trampoline),
                async_cb(move |src, res| {
                    let mut err = std::ptr::null_mut();
                    let f = ffi::webkit_user_content_filter_store_load_finish(src as *mut _, res, &mut err);
                    done(match Filter::from_full(f) {
                        Some(f) => Ok(f),
                        None => Err(take_error(err)),
                    });
                }),
            );
        }
    }

    fn save_from_file(&self, id: &str, path: &Path, done: impl FnOnce(Result<Filter, String>) + 'static) {
        let c = cstring(id);
        let file = gio::File::for_path(path);
        unsafe {
            ffi::webkit_user_content_filter_store_save_from_file(
                self.0,
                c.as_ptr(),
                file.to_glib_none().0,
                std::ptr::null_mut(),
                Some(trampoline),
                async_cb(move |src, res| {
                    let mut err = std::ptr::null_mut();
                    let f = ffi::webkit_user_content_filter_store_save_from_file_finish(src as *mut _, res, &mut err);
                    done(match Filter::from_full(f) {
                        Some(f) => Ok(f),
                        None => Err(take_error(err)),
                    });
                }),
            );
        }
    }

    fn remove(&self, id: &str) {
        let c = cstring(id);
        unsafe {
            ffi::webkit_user_content_filter_store_remove(
                self.0,
                c.as_ptr(),
                std::ptr::null_mut(),
                Some(trampoline),
                async_cb(|src, res| {
                    let mut err = std::ptr::null_mut();
                    if ffi::webkit_user_content_filter_store_remove_finish(src as *mut _, res, &mut err) == 0 {
                        eprintln!("kestrel blocker: removing old filter failed: {}", take_error(err));
                    }
                }),
            );
        }
    }
}

fn ucm_add(ucm: &UserContentManager, f: &Filter) {
    unsafe { ffi::webkit_user_content_manager_add_filter(ucm.to_glib_none().0, f.0) }
}

fn ucm_remove(ucm: &UserContentManager, f: &Filter) {
    unsafe { ffi::webkit_user_content_manager_remove_filter(ucm.to_glib_none().0, f.0) }
}

// ---------------------------------------------------------------------------------------------
// State

struct Attached {
    ucm: glib::WeakRef<UserContentManager>,
    /// Per-tab switch.
    enabled: bool,
    /// Our filters are currently added to it.
    applied: bool,
}

struct CompileJob {
    id: String,
    path: PathBuf,
    /// `updated` stamp of the source list, recorded once compiled.
    stamp: u64,
}

#[derive(Default)]
struct State {
    started: bool,
    store: Option<Rc<Store>>,
    filters: HashMap<String, Rc<Filter>>,
    managers: Vec<Attached>,
    clearurls: Option<Rc<ClearUrls>>,
    builtin: Option<Rc<ClearUrls>>,
    lists: Vec<ListStatus>,
    /// id → (source stamp, error) of the last failed compile (shown in `status()`).
    compile_errors: HashMap<String, (u64, String)>,
    clearurls_updated: u64,
    clearurls_error: Option<String>,
    last_check: u64,
    /// id → source `updated` stamp that's compiled in the store.
    compiled: HashMap<String, u64>,
    queue: VecDeque<CompileJob>,
    compiling: Option<(String, u64)>,
    updating: bool,
    /// A forced update was requested while one was running.
    pending_force: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

// Web apps use the browser's lists and compiled filters (and leave updating them to it).
fn lists_dir() -> PathBuf {
    crate::settings::main_cache_dir().join("lists")
}

fn filters_dir() -> PathBuf {
    crate::settings::main_data_dir().join("filters")
}

fn adblock_on() -> bool {
    crate::settings::get().adblock
}

/// Bring every attached manager in line with (global setting && per-tab switch); drop dead ones.
fn sync_managers(global: bool) {
    with(|s| {
        let filters: Vec<Rc<Filter>> = s.filters.values().cloned().collect();
        s.managers.retain_mut(|m| {
            let Some(ucm) = m.ucm.upgrade() else { return false };
            let want = global && m.enabled;
            if want && !m.applied {
                filters.iter().for_each(|f| ucm_add(&ucm, f));
                m.applied = true;
            } else if !want && m.applied {
                filters.iter().for_each(|f| ucm_remove(&ucm, f));
                m.applied = false;
            }
            true
        });
    });
}

/// Install `filter` under its id, replacing (and removing from managers) any previous one.
fn install_filter(filter: Filter) {
    let id = filter.identifier();
    let filter = Rc::new(filter);
    with(|s| {
        let old = s.filters.insert(id, filter.clone());
        s.managers.retain(|m| {
            let Some(ucm) = m.ucm.upgrade() else { return false };
            if m.applied {
                if let Some(old) = &old {
                    ucm_remove(&ucm, old);
                }
                ucm_add(&ucm, &filter);
            }
            true
        });
    });
}

fn uninstall_filter(id: &str) {
    with(|s| {
        if let Some(old) = s.filters.remove(id) {
            for m in &s.managers {
                if let (true, Some(ucm)) = (m.applied, m.ucm.upgrade()) {
                    ucm_remove(&ucm, &old);
                }
            }
        }
        s.compiled.remove(id);
        if let Some(store) = &s.store {
            store.remove(id);
        }
    });
}

fn read_compiled_index() -> HashMap<String, u64> {
    std::fs::read(filters_dir().join(COMPILED_INDEX))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_compiled_index(map: &HashMap<String, u64>) {
    let path = filters_dir().join(COMPILED_INDEX);
    if let Ok(b) = serde_json::to_vec(map) {
        if let Err(e) = kestrel_privacy::fetch::write_atomic(&path, &b) {
            eprintln!("kestrel blocker: writing {}: {e}", path.display());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Compiling

fn queue_compile(job: CompileJob) {
    with(|s| {
        if s.compiling.as_ref().is_some_and(|(id, st)| *id == job.id && *st == job.stamp) {
            return;
        }
        s.queue.retain(|j| j.id != job.id);
        s.queue.push_back(job);
    });
    next_compile();
}

fn next_compile() {
    let Some((store, job)) = with(|s| {
        if s.compiling.is_some() {
            return None;
        }
        let store = s.store.clone()?;
        let job = s.queue.pop_front()?;
        s.compiling = Some((job.id.clone(), job.stamp));
        Some((store, job))
    }) else {
        return;
    };
    let CompileJob { id, path, stamp } = job;
    let id2 = id.clone();
    store.save_from_file(&id, &path, move |res| {
        match res {
            Ok(filter) => {
                install_filter(filter);
                let map = with(|s| {
                    s.compile_errors.remove(&id2);
                    s.compiled.insert(id2.clone(), stamp);
                    s.compiled.clone()
                });
                write_compiled_index(&map);
            }
            Err(e) => {
                eprintln!("kestrel blocker: compiling {id2} failed: {e}");
                with(|s| s.compile_errors.insert(id2.clone(), (stamp, e)));
            }
        }
        with(|s| s.compiling = None);
        next_compile();
    });
}

/// Queue compiles for lists whose compiled filter is missing or older than the download, and
/// drop filters for list parts that no longer exist.
fn reconcile_filters() {
    if crate::apps::current().is_some() {
        return;
    }
    let (jobs, stale): (Vec<CompileJob>, Vec<String>) = with(|s| {
        let wanted: HashSet<&str> = s.lists.iter().map(|l| l.id.as_str()).collect();
        let jobs = s
            .lists
            .iter()
            .filter(|l| l.available && l.rules > 0 && l.rules <= lists::WEBKIT_MAX_RULES)
            // The index only lists filters present in the store (pruned at startup), so this
            // doesn't depend on the async loads having finished.
            .filter(|l| s.compiled.get(&l.id) != Some(&l.updated))
            // Don't retry a compile that already failed for this exact download.
            .filter(|l| s.compile_errors.get(&l.id).is_none_or(|(st, _)| *st != l.updated))
            .map(|l| CompileJob { id: l.id.clone(), path: l.path.clone(), stamp: l.updated })
            .collect();
        // Only prune when we have a real list of parts.
        let stale = if s.lists.iter().any(|l| l.available) {
            s.filters.keys().filter(|id| !wanted.contains(id.as_str())).cloned().collect()
        } else {
            Vec::new()
        };
        (jobs, stale)
    });
    for id in stale {
        uninstall_filter(&id);
    }
    for j in jobs {
        queue_compile(j);
    }
}

// ---------------------------------------------------------------------------------------------
// Updating

fn apply_report(r: Report) {
    with(|s| {
        if let Some(c) = r.clearurls {
            s.clearurls = Some(Rc::new(c));
        }
        s.lists = r.lists;
        s.clearurls_updated = r.clearurls_updated;
        s.clearurls_error = r.clearurls_error;
        s.last_check = s.last_check.max(r.last_check);
    });
    for l in with(|s| s.lists.clone()) {
        if let Some(e) = &l.error {
            eprintln!("kestrel blocker: {}: {e}", l.name);
        }
    }
    if let Some(e) = with(|s| s.clearurls_error.clone()) {
        eprintln!("kestrel blocker: ClearURLs: {e}");
    }
    reconcile_filters();
}

fn spawn_update(force: bool) {
    if crate::apps::current().is_some() {
        return;
    }
    let busy = with(|s| {
        if s.updating {
            s.pending_force |= force;
            true
        } else {
            s.updating = true;
            false
        }
    });
    if busy {
        return;
    }
    let dir = lists_dir();
    glib::MainContext::default().spawn_local(async move {
        match gio::spawn_blocking(move || lists::update(&dir, force)).await {
            Ok(report) => apply_report(report),
            Err(_) => eprintln!("kestrel blocker: list update thread panicked"),
        }
        let again = with(|s| {
            s.updating = false;
            std::mem::take(&mut s.pending_force)
        });
        if again {
            spawn_update(true);
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Public API

/// Start loading compiled filters / updating lists in the background. Call once at startup.
pub fn init() {
    if with(|s| std::mem::replace(&mut s.started, true)) {
        return;
    }
    let store = Rc::new(Store::new(&filters_dir()));
    with(|s| {
        s.store = Some(store.clone());
        s.compiled = read_compiled_index();
    });

    // 1. Previously compiled filters: active within milliseconds, no network.
    let st = store.clone();
    store.fetch_identifiers(move |ids| {
        // Forget index entries whose compiled filter is gone from the store.
        let gone = with(|s| {
            let before = s.compiled.len();
            s.compiled.retain(|id, _| ids.contains(id));
            s.compiled.len() != before
        });
        if gone {
            reconcile_filters();
        }
        for id in ids.into_iter().filter(|i| i.starts_with(ID_PREFIX)) {
            let id2 = id.clone();
            st.load(&id, move |res| match res {
                Ok(f) => install_filter(f),
                Err(e) => {
                    eprintln!("kestrel blocker: loading compiled filter {id2} failed: {e}");
                    with(|s| s.compiled.remove(&id2));
                    // Recompile from the cached download if we already know about it.
                    reconcile_filters();
                }
            });
        }
    });

    // 2. Cached ClearURLs rules + list status (parsing/compiling regexes off the main thread),
    //    then a network refresh (rate-limited to once per 24h inside kestrel-privacy).
    let dir = lists_dir();
    glib::MainContext::default().spawn_local(async move {
        match gio::spawn_blocking(move || lists::load_cached(&dir)).await {
            Ok(report) => apply_report(report),
            Err(_) => eprintln!("kestrel blocker: loading cached lists panicked"),
        }
        spawn_update(false);
    });

    glib::timeout_add_seconds_local(CHECK_INTERVAL_SECS, || {
        spawn_update(false);
        glib::ControlFlow::Continue
    });
}

/// Add the filters to this content manager now (if ready) and whenever lists are (re)compiled.
pub fn attach(ucm: &UserContentManager) {
    let known = with(|s| {
        s.managers.retain(|m| m.ucm.upgrade().is_some());
        s.managers.iter().any(|m| m.ucm.upgrade().as_ref() == Some(ucm))
    });
    if !known {
        with(|s| s.managers.push(Attached { ucm: ucm.downgrade(), enabled: true, applied: false }));
    }
    sync_managers(adblock_on());
}

/// Per-site switch: remove or restore filters for one tab's content manager.
pub fn set_enabled(ucm: &UserContentManager, enabled: bool) {
    let found = with(|s| {
        let mut found = false;
        for m in &mut s.managers {
            if m.ucm.upgrade().as_ref() == Some(ucm) {
                m.enabled = enabled;
                found = true;
            }
        }
        found
    });
    if !found {
        with(|s| s.managers.push(Attached { ucm: ucm.downgrade(), enabled, applied: false }));
    }
    sync_managers(adblock_on());
}

/// Re-read the global `adblock` setting and add/remove filters on every attached manager.
/// Call after the setting changes.
pub fn refresh_all() {
    sync_managers(adblock_on());
}

/// Strip tracking parameters / unwrap redirect links. `Some(clean)` when something changed.
pub fn clean_url(url: &str) -> Option<String> {
    if !crate::settings::get().strip_tracking_params {
        return None;
    }
    let rules = with(|s| match &s.clearurls {
        Some(c) => c.clone(),
        None => s.builtin.get_or_insert_with(|| Rc::new(ClearUrls::builtin())).clone(),
    });
    rules.clean(url)
}

/// For the settings page: lists, rule counts, last update, errors.
pub fn status() -> serde_json::Value {
    with(|s| {
        let lists: Vec<serde_json::Value> = s
            .lists
            .iter()
            .map(|l| {
                let mut v = serde_json::json!({
                    "name": l.name,
                    "id": l.id,
                    "rules": l.rules,
                    "updated": l.updated,
                    "active": s.filters.contains_key(&l.id),
                    "compiling": s.compiling.as_ref().is_some_and(|(id, _)| *id == l.id)
                        || s.queue.iter().any(|j| j.id == l.id),
                });
                if let Some(e) = s.compile_errors.get(&l.id).map(|(_, e)| e).or(l.error.as_ref()) {
                    v["error"] = e.clone().into();
                }
                v
            })
            .collect();
        let mut v = serde_json::json!({
            "enabled": adblock_on(),
            "lists": lists,
            "active_filters": s.filters.len(),
            "clearurls_providers": s.clearurls.as_ref().map(|c| c.provider_count()).unwrap_or(0),
            "clearurls_updated": s.clearurls_updated,
            "strip_tracking_params": crate::settings::get().strip_tracking_params,
            "last_check": s.last_check,
            "updating": s.updating,
        });
        if let Some(e) = &s.clearurls_error {
            v["clearurls_error"] = e.clone().into();
        }
        v
    })
}

/// Force a list refresh now.
pub fn update_now() {
    if !with(|s| s.started) {
        init();
    }
    spawn_update(true);
}
