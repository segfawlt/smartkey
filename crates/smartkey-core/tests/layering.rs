//! Layering firewall tests ensuring kernel modules stay free of language-engine imports.

use std::fs;
use std::path::Path;

#[test]
fn kernel_pure_modules_have_no_langs_imports() {
    let kernel_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/kernel");
    let mut checked = 0usize;
    for entry in fs::read_dir(&kernel_dir).expect("failed to read src/kernel") {
        let entry = entry.expect("failed to read dir entry");
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy();
        let content = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read kernel/{name}: {e}"));
        assert!(
            !content.contains("crate::langs"),
            "kernel/{name} must not import crate::langs"
        );
        checked += 1;
    }
    assert!(
        checked >= 12,
        "expected >= 12 .rs files in src/kernel, checked {checked}"
    );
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
