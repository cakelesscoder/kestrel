//! On-device page translation for Kestrel.
//!
//! Uses Firefox Translations' Bergamot/Marian models through the pure-Rust
//! [`fxtranslate`] engine. Models are discovered in Firefox Remote Settings
//! (`translations-models-v2`), downloaded once, SHA-256 verified and cached under the
//! directory given to [`Engine::new`]. Every Firefox model translates to or from
//! English; any other pair pivots through English (two models).
//!
//! Inline HTML (`<b>`, `<a href>`, `<em>` …) is carried across translation using the
//! model's own source↔target attention alignment, the same technique Firefox uses.
//!
//! Loaded models stay in memory (an LRU of a few models) and are dropped after
//! five idle minutes.

mod detect;
mod libre;
mod markup;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime};

use fxtranslate::cache::{Cache, ModelFiles, ensure_model};
use fxtranslate::engine::Engine as FxEngine;
use fxtranslate::fetch::{Fetch, NetworkFetch};
use fxtranslate::remote::{Record, parse_records, pick, records_url};
use fxtranslate::segment::{Segmenter, Span, reassemble};
use fxtranslate::shortlist::Shortlist;

pub use detect::detect_language;
use markup::{Markup, Piece};

/// The hub every Firefox model goes through.
const HUB: &str = "en";
/// Model context window (source tokens incl. EOS) — longer sentences are wrapped.
const MAX_TOKENS: usize = fxtranslate::segment::CONTEXT_WINDOW;
/// Re-check Remote Settings for new/updated models at most this often.
const RECORDS_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const RECORDS_FILE: &str = "records.json";

/// Translation engine handle. Cheap to clone; all clones share models and cache.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

struct Inner {
    cache: Cache,
    cache_dir: PathBuf,
    fetch: NetworkFetch,
    state: Mutex<State>,
    /// Serialises model downloads/loads so two tabs don't fetch the same model twice.
    load_lock: Mutex<()>,
    remote: Mutex<Option<String>>,
    records: Mutex<Option<(Arc<Vec<Record>>, Instant)>>,
    reaper_running: AtomicBool,
    threads: AtomicUsize,
}

#[derive(Default)]
struct State {
    /// Loaded models, least recently used first.
    models: Vec<Loaded>,
    max_models: usize,
    idle_timeout: Duration,
}

/// A loaded fxtranslate engine that can move between threads.
///
/// `fxtranslate::engine::Engine` is `Sync` (asserted upstream under the `threads`
/// feature) but not `Send`, only because its gemmology `PreparedB` weight buffers
/// hold a raw pointer and upstream chose to keep drop on the creating thread. The
/// buffer is a plain `aligned_alloc` freed with `free()` and an atomic byte counter
/// (`gemmology_shim.cpp: gemmology_free_b`), which is safe from any thread, so the
/// engine may be dropped by whichever thread releases the last `Arc` (e.g. the
/// idle reaper).
struct Model(FxEngine);
// SAFETY: see above — the only !Send field is a uniquely owned heap buffer whose
// deallocation is thread-agnostic; all other state is owned Rust data.
unsafe impl Send for Model {}
impl std::ops::Deref for Model {
    type Target = FxEngine;
    fn deref(&self) -> &FxEngine {
        &self.0
    }
}

struct Loaded {
    src: String,
    trg: String,
    model: Arc<Model>,
    last_used: Instant,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// English display name for a language code.
pub fn language_name(code: &str) -> String {
    match code {
        "ug" => "Uyghur".into(),
        "zh-Hans" => "Chinese (Simplified)".into(),
        "zh-Hant" => "Chinese (Traditional)".into(),
        "nb" => "Norwegian Bokmål".into(),
        _ => {
            let n = fxtranslate::lang::display_name(code);
            if n != code {
                return n.to_string();
            }
            // Languages page detection knows but no Firefox model covers.
            match code {
                "la" => "Latin",
                "eo" => "Esperanto",
                "yi" => "Yiddish",
                "jv" => "Javanese",
                "am" => "Amharic",
                "ka" => "Georgian",
                "hy" => "Armenian",
                "mr" => "Marathi",
                "kn" => "Kannada",
                "ne" => "Nepali",
                "pa" => "Punjabi",
                "si" => "Sinhala",
                "km" => "Khmer",
                "my" => "Burmese",
                "tk" => "Turkmen",
                "ak" => "Akan",
                "zu" => "Zulu",
                "sn" => "Shona",
                "af" => "Afrikaans",
                "or" => "Odia",
                "tl" => "Tagalog",
                "ur" => "Urdu",
                "gu" => "Gujarati",
                "be" => "Belarusian",
                "az" => "Azerbaijani",
                "uz" => "Uzbek",
                _ => code,
            }
            .to_string()
        }
    }
}

/// How a request is served.
enum Route {
    Same,
    /// Chain of `(src, trg)` model legs (1 = direct, 2 = pivot through English).
    Models(Vec<(String, String)>),
    /// No Firefox model exists for this pair.
    None,
}

impl Engine {
    /// Create an engine whose models are cached under `cache_dir`
    /// (`<cache_dir>/<src>-<trg>/{model.*.bin, vocab.*.spm, lex.*}` plus `records.json`).
    pub fn new(cache_dir: PathBuf) -> Engine {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        Engine {
            inner: Arc::new(Inner {
                cache: Cache::with_root(&cache_dir),
                cache_dir,
                fetch: NetworkFetch::new(),
                state: Mutex::new(State {
                    models: Vec::new(),
                    max_models: 3,
                    idle_timeout: Duration::from_secs(300),
                }),
                load_lock: Mutex::new(()),
                remote: Mutex::new(None),
                records: Mutex::new(None),
                reaper_running: AtomicBool::new(false),
                threads: AtomicUsize::new(threads),
            }),
        }
    }

    /// LibreTranslate endpoint (e.g. `https://libretranslate.example`) used only for
    /// pairs with no Firefox model. `None` disables the fallback. An API key, if the
    /// server needs one, is read from `KESTREL_LIBRETRANSLATE_KEY`.
    pub fn set_remote(&self, endpoint: Option<String>) {
        *lock(&self.inner.remote) = endpoint.filter(|e| !e.trim().is_empty());
    }

    /// Worker threads used per `translate` call (default: min(cores, 4)).
    pub fn set_threads(&self, n: usize) {
        self.inner.threads.store(n.max(1), Ordering::Relaxed);
    }

    /// Max models kept loaded (default 3: a pivot pair plus one more; ~60–150 MB each).
    pub fn set_max_models(&self, n: usize) {
        let mut st = lock(&self.inner.state);
        st.max_models = n.max(2);
        let evicted = evict_lru(&mut st);
        drop(st);
        drop(evicted);
        trim_heap();
    }

    /// Unload models idle for longer than this (default 5 minutes).
    pub fn set_idle_timeout(&self, d: Duration) {
        lock(&self.inner.state).idle_timeout = d;
    }

    /// Drop every loaded model now (e.g. on memory pressure).
    pub fn unload_all(&self) {
        let models = std::mem::take(&mut lock(&self.inner.state).models);
        drop(models);
        trim_heap();
    }

    /// Number of models currently resident.
    pub fn loaded_models(&self) -> usize {
        lock(&self.inner.state).models.len()
    }

    /// Supported languages as `(code, English name)`, sorted by name. Codes are the
    /// ones `translate` accepts (e.g. `zh-Hans`; plain `zh`, `zh-CN`, `pt-BR` … are
    /// normalised). May hit the network once a day to refresh the model list.
    pub fn languages(&self) -> Result<Vec<(String, String)>, String> {
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        let records = self.records(true);
        match &records {
            Ok(recs) => {
                for (s, t) in fxtranslate::remote::pairs(recs) {
                    map.entry(s.clone()).or_insert_with(|| language_name(&s));
                    map.entry(t.clone()).or_insert_with(|| language_name(&t));
                }
            }
            Err(_) => {
                for (s, t) in self.cached_pairs() {
                    map.entry(s.clone()).or_insert_with(|| language_name(&s));
                    map.entry(t.clone()).or_insert_with(|| language_name(&t));
                }
            }
        }
        if let Some(ep) = lock(&self.inner.remote).clone()
            && let Ok(list) = libre::languages(&ep) {
                for (c, n) in list {
                    map.entry(c).or_insert(n);
                }
            }
        if map.is_empty() {
            return Err(match records {
                Err(e) => e,
                Ok(_) => "No translation languages are available".into(),
            });
        }
        let mut v: Vec<_> = map.into_iter().collect();
        v.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(v)
    }

    /// True when translating `from → to` needs no download (models are on disk, or
    /// the languages are the same). Never touches the network.
    pub fn has_models(&self, from: &str, to: &str) -> bool {
        let (from, to) = (self.canon(from, false), self.canon(to, false));
        if from == to {
            return true;
        }
        let c = &self.inner.cache;
        if c.cached_model(&from, &to).is_some() {
            return true;
        }
        from != HUB
            && to != HUB
            && c.cached_model(&from, HUB).is_some()
            && c.cached_model(HUB, &to).is_some()
    }

    /// Download (if needed) and load the models for `from → to` without translating,
    /// e.g. right after the user picks a language, so the first batch is fast.
    pub fn prepare(&self, from: &str, to: &str) -> Result<(), String> {
        let (from, to) = (self.canon(from, true), self.canon(to, true));
        match self.route(&from, &to)? {
            Route::Models(legs) => {
                for (s, t) in legs {
                    self.model(&s, &t)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Translate `texts` from `from` to `to` (blocking — call from a worker thread).
    ///
    /// With `html = true` each text is an HTML fragment whose inline markup (b, i,
    /// a, span, em, strong, code, img, br …) is preserved; output is HTML with text
    /// escaped and only the input's own tags re-emitted. With `html = false` texts
    /// are plain. Output order and length match the input.
    pub fn translate(
        &self,
        from: &str,
        to: &str,
        texts: &[String],
        html: bool,
    ) -> Result<Vec<String>, String> {
        self.translate_cancellable(from, to, texts, html, None)
    }

    /// Like [`translate`](Self::translate), but stops early (returning an error)
    /// once `cancel` becomes true — checked between sentence batches.
    pub fn translate_cancellable(
        &self,
        from: &str,
        to: &str,
        texts: &[String],
        html: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<String>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let (from, to) = (self.canon(from, true), self.canon(to, true));
        let legs = match self.route(&from, &to)? {
            Route::Same => return Ok(texts.to_vec()),
            Route::Models(legs) => legs,
            Route::None => {
                return match lock(&self.inner.remote).clone() {
                    Some(ep) => libre::translate(&ep, &from, &to, texts, html),
                    None => Err(format!(
                        "No on-device model for {} → {}",
                        language_name(&from),
                        language_name(&to)
                    )),
                };
            }
        };
        // Load every leg up front so a missing second leg fails before any work.
        let models: Vec<Arc<Model>> =
            legs.iter().map(|(s, t)| self.model(s, t)).collect::<Result<_, _>>()?;
        let threads = self.inner.threads.load(Ordering::Relaxed);
        let mut cur: Vec<String> = texts.to_vec();
        for m in &models {
            cur = run_leg(m, &cur, html, threads, cancel)?;
        }
        // Touch again so a long job doesn't look idle to the reaper.
        self.touch(&legs);
        Ok(cur)
    }

    // ---- internals -------------------------------------------------------------

    /// Normalise a language tag to a Firefox model code (`de-DE` → `de`,
    /// `zh`/`zh-CN` → `zh-Hans`, `zh-TW` → `zh-Hant`, `no` → `nb`).
    fn canon(&self, code: &str, allow_network: bool) -> String {
        let code = code.trim().replace('_', "-");
        let lower = code.to_ascii_lowercase();
        let primary = lower.split('-').next().unwrap_or("").to_string();
        if primary == "zh" {
            let trad = ["tw", "hk", "mo", "hant"].iter().any(|r| lower.split('-').any(|p| p == *r));
            return if trad { "zh-Hant".into() } else { "zh-Hans".into() };
        }
        let known: HashSet<String> = match self.records(allow_network) {
            Ok(r) => fxtranslate::remote::pairs(&r).into_iter().flat_map(|(s, t)| [s, t]).collect(),
            Err(_) => self.cached_pairs().into_iter().flat_map(|(s, t)| [s, t]).collect(),
        };
        if let Some(k) = known.iter().find(|k| k.eq_ignore_ascii_case(&code)) {
            return k.clone();
        }
        match primary.as_str() {
            "no" if known.contains("nb") || known.is_empty() => "nb".into(),
            "iw" => "he".into(),
            "in" => "id".into(),
            "fil" => "tl".into(),
            _ => primary,
        }
    }

    fn cached_pairs(&self) -> Vec<(String, String)> {
        let Ok(list) = self.inner.cache.list_cached() else { return Vec::new() };
        list.into_iter()
            .filter_map(|p| {
                // `zh-Hans-en` / `en-zh-Hant`: split on the hyphen that leaves two known halves.
                let n = &p.name;
                if let Some(rest) = n.strip_prefix("en-") {
                    return Some(("en".into(), rest.to_string()));
                }
                n.strip_suffix("-en").map(|s| (s.to_string(), "en".into()))
            })
            .filter(|(s, t)| self.inner.cache.cached_model(s, t).is_some())
            .collect()
    }

    /// Model records: memory → fresh disk copy → network → stale disk copy.
    fn records(&self, allow_network: bool) -> Result<Arc<Vec<Record>>, String> {
        let mut slot = lock(&self.inner.records);
        if let Some((r, at)) = slot.as_ref()
            && (!allow_network || at.elapsed() < RECORDS_MAX_AGE) {
                return Ok(r.clone());
            }
        let path = self.inner.cache_dir.join(RECORDS_FILE);
        let disk_age = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok());
        let from_disk = |p: &Path| -> Option<Vec<Record>> {
            let s = std::fs::read_to_string(p).ok()?;
            parse_records(&s).ok().filter(|r| !r.is_empty())
        };
        if (disk_age.is_some_and(|a| a < RECORDS_MAX_AGE) || (!allow_network && disk_age.is_some()))
            && let Some(r) = from_disk(&path) {
                let r = Arc::new(r);
                *slot = Some((r.clone(), Instant::now()));
                return Ok(r);
            }
        if !allow_network {
            return Err("Translation model list not downloaded yet".into());
        }
        let fetched = self.inner.fetch.get(&records_url()).and_then(|body| {
            let text = String::from_utf8(body).map_err(|e| e.to_string())?;
            let r = parse_records(&text)?;
            if r.is_empty() {
                return Err("empty model list".into());
            }
            let _ = std::fs::create_dir_all(&self.inner.cache_dir);
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
            Ok(r)
        });
        match fetched {
            Ok(r) => {
                let r = Arc::new(r);
                *slot = Some((r.clone(), Instant::now()));
                Ok(r)
            }
            Err(e) => match from_disk(&path) {
                Some(r) => {
                    let r = Arc::new(r);
                    *slot = Some((r.clone(), Instant::now()));
                    Ok(r)
                }
                None => Err(format!("Couldn't fetch the list of translation models ({e})")),
            },
        }
    }

    fn route(&self, from: &str, to: &str) -> Result<Route, String> {
        if from == to {
            return Ok(Route::Same);
        }
        let c = &self.inner.cache;
        let cached = |s: &str, t: &str| c.cached_model(s, t).is_some();
        // Fully cached routes need no model list (works offline).
        if cached(from, to) {
            return Ok(Route::Models(vec![(from.into(), to.into())]));
        }
        let pivot = from != HUB && to != HUB;
        if pivot && cached(from, HUB) && cached(HUB, to) {
            return Ok(Route::Models(vec![(from.into(), HUB.into()), (HUB.into(), to.into())]));
        }
        let records = match self.records(true) {
            Ok(r) => r,
            // Can't tell whether a Firefox model exists; let the remote try if set.
            Err(e) if lock(&self.inner.remote).is_some() => {
                let _ = e;
                return Ok(Route::None);
            }
            Err(e) => return Err(e),
        };
        let has = |s: &str, t: &str| cached(s, t) || pick(&records, "model", s, t).is_some();
        if has(from, to) {
            Ok(Route::Models(vec![(from.into(), to.into())]))
        } else if pivot && has(from, HUB) && has(HUB, to) {
            Ok(Route::Models(vec![(from.into(), HUB.into()), (HUB.into(), to.into())]))
        } else {
            Ok(Route::None)
        }
    }

    fn touch(&self, legs: &[(String, String)]) {
        let mut st = lock(&self.inner.state);
        let now = Instant::now();
        for m in st.models.iter_mut() {
            if legs.iter().any(|(s, t)| *s == m.src && *t == m.trg) {
                m.last_used = now;
            }
        }
    }

    fn lookup(&self, src: &str, trg: &str) -> Option<Arc<Model>> {
        let mut st = lock(&self.inner.state);
        let i = st.models.iter().position(|m| m.src == src && m.trg == trg)?;
        let mut m = st.models.remove(i);
        m.last_used = Instant::now();
        let model = m.model.clone();
        st.models.push(m);
        Some(model)
    }

    /// Get a loaded model, downloading and loading it if needed.
    fn model(&self, src: &str, trg: &str) -> Result<Arc<Model>, String> {
        if let Some(m) = self.lookup(src, trg) {
            return Ok(m);
        }
        let _guard = lock(&self.inner.load_lock);
        if let Some(m) = self.lookup(src, trg) {
            return Ok(m);
        }
        let pair = format!("{} → {}", language_name(src), language_name(trg));
        let files = match self.inner.cache.cached_model(src, trg) {
            Some(f) => f,
            None => {
                let records = self.records(true)?;
                ensure_model(&self.inner.fetch, &self.inner.cache, &records, src, trg).map_err(
                    |e| format!("Couldn't download the {pair} translation model ({e})"),
                )?
            }
        };
        let model = Arc::new(
            load_model(&files).map_err(|e| format!("Couldn't load the {pair} translation model ({e})"))?,
        );
        let mut st = lock(&self.inner.state);
        st.models.push(Loaded {
            src: src.into(),
            trg: trg.into(),
            model: model.clone(),
            last_used: Instant::now(),
        });
        let evicted = evict_lru(&mut st);
        drop(st);
        if !evicted.is_empty() {
            drop(evicted);
            trim_heap();
        }
        self.start_reaper();
        Ok(model)
    }

    /// Background thread that unloads idle models; exits once nothing is loaded.
    fn start_reaper(&self) {
        if self.inner.reaper_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let spawned = std::thread::Builder::new()
            .name("kestrel-translate-reaper".into())
            .spawn(move || {
                loop {
                    let tick = match weak.upgrade() {
                        Some(inner) => (lock(&inner.state).idle_timeout / 4)
                            .clamp(Duration::from_millis(250), Duration::from_secs(20)),
                        None => return,
                    };
                    std::thread::sleep(tick);
                    let Some(inner) = weak.upgrade() else { return };
                    let mut st = lock(&inner.state);
                    let timeout = st.idle_timeout;
                    let (idle, keep): (Vec<Loaded>, Vec<Loaded>) = std::mem::take(&mut st.models)
                        .into_iter()
                        .partition(|m| m.last_used.elapsed() >= timeout);
                    st.models = keep;
                    let empty = st.models.is_empty();
                    if empty {
                        inner.reaper_running.store(false, Ordering::Release);
                    }
                    drop(st);
                    if !idle.is_empty() {
                        drop(idle);
                        trim_heap();
                    }
                    if empty {
                        return;
                    }
                }
            });
        if spawned.is_err() {
            self.inner.reaper_running.store(false, Ordering::Release);
        }
    }
}

fn evict_lru(st: &mut State) -> Vec<Loaded> {
    let excess = st.models.len().saturating_sub(st.max_models);
    st.models.drain(..excess).collect()
}

fn load_model(files: &ModelFiles) -> Result<Model, String> {
    // Memory-mapped weights: file-backed pages, cheaper RSS and instantly freed.
    let mut m = FxEngine::load_mmapped(&files.model, &files.src_vocab, &files.trg_vocab)?;
    if let Some(lex) = &files.lex
        && let Ok(s) = Shortlist::load(lex) {
            m = m.with_shortlist(s);
        }
    Ok(Model(m))
}

/// Hand freed heap pages back to the OS after unloading a model (glibc keeps them
/// otherwise, so RSS would never drop).
fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: plain libc call with no preconditions.
        unsafe {
            malloc_trim(0);
        }
    }
}

// ---- the translation pipeline -----------------------------------------------------

/// A text prepared for translation: its plain text, sentence spans and (for HTML)
/// the parsed markup.
struct Prepared {
    text: String,
    spans: Vec<Span>,
    markup: Option<Markup>,
}

/// One sentence to translate.
struct Job {
    item: usize,
    span: Span,
    /// Needs alignment-based tag transfer.
    aligned: bool,
    tokens: usize,
}

enum Out {
    Plain(String),
    Pieces(Vec<Piece>),
}

enum Task {
    Batch(Vec<usize>),
    One(usize),
}

/// Max sentences per batched decode, and padded-token budget per batch.
const BATCH_SENTENCES: usize = 32;
const BATCH_TOKENS: usize = 2048;

fn run_leg(
    model: &Model,
    texts: &[String],
    html: bool,
    threads: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<String>, String> {
    let seg = fxtranslate::segment::IcuSegmenter::new();
    let prepared: Vec<Prepared> = texts
        .iter()
        .map(|t| {
            let markup = html.then(|| Markup::parse(t));
            let text = match &markup {
                Some(m) => m.text.clone(),
                None => t.clone(),
            };
            let spans = seg.sentences(&text);
            Prepared { text, spans, markup: markup.filter(|m| m.has_elements()) }
        })
        .collect();

    let mut jobs = Vec::new();
    for (item, p) in prepared.iter().enumerate() {
        for s in &p.spans {
            let sentence = s.of(&p.text);
            let aligned = p.markup.as_ref().is_some_and(|m| !m.uniform(s.start, s.end));
            let tokens = model.src_ids(sentence).len();
            jobs.push(Job { item, span: *s, aligned, tokens });
        }
    }

    // Group plain sentences of similar length into batches (less padding); long
    // and aligned sentences are single tasks. Biggest work first for load balance.
    let mut plain: Vec<usize> =
        (0..jobs.len()).filter(|&j| !jobs[j].aligned && jobs[j].tokens <= MAX_TOKENS).collect();
    plain.sort_by_key(|&j| std::cmp::Reverse(jobs[j].tokens));
    let mut tasks: Vec<Task> = (0..jobs.len())
        .filter(|&j| jobs[j].aligned || jobs[j].tokens > MAX_TOKENS)
        .map(Task::One)
        .collect();
    let mut cur: Vec<usize> = Vec::new();
    for j in plain {
        let longest = cur.first().map(|&f| jobs[f].tokens).unwrap_or(jobs[j].tokens);
        if !cur.is_empty()
            && (cur.len() >= BATCH_SENTENCES || longest * (cur.len() + 1) > BATCH_TOKENS)
        {
            tasks.push(Task::Batch(std::mem::take(&mut cur)));
        }
        cur.push(j);
    }
    if !cur.is_empty() {
        tasks.push(Task::Batch(cur));
    }

    let next = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    let worker = || -> Vec<(usize, Out)> {
        let mut done = Vec::new();
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                cancelled.store(true, Ordering::Relaxed);
                return done;
            }
            let t = next.fetch_add(1, Ordering::Relaxed);
            let Some(task) = tasks.get(t) else { return done };
            match task {
                Task::Batch(js) => {
                    let src: Vec<&str> =
                        js.iter().map(|&j| jobs[j].span.of(&prepared[jobs[j].item].text)).collect();
                    let outs = model.translate_batch(&src);
                    done.extend(
                        js.iter().copied().zip(outs.iter().map(|o| Out::Plain(markup::fix_byte_fallback(o)))),
                    );
                }
                Task::One(j) => {
                    let job = &jobs[*j];
                    let p = &prepared[job.item];
                    let out = match (&p.markup, job.aligned && job.tokens <= MAX_TOKENS) {
                        (Some(m), true) => Out::Pieces(aligned_sentence(model, m, job.span)),
                        _ => Out::Plain(markup::fix_byte_fallback(&model.translate_long(job.span.of(&p.text)))),
                    };
                    done.push((*j, out));
                }
            }
        }
    };
    let n = threads.clamp(1, tasks.len().max(1));
    let mut results: Vec<Option<Out>> = (0..jobs.len()).map(|_| None).collect();
    if n == 1 {
        for (j, o) in worker() {
            results[j] = Some(o);
        }
    } else {
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..n).map(|_| s.spawn(worker)).collect();
            for h in handles {
                for (j, o) in h.join().expect("translation worker panicked") {
                    results[j] = Some(o);
                }
            }
        });
    }
    if cancelled.load(Ordering::Relaxed) {
        return Err("Translation cancelled".into());
    }

    // Reassemble each text from its sentences.
    let mut by_item: Vec<Vec<Out>> = prepared.iter().map(|_| Vec::new()).collect();
    for (job, out) in jobs.iter().zip(results) {
        by_item[job.item].push(out.expect("every sentence translated"));
    }
    Ok(prepared
        .iter()
        .zip(by_item)
        .zip(texts)
        .map(|((p, outs), original)| assemble(p, outs, html, original))
        .collect())
}

fn assemble(p: &Prepared, outs: Vec<Out>, html: bool, original: &str) -> String {
    if p.spans.is_empty() {
        // Nothing translatable (whitespace, punctuation-only, an image…): unchanged.
        return original.to_string();
    }
    let Some(m) = &p.markup else {
        let plain: Vec<String> = outs
            .into_iter()
            .map(|o| match o {
                Out::Plain(s) => s,
                Out::Pieces(_) => unreachable!("pieces only for markup"),
            })
            .collect();
        let joined = reassemble(&p.text, &p.spans, &plain);
        return if html { markup::escape(&joined) } else { joined };
    };

    // Markup: walk sentences and the gaps between them, placing literal elements
    // (img, br …) that sit in gaps at their original position.
    let lits: Vec<(usize, usize)> = m.literals().collect();
    let mut li = 0;
    let mut pieces = Vec::new();
    let mut pos = 0;
    // Emit gap text [from, to) with any literals positioned in it.
    let gap = |from: usize, to: usize, li: &mut usize, pieces: &mut Vec<Piece>| {
        let mut at = from;
        while let Some(&(e, p)) = lits.get(*li) {
            if p > to {
                break;
            }
            *li += 1;
            if p < from {
                continue; // inside an earlier aligned sentence: already placed
            }
            if p > at {
                pieces.push(Piece::Raw(m.text[at..p].to_string(), Some(m.path_at(at))));
                at = p;
            }
            pieces.push(Piece::Literal(e));
        }
        if to > at {
            pieces.push(Piece::Raw(m.text[at..to].to_string(), Some(m.path_at(at))));
        }
    };
    for (s, out) in p.spans.iter().zip(outs) {
        gap(pos, s.start, &mut li, &mut pieces);
        match out {
            Out::Plain(t) => pieces.push(Piece::Text(t, m.path_in(s.start, s.end))),
            Out::Pieces(ps) => pieces.extend(ps),
        }
        pos = s.end;
        // Literals strictly inside this sentence were placed by the aligner.
        while lits.get(li).is_some_and(|&(_, p)| p > s.start && p < s.end) {
            li += 1;
        }
    }
    gap(pos, m.text.len(), &mut li, &mut pieces);
    m.render(&pieces)
}

/// Translate one sentence containing inline markup and transfer the markup onto the
/// target tokens via the model's attention alignment.
fn aligned_sentence(model: &Model, m: &Markup, span: Span) -> Vec<Piece> {
    let sent = span.of(&m.text);
    let a = model.translate_aligned(sent);
    let n_src = a.source_tokens.len().saturating_sub(1); // drop EOS column
    if n_src == 0 || a.target_tokens.is_empty() {
        let t = markup::fix_byte_fallback(&a.target_text);
        return vec![Piece::Text(t, m.path_in(span.start, span.end))];
    }

    // Source token → raw byte range in `sent` (via normalized-text mapping).
    let norm = &a.source_normalized;
    let n16 = utf16_to_byte(norm);
    let n2r = norm_to_raw(sent, norm);
    let src_raw: Vec<(usize, usize)> = a.source_tokens[..n_src]
        .iter()
        .map(|t| {
            let nb = |u: usize| n16.get(u).copied().unwrap_or(norm.len());
            (n2r[nb(t.begin)], n2r[nb(t.end)])
        })
        .collect();
    let src_ctx: Vec<Vec<usize>> = src_raw
        .iter()
        .map(|&(r0, r1)| m.path_in(span.start + r0, span.start + r1.max(r0 + 1)))
        .collect();

    // Target tokens: text + context of the most-attended source token.
    let t16 = utf16_to_byte(&a.target_text);
    let tb = |u: usize| t16.get(u).copied().unwrap_or(a.target_text.len());
    let mut toks: Vec<(String, Vec<usize>, usize)> = Vec::new(); // (text, path, row)
    for (row, t) in a.target_tokens.iter().enumerate() {
        let text = &a.target_text[tb(t.begin)..tb(t.end)];
        if text.is_empty() {
            continue;
        }
        let r = &a.alignments[row][..n_src.min(a.alignments[row].len())];
        let mut s = argmax(r);
        // Punctuation follows the matching source punctuation (keeps a sentence's
        // final "." outside a link that ends the sentence), not the attention peak.
        let core = text.trim();
        if !core.is_empty() && core.chars().all(|c| c.is_ascii_punctuation() || "«»“”„‘’…–—¿¡。、！？".contains(c)) {
            let same = (0..n_src)
                .filter(|&k| sent[src_raw[k].0..src_raw[k].1.max(src_raw[k].0)].trim() == core)
                .max_by(|&x, &y| r[x].total_cmp(&r[y]));
            if let Some(k) = same {
                s = k;
            }
        }
        toks.push((text.to_string(), src_ctx[s].clone(), row));
    }
    if toks.is_empty() {
        let t = markup::fix_byte_fallback(&a.target_text);
        return vec![Piece::Text(t, m.path_in(span.start, span.end))];
    }
    // Byte-fallback pieces (`<0xC2>` `<0xB0>`) arrive one per token: merge each run
    // into its first token and decode it.
    let is_byte = |t: &str| t.len() == 6 && t.starts_with("<0x") && t.ends_with('>');
    let mut merged: Vec<(String, Vec<usize>, usize)> = Vec::with_capacity(toks.len());
    for t in toks {
        match merged.last_mut() {
            Some(last) if is_byte(&t.0) && last.0.ends_with('>') && last.0.contains("<0x") => {
                last.0.push_str(&t.0)
            }
            _ => merged.push(t),
        }
    }
    let mut toks: Vec<_> =
        merged.into_iter().map(|(t, p, r)| (markup::fix_byte_fallback(&t), p, r)).collect();

    // Elements present in the source but lost in the target (no token aligned to
    // them): attach each to the target token that attends to it most. Outermost
    // first so an inner element can still be re-attached inside it.
    let mut src_elems: Vec<usize> = src_ctx.iter().flatten().copied().collect();
    src_elems.sort_by_key(|&e| (m.path_of(e).len(), e));
    src_elems.dedup();
    for e in src_elems {
        if toks.iter().any(|(_, p, _)| p.contains(&e)) {
            continue;
        }
        let best = (0..toks.len())
            .max_by(|&x, &y| {
                let score = |k: usize| -> f32 {
                    let row = &a.alignments[toks[k].2];
                    (0..n_src).filter(|&s| src_ctx[s].contains(&e)).map(|s| row[s]).sum()
                };
                score(x).total_cmp(&score(y))
            })
            .unwrap();
        toks[best].1 = m.path_of(e);
    }

    // Literal elements strictly inside the sentence go before the target token that
    // attends most to the source token at their position.
    let mut inserts: Vec<(usize, usize)> = Vec::new(); // (token index, elem)
    for (e, p) in m.literals() {
        if p <= span.start || p >= span.end {
            continue;
        }
        let rel = p - span.start;
        let k = src_raw.iter().position(|&(r0, r1)| {
            // first token whose non-space content starts at/after the element
            let first = sent[r0..r1.max(r0)].find(|c: char| !c.is_whitespace()).map(|i| r0 + i);
            first.unwrap_or(r1) >= rel
        });
        let at = match k {
            Some(k) => (0..toks.len())
                .max_by(|&x, &y| a.alignments[toks[x].2][k].total_cmp(&a.alignments[toks[y].2][k]))
                .unwrap(),
            None => toks.len(),
        };
        inserts.push((at, e));
    }
    inserts.sort();

    let mut pieces = Vec::with_capacity(toks.len() + inserts.len());
    let mut ins = inserts.into_iter().peekable();
    for (i, (text, path, _)) in toks.into_iter().enumerate() {
        if ins.peek().is_some_and(|&(at, _)| at == i) {
            // Keep the word's leading space before the inserted element.
            let rest = text.trim_start();
            let ws = &text[..text.len() - rest.len()];
            if !ws.is_empty() {
                pieces.push(Piece::Raw(ws.to_string(), None));
            }
            let mut space_after = false;
            while ins.peek().is_some_and(|&(at, _)| at == i) {
                let (_, e) = ins.next().unwrap();
                pieces.push(Piece::Literal(e));
                let p = m.elems[e].start;
                space_after = m.text[p..].starts_with(char::is_whitespace)
                    && m.text[..p].ends_with(char::is_whitespace);
            }
            if space_after && !ws.is_empty() {
                pieces.push(Piece::Raw(ws.to_string(), None));
            }
            pieces.push(Piece::Text(rest.to_string(), path));
        } else {
            pieces.push(Piece::Text(text, path));
        }
    }
    for (_, e) in ins {
        pieces.push(Piece::Literal(e));
    }
    pieces
}

fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for i in 1..v.len() {
        if v[i] > v[best] {
            best = i;
        }
    }
    best
}

/// `out[u]` = byte offset of UTF-16 offset `u` in `s` (length = utf16 len + 1).
fn utf16_to_byte(s: &str) -> Vec<usize> {
    let mut out = Vec::with_capacity(s.len() + 1);
    for (b, c) in s.char_indices() {
        for _ in 0..c.len_utf16() {
            out.push(b);
        }
    }
    out.push(s.len());
    out
}

/// Map every byte offset of SentencePiece-normalised text back to a byte offset in
/// the raw sentence. Normalisation mostly rewrites whitespace (`▁`, collapsing,
/// a dummy prefix) and applies NFKC; a greedy walk is accurate enough for placing
/// tags at token granularity.
fn norm_to_raw(raw: &str, norm: &str) -> Vec<usize> {
    let mut map = vec![raw.len(); norm.len() + 1];
    let rc: Vec<(usize, char)> = raw.char_indices().collect();
    let mut i = 0; // index into rc
    let raw_at = |i: usize| rc.get(i).map(|x| x.0).unwrap_or(raw.len());
    for (j, nc) in norm.char_indices() {
        let n_ws = nc == '▁' || nc.is_whitespace();
        if n_ws {
            // Matches one or more raw whitespace chars, or nothing (dummy prefix).
            let start = raw_at(i);
            while rc.get(i).is_some_and(|x| x.1.is_whitespace()) {
                i += 1;
            }
            for k in 0..nc.len_utf8() {
                map[j + k] = start;
            }
            continue;
        }
        // Skip raw whitespace the normaliser dropped.
        while rc.get(i).is_some_and(|x| x.1.is_whitespace()) {
            i += 1;
        }
        let here = raw_at(i);
        for k in 0..nc.len_utf8() {
            map[j + k] = here;
        }
        if rc.get(i).is_some() {
            i += 1;
        }
    }
    map[norm.len()] = raw_at(i).max(map.get(norm.len().wrapping_sub(1)).copied().unwrap_or(0));
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_mapping_handles_dummy_prefix_and_spaces() {
        let raw = "Hello  world";
        let norm = "▁Hello▁world";
        let m = norm_to_raw(raw, norm);
        let w = norm.find("world").unwrap();
        assert_eq!(&raw[m[w]..], "world");
        assert_eq!(m[norm.len()], raw.len());
    }
}
