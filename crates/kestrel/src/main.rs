//! Kestrel: a light, private, keyboard-friendly browser on WebKitGTK.

mod apps;
mod autofill;
mod blocker;
mod browser;
mod commands;
mod containers;
mod dark;
mod db;
mod downloads;
mod downloads_panel;
mod engine;
mod features;
mod ffsync;
mod gpu;
mod import;
mod internal;
mod keys;
mod pdf;
mod quit;
mod screenshot;
mod pip;
mod portal;
mod session;
mod settings;
mod star_menu;
mod tab;
mod tabstrip;
mod theme;
mod translate;
mod update;
mod wk;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
#[allow(unused_imports)]
use wk::*;

fn open_uris(uris: &[String], private: bool) {
    let win = if private {
        browser::BrowserWindow::new(true)
    } else {
        match browser::active_window().filter(|w| !w.private) {
            Some(w) => w,
            None => browser::BrowserWindow::new(false),
        }
    };
    for (i, u) in uris.iter().enumerate() {
        let uri = browser::resolve_input(u);
        win.new_tab(&uri, i == 0);
    }
    win.win.present();
}

fn discard_timer() {
    glib::timeout_add_seconds_local(60, || {
        let mins = settings::get().discard_after_min;
        if mins == 0 {
            return glib::ControlFlow::Continue;
        }
        let limit = std::time::Duration::from_secs(mins as u64 * 60);
        for w in browser::windows() {
            let current = w.current();
            for t in w.tabs.borrow().iter() {
                let is_current = current.as_ref().is_some_and(|c| std::rc::Rc::ptr_eq(c, t));
                if !is_current && !t.pinned.get() && t.view().is_some() && t.last_active.get().elapsed() > limit {
                    if t.view().is_some_and(|v| !v.is_playing_audio()) {
                        t.discard();
                    }
                }
            }
        }
        glib::ControlFlow::Continue
    });
}

fn app_actions(app: &gtk::Application) {
    let open_file = gio::SimpleAction::new("open-file", Some(glib::VariantTy::STRING));
    open_file.connect_activate(|_, p| {
        if let Some(path) = p.and_then(|v| v.str().map(String::from)) {
            downloads::open_path(&path, false);
        }
    });
    app.add_action(&open_file);
    let show_file = gio::SimpleAction::new("show-file", Some(glib::VariantTy::STRING));
    show_file.connect_activate(|_, p| {
        if let Some(path) = p.and_then(|v| v.str().map(String::from)) {
            downloads::open_path(&path, true);
        }
    });
    app.add_action(&show_file);
}

fn a11y_bus_reachable() -> bool {
    let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") else { return true };
    let sock = std::path::Path::new(&rt).join("at-spi").join("bus_0");
    let alt = std::path::Path::new(&rt).join("at-spi").join("bus");
    [sock, alt].iter().any(|p| std::os::unix::net::UnixStream::connect(p).is_ok())
}

fn main() -> glib::ExitCode {
    // `kestrel --features` lists WebKit's feature flags (WebGPU etc.) and exits.
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version") {
        println!("Kestrel {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    // Firefox started us to sync with it.
    if ffsync::is_host(&args) {
        return if ffsync::run_host() { glib::ExitCode::SUCCESS } else { glib::ExitCode::FAILURE };
    }
    // `kestrel --setup-firefox-sync`: let the Kestrel Sync add-on find us.
    if args.iter().any(|a| a == "--setup-firefox-sync") {
        return match ffsync::set_up() {
            Ok(()) => {
                println!("Firefox can now sync with Kestrel through the Kestrel Sync add-on.");
                glib::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("kestrel: {e}");
                glib::ExitCode::FAILURE
            }
        };
    }
    let after_update = std::env::var_os(update::RESTORE_VAR).is_some();
    unsafe { std::env::remove_var(update::RESTORE_VAR) };
    // What we're about to set for ourselves, so a restart can start clean.
    let ours: Vec<&str> = ["WEBKIT_DISABLE_DMABUF_RENDERER", "JSC_useSharedArrayBuffer", "NO_AT_BRIDGE"].into_iter().filter(|v| std::env::var_os(v).is_none()).collect();
    // `kestrel --import-check` lists importable profiles and test-decrypts their saved
    // passwords, printing counts only (never a username or password).
    if args.iter().any(|a| a == "--import-check") {
        for p in import::profiles() {
            let s = import::summary(&p);
            let dec = match import::read_logins(&p.path, "") {
                Ok(l) => format!("{} decrypted", l.len()),
                Err(e) => format!("not decrypted: {e}"),
            };
            println!("{} {} [{}] default={} bookmarks={} history={} cookies={} passwords={} ({dec})", p.browser, p.name, p.path.display(), p.default, s["bookmarks"], s["history"], s["cookies"], s["passwords"]);
        }
        return glib::ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--features") {
        gtk::init().expect("gtk");
        let v = engine::features_json();
        for f in v.as_array().into_iter().flatten() {
            println!("{} status={} default={} enabled(after apply)={}", f["id"], f["status"], f["default"], f["enabled"]);
        }
        if args.iter().any(|a| a == "--all") {
            for f in engine::all_feature_ids() {
                println!("{f}");
            }
        }
        return glib::ExitCode::SUCCESS;
    }
    // NVIDIA's proprietary driver can blank WebKit's DMA-BUF renderer under Wayland. Only turn
    // the renderer off when NVIDIA really draws this session: on a hybrid laptop the driver is
    // loaded but the desktop runs on the other GPU, and the fallback halves the frame rate.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() && gpu::nvidia_draws_session() {
        unsafe { std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1") };
    }

    // JavaScriptCore only has a process-wide switch for SharedArrayBuffer; pages that aren't
    // cross-origin isolated have it taken away again by engine::SAB_GUARD.
    if settings::get().shared_array_buffer {
        unsafe { std::env::set_var("JSC_useSharedArrayBuffer", "1") };
    }
    // With no reachable accessibility bus the AT-SPI bridge can crash inside WebKit when
    // views go away; nothing could be listening anyway, so skip the bridge then.
    if std::env::var_os("NO_AT_BRIDGE").is_none() && !a11y_bus_reachable() {
        unsafe { std::env::set_var("NO_AT_BRIDGE", "1") };
    }
    // `kestrel --app <id>`: an installed web app, in its own process and profile.
    let web_app = match args.iter().position(|a| a == "--app").and_then(|i| args.get(i + 1)) {
        Some(id) => match apps::enter(id) {
            Ok(a) => Some(a),
            Err(e) => {
                eprintln!("kestrel: {e}");
                return glib::ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let app_id = match web_app {
        Some(a) => {
            glib::set_prgname(Some(&apps::wm_id(&a.id)));
            glib::set_application_name(&a.name);
            apps::gapp_id(&a.id)
        }
        None => {
            glib::set_prgname(Some("kestrel"));
            glib::set_application_name("Kestrel");
            theme::APP_ID.to_string()
        }
    };
    let app = gtk::Application::new(Some(&app_id), gio::ApplicationFlags::HANDLES_COMMAND_LINE);
    app.add_main_option("app", glib::Char::from(b'a'), glib::OptionFlags::NONE, glib::OptionArg::String, "Run an installed web app", Some("ID"));
    app.add_main_option("private", glib::Char::from(b'p'), glib::OptionFlags::NONE, glib::OptionArg::None, "Open a private window", None);
    app.add_main_option("new-window", glib::Char::from(b'w'), glib::OptionFlags::NONE, glib::OptionArg::None, "Open a new window", None);

    app.connect_startup(|app| {
        browser::set_app(app);
        db::open();
        pdf::cleanup();
        theme::apply();
        theme::watch();
        blocker::init();
        app_actions(app);
        if apps::current().is_some() {
            discard_timer();
            return;
        }
        session::start_autosave();
        discard_timer();
        theme::on_change(internal::refresh_internal_pages);
        portal::init();
        update::init();
    });

    app.connect_command_line(move |app, cl| {
        if let Some(a) = apps::current() {
            // Launching an app that's already open just brings its window up.
            match browser::windows().first() {
                Some(w) => w.win.present(),
                None => {
                    apps::apply_seed_cookies();
                    let w = browser::BrowserWindow::new(false);
                    w.new_tab(&a.url, true);
                    w.win.present();
                }
            }
            app.activate();
            return glib::ExitCode::SUCCESS;
        }
        let opts = cl.options_dict();
        let private = opts.contains("private");
        let new_window = opts.contains("new-window");
        let uris: Vec<String> = cl
            .arguments()
            .iter()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .filter(|a| !a.starts_with('-'))
            .map(|a| {
                // Relative file paths from the command line.
                let p = std::path::Path::new(&a);
                if !a.contains("://") && p.exists() {
                    let abs = cl.cwd().map(|c| c.join(p)).unwrap_or_else(|| p.to_path_buf());
                    format!("file://{}", abs.to_string_lossy())
                } else {
                    a
                }
            })
            .collect();
        let first_run = browser::windows().is_empty();
        if private {
            open_uris(&if uris.is_empty() { vec!["kestrel://newtab".into()] } else { uris }, true);
        } else if first_run {
            let restored = (after_update || settings::get().restore_session) && session::restore();
            if !uris.is_empty() {
                open_uris(&uris, false);
            } else if !restored {
                let w = browser::BrowserWindow::new(false);
                w.new_tab(&settings::get().homepage, true);
            }
        } else if new_window {
            let w = browser::BrowserWindow::new(false);
            if uris.is_empty() {
                w.new_tab(&settings::get().homepage, true);
            } else {
                for (i, u) in uris.iter().enumerate() {
                    w.new_tab(&browser::resolve_input(u), i == 0);
                }
            }
        } else if uris.is_empty() {
            let w = browser::BrowserWindow::new(false);
            w.new_tab(&settings::get().homepage, true);
        } else {
            open_uris(&uris, false);
        }
        app.activate();
        glib::ExitCode::SUCCESS
    });

    app.connect_activate(|_| {});

    app.connect_shutdown(|_| {
        if apps::current().is_some() {
            return;
        }
        session::save_now();
        pdf::cleanup();
    });

    let code = app.run();
    update::finish_restart(&ours);
    code
}
