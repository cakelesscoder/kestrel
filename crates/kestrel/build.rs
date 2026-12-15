//! Embeds the vendored PDF.js viewer (assets/pdfjs) into the binary: writes a table of
//! `(path, include_bytes!(…))` that src/pdf.rs serves at kestrel://pdf/…

use std::path::{Path, PathBuf};

fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, root, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push((rel.to_string_lossy().replace('\\', "/"), p.clone()));
        }
    }
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/pdfjs");
    println!("cargo:rerun-if-changed=assets/pdfjs");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    let mut src = String::from("/// PDF.js files: path under assets/pdfjs → contents.\npub static PDFJS_FILES: &[(&str, &[u8])] = &[\n");
    for (rel, abs) in &files {
        src += &format!("    ({:?}, include_bytes!({:?})),\n", rel, abs.to_string_lossy());
    }
    src += "];\n";
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("pdfjs_files.rs");
    std::fs::write(out, src).unwrap();
}
