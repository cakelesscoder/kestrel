//! Per-tab features: password manager (Secret Service via kestrel-vault), reader view
//! (Readability.js); page translation lives in translate.rs.

use crate::tab::{Tab, js_str};
use crate::{db, engine, settings};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime, WebView};

const READABILITY: &str = include_str!("js/Readability.js");

thread_local! {
    static VAULT: RefCell<Option<Result<kestrel_vault::Vault, String>>> = const { RefCell::new(None) };
}

pub fn vault() -> Result<kestrel_vault::Vault, String> {
    VAULT.with(|v| v.borrow_mut().get_or_insert_with(|| kestrel_vault::Vault::open_with(&settings::data_dir())).clone())
}

/// Run `work` on a worker thread, then `done` back on the main thread.
pub fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    glib::MainContext::default().spawn_local(async move {
        match gio::spawn_blocking(work).await {
            Ok(v) => done(v),
            Err(_) => eprintln!("kestrel: background task panicked"),
        }
    });
}

fn origin_of(uri: &str) -> Option<String> {
    let u = url::Url::parse(uri).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

// ---------- hooks ----------

pub fn attach(tab: &Rc<Tab>, view: &WebView, ucm: &UserContentManager) {
    crate::translate::attach(tab, view, ucm);
    if settings::get().password_manager && !tab.private {
        ucm.register_script_message_handler_in_world("kestrelPw", engine::WORLD);
        ucm.add_script(&UserScript::for_world(
            kestrel_vault::PASSWORDS_JS,
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::End,
            engine::WORLD,
            &[],
            &[],
        ));
        let weak = Rc::downgrade(tab);
        ucm.connect_script_message_received(Some("kestrelPw"), move |_, res| {
            let Some(t) = weak.upgrade() else { return };
            let Some(json) = res.js_value().and_then(|v| v.to_json(0)) else { return };
            let Ok(msg) = serde_json::from_str::<Value>(&json) else { return };
            password_message(&t, &msg);
        });
    }
    crate::autofill::attach(tab, ucm);
}

pub fn page_message(tab: &Rc<Tab>, msg: &Value) {
    if msg["t"] == "translate-more" {
        crate::translate::pending(tab);
    }
}

// ---------- passwords ----------

fn password_message(tab: &Rc<Tab>, msg: &Value) {
    let Some(origin) = origin_of(&tab.uri()) else { return };
    let Ok(v) = vault() else { return };
    match msg["type"].as_str().unwrap_or("") {
        "forms" => {
            if v.is_never(&origin) {
                return;
            }
            let weak = Rc::downgrade(tab);
            let p = crate::theme::palette();
            let hex = |c: (u8, u8, u8)| format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2);
            tab.run(&format!("KestrelPw.theme({{bg:'{}',fg:'{}',accent:'{}'}})", hex(p.bg), hex(p.fg), hex(p.accent)));
            let o2 = origin.clone();
            background(move || v.find(&o2), move |r| {
                let Some(t) = weak.upgrade() else { return };
                if let Ok(logins) = r {
                    let names: Vec<String> = logins.into_iter().map(|l| l.username).collect();
                    // offer even when empty: the dropdown can still generate passwords
                    t.run(&format!("KestrelPw.offer({})", serde_json::to_string(&names).unwrap_or("[]".into())));
                }
            });
        }
        "pick" => {
            let user = msg["username"].as_str().unwrap_or("").to_string();
            let weak = Rc::downgrade(tab);
            let (o2, u2) = (origin.clone(), user.clone());
            background(move || v.password(&o2, &u2), move |r| {
                let Some(t) = weak.upgrade() else { return };
                // The page may have navigated meanwhile: only fill the same origin.
                if origin_of(&t.uri()).as_deref() != Some(origin.as_str()) {
                    return;
                }
                if let Ok(Some(pw)) = r {
                    t.run(&format!("KestrelPw.fill({}, {})", js_str(&user), js_str(&pw)));
                }
            });
        }
        "submit" | "generated" => {
            let user = msg["username"].as_str().unwrap_or("").to_string();
            let pw = msg["newPassword"].as_str().or(msg["password"].as_str()).unwrap_or("").to_string();
            if pw.is_empty() || v.is_never(&origin) {
                return;
            }
            if msg["type"] == "generated" {
                // Remember generated passwords right away (the user may not get to submit).
                let (o2, v2, u2, p2) = (origin.clone(), v.clone(), user.clone(), pw.clone());
                if !u2.is_empty() {
                    background(move || v2.save(&o2, &u2, &p2), |_| {});
                }
                return;
            }
            let weak = Rc::downgrade(tab);
            let (o2, u2, v2) = (origin.clone(), user.clone(), v.clone());
            background(move || v2.password(&o2, &u2), move |existing| {
                let Some(t) = weak.upgrade() else { return };
                let existing = existing.ok().flatten();
                if existing.as_deref() == Some(pw.as_str()) {
                    return;
                }
                let host = engine::host_of(&origin);
                let text = match (&existing, user.is_empty()) {
                    (Some(_), _) => format!("Update the saved password for {user} on {host}?"),
                    (None, true) => format!("Save this password for {host}?"),
                    (None, false) => format!("Save the password for {user} on {host}?"),
                };
                let (o1, u1, p1, v1) = (origin.clone(), user.clone(), pw.clone(), v.clone());
                let (o3, v3) = (origin.clone(), v.clone());
                let weak2 = Rc::downgrade(&t);
                t.infobar_keep(
                    &format!("🔑  {text}"),
                    vec![
                        ("Save".into(), true, Box::new(move || {
                            let (o, u, p, v) = (o1.clone(), u1.clone(), p1.clone(), v1.clone());
                            let w = weak2.clone();
                            background(move || v.save(&o, &u, &p), move |r| {
                                if let (Err(e), Some(t)) = (r, w.upgrade()) {
                                    if let Some(win) = t.window() {
                                        win.toast(&format!("Couldn't save the password: {e}"));
                                    }
                                }
                            });
                        })),
                        ("Not now".into(), false, Box::new(|| {})),
                        ("Never for this site".into(), false, Box::new(move || v3.set_never(&o3, true))),
                    ],
                );
            });
        }
        _ => {}
    }
}

pub fn passwords_api(method: &str, p: &Value, reply: crate::internal::Reply) {
    let v = match vault() {
        Ok(v) => v,
        Err(e) => return reply.err(&e),
    };
    let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
    let (origin, user, pw, text) = (s("origin"), s("username"), s("password"), s("csv"));
    match method {
        "list" => background(move || v.list(), move |r| reply.result(r.map(|l| serde_json::to_value(l).unwrap_or_default()))),
        "reveal" => background(move || v.password(&origin, &user), move |r| reply.result(r.map(|p| json!(p)))),
        // Copied by the browser: the page's own clipboard call loses the click's user gesture
        // while the keyring answers.
        "copy" => background(move || v.password(&origin, &user), move |r| {
            reply.result(r.and_then(|p| p.ok_or_else(|| "No password saved".to_string())).map(|p| {
                crate::browser::copy(&p);
                Value::Null
            }))
        }),
        "save" => background(move || v.save(&origin, &user, &pw), move |r| reply.result(r.map(|_| Value::Null))),
        "delete" => background(move || v.delete(&origin, &user), move |r| reply.result(r.map(|_| Value::Null))),
        "import" => background(move || v.import_csv(&text), move |r| reply.result(r.map(|n| json!(n)))),
        "export" => background(move || v.export_csv(), move |r| reply.result(r.map(|c| json!(c)))),
        "never" => reply.ok(json!(v.never_list())),
        "unnever" => {
            v.set_never(&origin, false);
            reply.ok(Value::Null)
        }
        _ => reply.err("unknown passwords method"),
    }
}

pub use crate::translate::{translate, translate_api};

// ---------- reader view ----------

pub fn reader(tab: &Rc<Tab>) {
    if tab.reader.get() {
        tab.reader.set(false);
        if let Some(v) = tab.view() {
            v.reload();
        }
        return;
    }
    let js = format!(
        "(() => {{ {READABILITY}\n; try {{ const a = new Readability(document.cloneNode(true), {{charThreshold: 300}}).parse(); \
         return a ? JSON.stringify({{title: a.title, byline: a.byline, content: a.content, site: a.siteName, length: a.length, lang: document.documentElement.lang}}) : null; }} catch (e) {{ return null; }} }})()"
    );
    let weak = Rc::downgrade(tab);
    tab.eval(&js, move |r| {
        let Some(t) = weak.upgrade() else { return };
        let art = r.and_then(|j| serde_json::from_str::<String>(&j).ok()).and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let Some(a) = art else {
            if let Some(w) = t.window() {
                w.toast("Reader view isn't available for this page");
            }
            return;
        };
        let uri = t.uri();
        let p = crate::theme::palette();
        let hex3 = |c: (u8, u8, u8)| format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2);
        let hex = |r: u8, g: u8, b: u8| hex3((r, g, b));
        let words = a["length"].as_u64().unwrap_or(0) / 5;
        let html = format!(
            "<!DOCTYPE html><html lang=\"{lang}\"><head><meta charset=utf-8>\
             <meta http-equiv=Content-Security-Policy content=\"script-src 'none'; object-src 'none'\">\
             <title>{title}</title><style>\
             :root{{color-scheme:{scheme}}} body{{background:{bg};color:{fg};font:19px/1.7 'Iosevka Aile','Source Serif 4','Charter','Georgia',serif;margin:0}}\
             main{{max-width:42em;margin:0 auto;padding:56px 28px 120px}} h1{{font-size:2em;line-height:1.2;margin:0 0 .3em}}\
             .meta{{color:{muted};font:14px/1.5 system-ui,sans-serif;margin-bottom:2.2em}} a{{color:{accent}}}\
             img,video,figure{{max-width:100%;height:auto;border-radius:8px}} figcaption{{color:{muted};font-size:.8em}}\
             pre,code{{font-family:ui-monospace,monospace;font-size:.85em;background:{code};border-radius:6px}} pre{{padding:14px;overflow:auto}}\
             blockquote{{border-left:3px solid {accent};margin-left:0;padding-left:1em;color:{muted}}} table{{border-collapse:collapse}} td,th{{border:1px solid {code};padding:4px 8px}}\
             </style></head><body><main><h1>{title}</h1><div class=meta>{site}{byline} · {mins} min read · <a href=\"{uri_attr}\">original</a></div>{content}</main></body></html>",
            lang = db::html_escape(a["lang"].as_str().unwrap_or("")),
            scheme = if p.is_dark() { "dark" } else { "light" },
            bg = hex3(p.bg),
            fg = hex3(p.fg),
            muted = hex(((p.fg.0 as u16 * 6 + p.bg.0 as u16 * 4) / 10) as u8, ((p.fg.1 as u16 * 6 + p.bg.1 as u16 * 4) / 10) as u8, ((p.fg.2 as u16 * 6 + p.bg.2 as u16 * 4) / 10) as u8),
            accent = hex3(p.accent),
            code = if p.is_dark() { "rgba(255,255,255,.08)" } else { "rgba(0,0,0,.06)" },
            title = db::html_escape(a["title"].as_str().unwrap_or("")),
            site = db::html_escape(a["site"].as_str().unwrap_or(&engine::host_of(&uri))),
            byline = a["byline"].as_str().filter(|b| !b.is_empty()).map(|b| format!(" · {}", db::html_escape(b))).unwrap_or_default(),
            mins = (words / 230).max(1),
            uri_attr = db::html_escape(&uri),
            content = a["content"].as_str().unwrap_or(""),
        );
        if let Some(v) = t.view() {
            t.reader_pending.set(true);
            t.alt_pending.set(true);
            v.load_alternate_html(&html, &uri, Some(&uri));
        }
    });
}
