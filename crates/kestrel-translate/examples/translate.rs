//! Translate text from the command line with kestrel-translate.
//!
//!   cargo run -p kestrel-translate --example translate -- de en "Guten Morgen, wie geht es dir?"
//!   cargo run -p kestrel-translate --example translate -- --html de en 'Lies <a href="/x">den <b>ganzen</b> Artikel</a>.'
//!   cargo run -p kestrel-translate --example translate -- --file article.txt de en   (one paragraph per line)
//!
//! Options: --html, --file PATH, --cache DIR (default ~/.cache/kestrel/translate),
//!          --threads N, --detect, --languages, --remote URL,
//!          --json  (stdin: [{"id":1,"html":"…"}] as produced by translate.js; stdout: same shape, translated)
use std::time::Instant;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut flag = |name: &str| -> bool {
        match args.iter().position(|a| a == name) {
            Some(i) => {
                args.remove(i);
                true
            }
            None => false,
        }
    };
    let html = flag("--html");
    let detect = flag("--detect");
    let list = flag("--languages");
    let json = flag("--json");
    let mut opt = |name: &str| -> Option<String> {
        let i = args.iter().position(|a| a == name)?;
        args.remove(i);
        (i < args.len()).then(|| args.remove(i))
    };
    let file = opt("--file");
    let threads = opt("--threads");
    let remote = opt("--remote");
    let cache = opt("--cache").map(Into::into).unwrap_or_else(|| {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var("HOME").unwrap()).join(".cache"));
        base.join("kestrel").join("translate")
    });

    let engine = kestrel_translate::Engine::new(cache);
    if let Some(n) = threads {
        engine.set_threads(n.parse().expect("--threads N"));
    }
    engine.set_remote(remote);

    if list {
        match engine.languages() {
            Ok(l) => l.iter().for_each(|(c, n)| println!("{c}\t{n}")),
            Err(e) => eprintln!("error: {e}"),
        }
        return;
    }
    if detect {
        println!("{:?}", kestrel_translate::detect_language(&args.join(" ")));
        return;
    }
    if args.len() < 2 {
        eprintln!("usage: translate [--html] [--file PATH] FROM TO [TEXT...]");
        std::process::exit(2);
    }
    let (from, to) = (args[0].clone(), args[1].clone());
    if json {
        use std::io::Read;
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input).unwrap();
        let segs: Vec<serde_json::Value> = serde_json::from_str(&input).expect("JSON array");
        let texts: Vec<String> =
            segs.iter().map(|s| s["html"].as_str().unwrap_or_default().to_string()).collect();
        let t = Instant::now();
        let out = engine.translate(&from, &to, &texts, true).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            std::process::exit(1)
        });
        eprintln!("[{} segments in {:.2}s]", texts.len(), t.elapsed().as_secs_f64());
        let res: Vec<serde_json::Value> = segs
            .iter()
            .zip(out)
            .map(|(s, h)| serde_json::json!({"id": s["id"], "html": h}))
            .collect();
        println!("{}", serde_json::Value::Array(res));
        return;
    }
    let texts: Vec<String> = match file {
        Some(f) => std::fs::read_to_string(f)
            .expect("read --file")
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect(),
        None => args[2..].to_vec(),
    };
    let words: usize = texts.iter().map(|t| t.split_whitespace().count()).sum();
    eprintln!("[models cached already: {}]", engine.has_models(&from, &to));

    let t0 = Instant::now();
    if let Err(e) = engine.prepare(&from, &to) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    let t_load = t0.elapsed();
    let t1 = Instant::now();
    match engine.translate(&from, &to, &texts, html) {
        Ok(out) => {
            let t_tr = t1.elapsed();
            if texts.len() <= 20 {
                out.iter().for_each(|o| println!("{o}"));
            } else {
                out.iter().take(3).for_each(|o| println!("{o}"));
                println!("… ({} segments)", out.len());
            }
            eprintln!(
                "[download+load {:.2}s | translate {} segments / {} words in {:.2}s = {:.0} words/s | models resident: {}]",
                t_load.as_secs_f64(),
                texts.len(),
                words,
                t_tr.as_secs_f64(),
                words as f64 / t_tr.as_secs_f64().max(1e-9),
                engine.loaded_models()
            );
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
