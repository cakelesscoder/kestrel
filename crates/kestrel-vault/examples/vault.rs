//! Live self-test against the session's Secret Service (ksecretd / KWallet).
//! Saves, finds, reads, replaces, lists and deletes a fake login on
//! https://kestrel-selftest.invalid, then verifies it is gone.
//!
//!     CARGO_BUILD_JOBS=3 cargo run -p kestrel-vault --example vault

use kestrel_vault::Vault;

const ORIGIN: &str = "https://Kestrel-SelfTest.invalid:443/login?x=1";
const NORM: &str = "https://kestrel-selftest.invalid";
const USER: &str = "selftest-user";

fn main() {
    let dir = std::env::temp_dir().join("kestrel-vault-example");
    let v = Vault::open_with(&dir).expect("open");
    let t = std::time::Instant::now();
    let step = |name: &str| println!("[{:>6.2}s] {name}", t.elapsed().as_secs_f32());

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
        step("save");
        v.save(ORIGIN, USER, "first-Pa55word!")?;
        step("find");
        let found = v.find(NORM)?;
        println!("         {found:?}");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].origin, NORM);
        assert_eq!(found[0].username, USER);
        step("password");
        assert_eq!(v.password(NORM, USER)?.as_deref(), Some("first-Pa55word!"));
        assert_eq!(v.password(NORM, "nobody")?, None);
        step("save (replace)");
        v.save(NORM, USER, "second,\"quoted\" pw")?;
        assert_eq!(v.find(NORM)?.len(), 1, "replace must not duplicate");
        assert_eq!(v.password(NORM, USER)?.as_deref(), Some("second,\"quoted\" pw"));
        step("list");
        let all = v.list()?;
        println!("         {} Kestrel login(s) total", all.len());
        assert!(all.iter().any(|l| l.origin == NORM));
        step("export_csv");
        let csv = v.export_csv()?;
        assert!(csv.contains("https://kestrel-selftest.invalid,selftest-user,\"second,\"\"quoted\"\" pw\""));
        step("import_csv");
        let n = v.import_csv("url,username,password\nhttps://kestrel-selftest.invalid/x,imported,pw1\n")?;
        assert_eq!(n, 1);
        assert_eq!(v.find(NORM)?.len(), 2);
        Ok(())
    }))
    .unwrap_or_else(|_| Err("assertion failed (see panic above)".into()));

    step("delete");
    let d1 = v.delete(NORM, USER);
    let d2 = v.delete(NORM, "imported");
    let left = v.find(NORM);
    println!("         after delete: {left:?}");

    match (result, d1, d2, left) {
        (Ok(()), Ok(()), Ok(()), Ok(l)) if l.is_empty() => println!("OK: all steps passed, test items deleted"),
        (r, d1, d2, l) => {
            eprintln!("FAILED: steps={r:?} delete={d1:?}/{d2:?} remaining={l:?}");
            std::process::exit(1);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
