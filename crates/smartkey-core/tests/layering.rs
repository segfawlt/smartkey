//! Layering firewall tests ensuring kernel modules stay free of language-engine imports.

use std::fs;
use std::path::{Path, PathBuf};

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("failed to read {}: {e}", dir.display())) {
        let entry = entry.expect("failed to read dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn kernel_pure_modules_have_no_langs_imports() {
    let kernel_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/kernel");
    let mut files = Vec::new();
    collect_rs_files(&kernel_dir, &mut files);
    for path in &files {
        let rel = path.strip_prefix(&kernel_dir).unwrap_or(path);
        let content = fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("failed to read kernel/{}: {e}", rel.display()));
        for forbidden in [
            "crate::langs",
            "crate::scorer",
            "crate::vi_telex",
            "lang-latin",
            "lang-vi",
            "bundled-en",
            "bundled-vi",
        ] {
            assert!(
                !content.contains(forbidden),
                "kernel/{} must not reference {forbidden}",
                rel.display()
            );
        }
    }
    assert!(
        files.len() >= 12,
        "expected >= 12 .rs files in src/kernel, checked {}",
        files.len()
    );
}

#[test]
fn src_has_no_command_new() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_dir, &mut files);
    for path in &files {
        let rel = path.strip_prefix(&src_dir).unwrap_or(path);
        let content = fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("failed to read src/{}: {e}", rel.display()));
        assert!(
            !content.contains("Command::new"),
            "src/{} must not spawn subprocesses via Command::new",
            rel.display()
        );
    }
}

#[test]
fn lib_rs_keeps_internal_modules_private() {
    let lib_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
    let content = fs::read_to_string(&lib_path).expect("failed to read src/lib.rs");
    for forbidden in ["pub mod kernel", "pub mod langs", "pub mod plugins"] {
        assert!(
            !content.contains(forbidden),
            "src/lib.rs must keep internal modules private (found {forbidden})"
        );
    }
}

#[test]
fn kernel_traits_has_no_language_literals() {
    let traits_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/kernel/traits.rs");
    let content = fs::read_to_string(&traits_path).expect("failed to read kernel/traits.rs");
    for forbidden in ["\"en\"", "\"vi\"", "\"lotus\""] {
        assert!(
            !content.contains(forbidden),
            "kernel/traits.rs must not contain language literal {forbidden}"
        );
    }
}

#[test]
fn language_modules_stay_isolated() {
    let langs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/langs");
    let latin_dir = langs_dir.join("latin");
    let vi_dir = langs_dir.join("vi");
    let mut latin_files = Vec::new();
    collect_rs_files(&latin_dir, &mut latin_files);
    for path in &latin_files {
        let content = fs::read_to_string(path).expect("read latin file");
        assert!(
            !content.contains("crate::vi_telex") && !content.contains("crate::langs::vi"),
            "{} must not depend on vi module",
            path.display()
        );
    }
    let mut vi_files = Vec::new();
    collect_rs_files(&vi_dir, &mut vi_files);
    for path in &vi_files {
        let content = fs::read_to_string(path).expect("read vi file");
        assert!(
            !content.contains("crate::scorer") && !content.contains("crate::langs::latin"),
            "{} must not depend on latin module",
            path.display()
        );
    }
}

#[test]
fn kernel_lexicon_and_engine_have_no_lang_hardcoding() {
    let lex_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/kernel/lexicon.rs");
    let lex = fs::read_to_string(&lex_path).expect("failed to read src/kernel/lexicon.rs");
    for forbidden in ["EnglishLexicon", "contains_any_english"] {
        assert!(
            !lex.contains(forbidden),
            "src/kernel/lexicon.rs must not contain {forbidden}"
        );
    }

    let engine_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/kernel/session/engine.rs");
    let engine =
        fs::read_to_string(&engine_path).expect("failed to read src/kernel/session/engine.rs");
    assert!(
        !engine.contains("lang == \"vi\""),
        "src/kernel/session/engine.rs must not hardcode lang == \"vi\""
    );
}
