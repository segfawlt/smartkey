use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use fst::MapBuilder;
use serde::Deserialize;
use toml_edit::DocumentMut;

use crate::fetch::{run_curl_to_path, validate_https_url};
use crate::lint::{lint_proper_nouns, PROPER_NOUN_MIN_CASE_GAP};
use smartkey_core::dict_fetch::{sha256_bytes, sha256_hex, sha256_reader_hex};
#[cfg(unix)]
use smartkey_core::event_log::unix_o_nofollow;
use smartkey_core::keyboard::ascii_letter_mask;
use smartkey_core::lexicon::{
    resolve_vi_syllable_index, serialize_skdict_v3, LanguageRules, PackHeader, PackLexicon,
    PackTier, ReplacementKind, SkdictV3Payload, SourceManifestEntry, WordMeta,
    FLAG_AMBIGUOUS_PROPER, FLAG_CASED_ONLY, FLAG_OFFENSIVE, FLAG_SHIELD,
};

#[derive(Debug, Clone, Deserialize)]
pub struct PackRecipe {
    pub pack: PackMeta,
    pub variants: BTreeMap<String, VariantSpec>,
    #[serde(default)]
    pub sources: BTreeMap<String, SourceSpec>,
    #[serde(default)]
    pub overlays: OverlaysSpec,
    #[serde(default)]
    pub build: BuildSpec,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PackMeta {
    pub code: String,
    #[serde(default)]
    pub name: String,
    pub version: String,
    pub format_version: u32,
    pub tier: String,
    #[serde(default)]
    pub maintainer: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub license: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct VariantSpec {
    pub freq_slot: u8,
    pub default: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SourceSpec {
    pub format: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub cache_file: Option<String>,
    #[serde(default)]
    pub decompress: Option<String>,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub variants: Vec<String>,
    #[serde(default)]
    pub capture_bigrams: bool,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct OverlaysSpec {
    pub shorthand: Vec<String>,
    pub slang: Vec<String>,
    pub proper_nouns: Vec<String>,
    pub dev_terms: Vec<String>,
    pub rules: Vec<String>,
    pub neural_model: Option<String>,
    pub gbdt_model: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct BuildSpec {
    pub bigram_top_n: usize,
    pub trigram_top_n: usize,
    pub vi_bigram_top_n: usize,
    pub smash_min_freq: u8,
    pub proper_noun_freq: u8,
    pub tech_freq: u8,
    pub syllable_dict: bool,
}

impl Default for BuildSpec {
    fn default() -> Self {
        Self {
            bigram_top_n: 90_000,
            trigram_top_n: 95_000,
            vi_bigram_top_n: 88_000,
            smash_min_freq: 105,
            proper_noun_freq: 160,
            tech_freq: 172,
            syllable_dict: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PackBuildOptions<'a> {
    pub sources_cache_dir: Option<&'a Path>,
    pub fetch: bool,
    pub allow_ambiguous: bool,
    pub strict_gpl_licenses: bool,
    pub skip_sources: &'a [&'a str],
}

#[derive(Debug, Clone)]
pub struct BuiltPack {
    pub header: PackHeader,
    pub bytes: Vec<u8>,
    pub warnings: Vec<String>,
    pub manifest: Vec<SourceManifestEntry>,
    pub word_count: usize,
    pub typo_count: usize,
    pub bigram_count: usize,
    pub trigram_count: usize,
    pub smash_count: usize,
    pub proper_noun_count: usize,
    pub shorthand_count: usize,
    pub slang_count: usize,
    pub syllable_count: usize,
    pub syllable_freq_count: usize,
    pub syllable_bigram_count: usize,
}

/// Parses `pack.toml` while preserving the TOML declaration order of `[variants.*]`.
pub fn parse_pack_recipe(toml_str: &str) -> Result<(PackRecipe, Vec<(String, VariantSpec)>), String> {
    let recipe: PackRecipe =
        toml_edit::de::from_str(toml_str).map_err(|e| format!("invalid pack.toml: {e}"))?;
    let doc: DocumentMut = toml_str
        .parse()
        .map_err(|e| format!("invalid pack.toml document: {e}"))?;

    let mut ordered_variants = Vec::new();
    if let Some(table) = doc.get("variants").and_then(|v| v.as_table()) {
        for (k, _) in table.iter() {
            if let Some(spec) = recipe.variants.get(k) {
                ordered_variants.push((k.to_string(), spec.clone()));
            }
        }
    }
    if ordered_variants.len() != recipe.variants.len() {
        for (k, spec) in &recipe.variants {
            if !ordered_variants.iter().any(|(ok, _)| ok == k) {
                ordered_variants.push((k.clone(), spec.clone()));
            }
        }
    }
    Ok((recipe, ordered_variants))
}

fn parse_semver(version: &str) -> Result<[u8; 3], String> {
    let parts: Vec<&str> = version.trim().split('.').collect();
    if parts.len() != 3 {
        return Err(format!(
            "invalid semver {version:?} (expected MAJOR.MINOR.PATCH)"
        ));
    }
    let major = parts[0]
        .parse::<u8>()
        .map_err(|e| format!("invalid major version in {version:?}: {e}"))?;
    let minor = parts[1]
        .parse::<u8>()
        .map_err(|e| format!("invalid minor version in {version:?}: {e}"))?;
    let patch = parts[2]
        .parse::<u8>()
        .map_err(|e| format!("invalid patch version in {version:?}: {e}"))?;
    Ok([major, minor, patch])
}

fn license_has_nc_or_nd(license: &str) -> bool {
    license
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| {
            tok.eq_ignore_ascii_case("NC")
                || tok.eq_ignore_ascii_case("ND")
                || tok.eq_ignore_ascii_case("NONCOMMERCIAL")
                || tok.eq_ignore_ascii_case("NODERIVS")
        })
}

const GPL3_COMPATIBLE_LICENSES: &[&str] = &[
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "CC0-1.0",
    "Unlicense",
    "CC-BY-4.0",
    "GPL-2.0-or-later",
    "GPL-3.0-or-later",
];

fn is_gpl3_compatible_spdx(license: &str) -> bool {
    if license_has_nc_or_nd(license) {
        return false;
    }
    license.split(" OR ").any(|branch| {
        let branch = branch.trim().trim_start_matches('(').trim_end_matches(')').trim();
        !branch.is_empty()
            && branch.split(" AND ").all(|atom| {
                let atom = atom.trim().trim_start_matches('(').trim_end_matches(')').trim();
                GPL3_COMPATIBLE_LICENSES.contains(&atom)
            })
    })
}

fn check_license_warnings(
    src_name: &str,
    license: &str,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let trimmed = license.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "source {src_name:?} is missing required `license` field in pack.toml"
        ));
    }
    if trimmed.eq_ignore_ascii_case("UNVERIFIED") {
        let msg = format!(
            "source {src_name:?} has license = \"UNVERIFIED\" — recorded in SOURCE_MANIFEST; review redistribution terms"
        );
        eprintln!("warning: {msg}");
        warnings.push(msg);
    } else if license_has_nc_or_nd(trimmed) {
        let msg = format!(
            "source {src_name:?} has restrictive NC/ND license {trimmed:?} — recorded in SOURCE_MANIFEST"
        );
        eprintln!("warning: {msg}");
        warnings.push(msg);
    }
    Ok(())
}

fn check_license_policy(
    src_name: &str,
    license: &str,
    strict_gpl_licenses: bool,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    check_license_warnings(src_name, license, warnings)?;
    if strict_gpl_licenses {
        let trimmed = license.trim();
        if !is_gpl3_compatible_spdx(trimmed) {
            return Err(format!(
                "source {src_name:?} has license {trimmed:?}, which is not in the GPL-3.0-or-later-compatible allowlist"
            ));
        }
    }
    Ok(())
}

fn validate_sha256_hex(src_name: &str, hex_str: &str) -> Result<String, String> {
    let clean = hex_str.trim().to_ascii_lowercase();
    if clean.len() != 64 || !clean.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!(
            "source {src_name:?} has invalid sha256 {hex_str:?} (expected 64 hex chars)"
        ));
    }
    Ok(clean)
}

fn resolve_cache_dir(pack_dir: &Path, opts: &PackBuildOptions<'_>) -> PathBuf {
    if let Some(dir) = opts.sources_cache_dir {
        return dir.to_path_buf();
    }
    if let Some(root) = pack_dir.parent().and_then(|p| p.parent()) {
        return root.join("data/sources");
    }
    PathBuf::from("data/sources")
}

fn validate_relative_subpath(rel: &str, label: &str) -> Result<(), String> {
    if rel.trim().is_empty() || rel.contains('\0') || rel.contains('\\') {
        return Err(format!("invalid {label} path {rel:?}"));
    }
    let path = Path::new(rel);
    let mut saw_normal = false;
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(_) => saw_normal = true,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(format!("path traversal rejected in {label}: {rel:?}"));
            }
        }
    }
    if !saw_normal {
        return Err(format!("invalid {label} path {rel:?}"));
    }
    Ok(())
}

fn validate_single_component(seg: &str, label: &str) -> Result<(), String> {
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.contains('/')
        || seg.contains('\\')
        || seg.contains('\0')
    {
        return Err(format!("invalid {label} component {seg:?}"));
    }
    let mut comps = Path::new(seg).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(()),
        _ => Err(format!("invalid {label} component {seg:?}")),
    }
}

fn resolve_source_path(
    pack_dir: &Path,
    cache_dir: &Path,
    lang: &str,
    src_name: &str,
    spec: &SourceSpec,
) -> Result<(PathBuf, bool), String> {
    validate_single_component(lang, "lang")?;
    if let Some(rel) = spec.path.as_deref().filter(|s| !s.trim().is_empty()) {
        validate_relative_subpath(rel, &format!("source {src_name:?} path"))?;
        return Ok((pack_dir.join(rel), true));
    }
    if let Some(rel) = spec.cache_file.as_deref().filter(|s| !s.trim().is_empty()) {
        validate_relative_subpath(rel, &format!("source {src_name:?} cache_file"))?;
        return Ok((cache_dir.join(rel), false));
    }
    if let Some(url) = spec.url.as_deref().filter(|s| !s.trim().is_empty()) {
        let clean_url = url.split(['?', '#']).next().unwrap_or(url);
        let base = clean_url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(src_name);
        let decompressed_name = if spec.decompress.as_deref() == Some("gzip") {
            base.strip_suffix(".gz").unwrap_or(base).to_string()
        } else if let Some(suffix) = spec
            .decompress
            .as_deref()
            .and_then(|d| d.strip_prefix("tar_gz:"))
        {
            let stem = base
                .strip_suffix(".tar.gz")
                .or_else(|| base.strip_suffix(".tgz"))
                .unwrap_or(base);
            format!("{stem}{suffix}")
        } else {
            base.to_string()
        };
        validate_relative_subpath(&decompressed_name, &format!("source {src_name:?} output"))?;
        return Ok((cache_dir.join(lang).join(decompressed_name), false));
    }
    Err(format!(
        "source {src_name:?} must specify `path`, `cache_file`, or `url`"
    ))
}

fn parse_tar_octal_or_base256(field: &[u8]) -> Result<u64, String> {
    if field.first().is_some_and(|&b| (b & 0x80) != 0) {
        let mut val = (field[0] & 0x7F) as u64;
        for &b in &field[1..] {
            val = (val << 8) | (b as u64);
        }
        return Ok(val);
    }
    let s = std::str::from_utf8(field)
        .map_err(|_| "non-UTF-8 tar size field".to_string())?
        .trim_matches(|c: char| c == '\0' || c == ' ');
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|e| format!("invalid tar octal size {s:?}: {e}"))
}

const MAX_EXTRACTED_SOURCE_BYTES: u64 = 512 * 1024 * 1024;
static STAGE_NONCE: AtomicU64 = AtomicU64::new(1);

struct StagedFileGuard {
    path: Option<PathBuf>,
}

impl StagedFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("staged path already disarmed")
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagedFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "refusing to overwrite or read symlink path {}",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to stat {}: {e}", path.display())),
    }
}

fn create_exclusive_staging_file(
    dest_file_path: &Path,
) -> Result<(fs::File, StagedFileGuard), String> {
    let parent = dest_file_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create staging dir {}: {e}", parent.display()))?;
    let base_name = dest_file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("packgen");
    let pid = std::process::id();

    for _ in 0..64 {
        let nonce = STAGE_NONCE.fetch_add(1, Ordering::Relaxed);
        let stage_path = parent.join(format!(".{base_name}.stage.{pid}.{nonce}"));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(unix_o_nofollow());
        }
        match opts.open(&stage_path) {
            Ok(file) => return Ok((file, StagedFileGuard::new(stage_path))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "failed to create staging file {}: {e}",
                    stage_path.display()
                ));
            }
        }
    }
    Err(format!(
        "failed to allocate unique staging file for {}",
        dest_file_path.display()
    ))
}

fn open_regular_file_nofollow(path: &Path) -> Result<fs::File, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "refusing to read non-regular or symlink path {}",
            path.display()
        ));
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(unix_o_nofollow());
    }
    opts.open(path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))
}

fn sha256_file_hex(path: &Path, max_bytes: u64) -> Result<String, String> {
    let file = open_regular_file_nofollow(path)?;
    let len = file
        .metadata()
        .map_err(|e| format!("failed to inspect {}: {e}", path.display()))?
        .len();
    if len > max_bytes {
        return Err(format!(
            "file {} exceeds max allowed size ({len} > {max_bytes} bytes)",
            path.display()
        ));
    }
    sha256_reader_hex(file.take(max_bytes.saturating_add(1)))
        .map_err(|e| format!("failed to hash {}: {e}", path.display()))
}

fn extract_tar_gz_member(
    tar_gz_path: &Path,
    suffix: &str,
    dest_file_path: &Path,
    src_name: &str,
) -> Result<(), String> {
    extract_tar_gz_member_with_limit(
        tar_gz_path,
        suffix,
        dest_file_path,
        src_name,
        MAX_EXTRACTED_SOURCE_BYTES,
    )
}

#[doc(hidden)]
pub fn extract_tar_gz_member_with_limit(
    tar_gz_path: &Path,
    suffix: &str,
    dest_file_path: &Path,
    src_name: &str,
    max_bytes: u64,
) -> Result<(), String> {
    if suffix.is_empty() {
        return Err(format!("source {src_name:?} has empty tar_gz:<suffix>"));
    }
    ensure_not_symlink(dest_file_path)?;

    let mut child = Command::new("gzip")
        .args([
            "-dc",
            "--",
            tar_gz_path.to_str().ok_or("non-UTF-8 tar.gz path")?,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn gzip for {src_name:?}: {e}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("missing gzip stdout for {src_name:?}"))?;

    let mut hdr = [0u8; 512];
    let mut found = false;
    let mut extract_err: Option<String> = None;

    loop {
        match stdout.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => {
                extract_err = Some(format!("failed reading tar header for {src_name:?}: {e}"));
                break;
            }
        }
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = hdr[0..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = String::from_utf8_lossy(&hdr[0..name_end]);
        let prefix_end = hdr[345..500].iter().position(|&b| b == 0).unwrap_or(155);
        let prefix = String::from_utf8_lossy(&hdr[345..345 + prefix_end]);
        let full_path = if prefix.is_empty() {
            name.into_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let typeflag = hdr[156];
        let size = match parse_tar_octal_or_base256(&hdr[124..136]) {
            Ok(s) => s,
            Err(e) => {
                extract_err = Some(format!("corrupt tar entry in {src_name:?}: {e}"));
                break;
            }
        };
        let is_regular = typeflag == b'0' || typeflag == 0;
        if is_regular && full_path.ends_with(suffix) {
            if size > max_bytes {
                extract_err = Some(format!(
                    "tar member {full_path:?} in {src_name:?} exceeds max extracted bytes ({size} > {max_bytes})"
                ));
                break;
            }
            let (mut out, mut guard) = match create_exclusive_staging_file(dest_file_path) {
                Ok(pair) => pair,
                Err(e) => {
                    extract_err = Some(e);
                    break;
                }
            };
            let mut limited = (&mut stdout).take(size);
            match std::io::copy(&mut limited, &mut out) {
                Ok(n) if n == size => {
                    if let Err(e) = out.sync_all() {
                        extract_err = Some(format!(
                            "failed syncing staged file {}: {e}",
                            guard.path().display()
                        ));
                    } else if let Err(e) = ensure_not_symlink(dest_file_path) {
                        extract_err = Some(e);
                    } else if let Err(e) = fs::rename(guard.path(), dest_file_path) {
                        extract_err = Some(format!(
                            "failed committing extracted {}: {e}",
                            dest_file_path.display()
                        ));
                    } else {
                        guard.disarm();
                        found = true;
                    }
                }
                Ok(n) => {
                    extract_err = Some(format!(
                        "truncated tar member {full_path:?} in {src_name:?}: expected {size} bytes, got {n}"
                    ));
                }
                Err(e) => {
                    extract_err = Some(format!(
                        "failed extracting {full_path:?} for {src_name:?}: {e}"
                    ));
                }
            }
            break;
        }
        let padded = match size.div_ceil(512).checked_mul(512) {
            Some(p) => p,
            None => {
                extract_err = Some(format!(
                    "tar member size overflow in {src_name:?}: {size}"
                ));
                break;
            }
        };
        if padded > 0 {
            let mut skipper = (&mut stdout).take(padded);
            if let Err(e) = std::io::copy(&mut skipper, &mut std::io::sink()) {
                extract_err = Some(format!("failed skipping tar member in {src_name:?}: {e}"));
                break;
            }
        }
    }

    drop(stdout);
    if found {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(());
    }
    if let Some(err) = extract_err {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err);
    }
    let output = child.wait_with_output();
    if let Ok(out) = output {
        if !out.status.success() {
            return Err(format!(
                "gzip -dc failed for {src_name:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    Err(format!(
        "tar_gz member ending with {suffix:?} not found in {src_name:?}"
    ))
}

#[doc(hidden)]
pub fn extract_gzip_with_limit(
    gz_path: &Path,
    dest_file_path: &Path,
    src_name: &str,
    max_bytes: u64,
) -> Result<(), String> {
    ensure_not_symlink(dest_file_path)?;
    let gz_str = gz_path.to_str().ok_or("non-UTF-8 gz path")?;

    let mut child = Command::new("gzip")
        .args(["-dc", "--", gz_str])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn gzip for {src_name:?}: {e}"))?;

    let mut stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("missing gzip stdout for {src_name:?}"));
        }
    };

    let (mut out, mut guard) = match create_exclusive_staging_file(dest_file_path) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };

    let mut limited = (&mut stdout).take(max_bytes.saturating_add(1));
    let copied = match std::io::copy(&mut limited, &mut out) {
        Ok(n) => n,
        Err(e) => {
            drop(stdout);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("failed decompressing {src_name:?}: {e}"));
        }
    };
    drop(stdout);

    if copied > max_bytes {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
            "decompressed source {src_name:?} exceeds max extracted bytes ({copied} > {max_bytes})"
        ));
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for gzip for {src_name:?}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "gzip -dc failed for {src_name:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    out.sync_all()
        .map_err(|e| format!("failed syncing staged file {}: {e}", guard.path().display()))?;
    ensure_not_symlink(dest_file_path)?;
    fs::rename(guard.path(), dest_file_path)
        .map_err(|e| format!("failed committing {}: {e}", dest_file_path.display()))?;
    guard.disarm();
    Ok(())
}


fn fetch_source_if_needed(
    src_name: &str,
    spec: &SourceSpec,
    dest_path: &Path,
    expected_sha: &str,
) -> Result<(), String> {
    if dest_path.is_file() {
        if let Ok(actual) = sha256_file_hex(dest_path, MAX_EXTRACTED_SOURCE_BYTES) {
            if actual == expected_sha {
                return Ok(());
            }
        }
    }

    let url = spec.url.as_deref().filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        format!("cannot fetch source {src_name:?}: missing `url` in pack.toml")
    })?;
    let url = validate_https_url(url)?;
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create cache dir {}: {e}", parent.display()))?;
    }

    let decompress = spec.decompress.as_deref().unwrap_or("none");
    let pid = std::process::id();
    let nonce = STAGE_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp_dest = dest_path.with_file_name(format!(
        ".{}.tmp.{pid}.{nonce}",
        dest_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(src_name)
    ));

    match decompress {
        "none" => {
            println!("Fetching {src_name} from {url}...");
            if let Err(e) = run_curl_to_path(url, &tmp_dest, "180") {
                let _ = fs::remove_file(&tmp_dest);
                return Err(format!("curl failed for {src_name:?}: {e}"));
            }
        }
        "gzip" => {
            let gz_path = dest_path.with_extension(format!(
                "{}gz",
                dest_path
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|e| format!("{e}."))
                    .unwrap_or_default()
            ));
            let tmp_gz = gz_path.with_file_name(format!(
                ".{}.tmp.{pid}.{nonce}",
                gz_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("download.gz")
            ));
            println!("Fetching {src_name} (gzip) from {url}...");
            if let Err(e) = run_curl_to_path(url, &tmp_gz, "180") {
                let _ = fs::remove_file(&tmp_gz);
                return Err(format!("curl failed for {src_name:?}: {e}"));
            }
            if let Err(e) = ensure_not_symlink(&gz_path) {
                let _ = fs::remove_file(&tmp_gz);
                return Err(e);
            }
            fs::rename(&tmp_gz, &gz_path)
                .map_err(|e| format!("failed to save {}: {e}", gz_path.display()))?;

            extract_gzip_with_limit(&gz_path, &tmp_dest, src_name, MAX_EXTRACTED_SOURCE_BYTES)?;
        }
        tar_mode if tar_mode.starts_with("tar_gz:") => {
            let suffix = &tar_mode["tar_gz:".len()..];
            let tmp_tar_gz = dest_path.with_file_name(format!(
                ".{}.tmp.{pid}.{nonce}.tar.gz",
                dest_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(src_name)
            ));
            println!("Fetching {src_name} (tar.gz:{suffix}) from {url}...");
            if let Err(e) = run_curl_to_path(url, &tmp_tar_gz, "180") {
                let _ = fs::remove_file(&tmp_tar_gz);
                return Err(format!("curl failed for {src_name:?}: {e}"));
            }
            let res = extract_tar_gz_member(&tmp_tar_gz, suffix, &tmp_dest, src_name);
            let _ = fs::remove_file(&tmp_tar_gz);
            res?;
        }
        other => {
            return Err(format!(
                "source {src_name:?} has unsupported decompress mode {other:?}"
            ));
        }
    }

    let actual_hex = match sha256_file_hex(&tmp_dest, MAX_EXTRACTED_SOURCE_BYTES) {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_file(&tmp_dest);
            return Err(format!(
                "failed to verify extracted {}: {e}",
                tmp_dest.display()
            ));
        }
    };
    if actual_hex != expected_sha {
        let _ = fs::remove_file(&tmp_dest);
        return Err(format!(
            "SHA-256 mismatch for fetched source {src_name:?}: expected {expected_sha}, got {actual_hex}"
        ));
    }

    if let Err(e) = ensure_not_symlink(dest_path) {
        let _ = fs::remove_file(&tmp_dest);
        return Err(e);
    }
    fs::rename(&tmp_dest, dest_path)
        .map_err(|e| format!("failed to commit {}: {e}", dest_path.display()))?;
    Ok(())
}

#[derive(Default, Clone, Copy)]
struct RawWord {
    freq0: u8,
    freq1: u8,
    lower_freq: u8,
    upper_freq: u8,
    variant_mask: u8,
    flags: u8,
}

fn add_word_for_targets(
    entry: &mut RawWord,
    freq: u8,
    target_variants: &[(usize, u8)],
) {
    for &(v_idx, slot) in target_variants {
        entry.variant_mask |= 1u8 << v_idx;
        if slot == 0 {
            entry.freq0 = entry.freq0.max(freq);
        } else if slot == 1 {
            entry.freq1 = entry.freq1.max(freq);
        }
    }
}

fn add_word_all_slots(
    entry: &mut RawWord,
    freq: u8,
    all_variants_mask: u8,
    has_slot0: bool,
    has_slot1: bool,
) {
    entry.variant_mask |= all_variants_mask;
    if has_slot0 {
        entry.freq0 = entry.freq0.max(freq);
    }
    if has_slot1 {
        entry.freq1 = entry.freq1.max(freq);
    }
}

fn parse_aosp_combined(
    content: &str,
    target_variants: &[(usize, u8)],
    capture_bigrams: bool,
    words: &mut BTreeMap<String, RawWord>,
    aosp_bigrams: &mut Vec<(String, String, u8)>,
) {
    let mut current_word: Option<String> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("word=") {
            current_word = None;
            let mut raw_w = "";
            let mut freq: u8 = 0;
            let mut not_a_word = false;
            let mut offensive = false;
            let mut is_abbrev = false;

            for part in rest.split(',') {
                if raw_w.is_empty() && !part.contains('=') {
                    raw_w = part;
                } else if let Some(val) = part.strip_prefix("f=") {
                    freq = val.parse::<u8>().unwrap_or(0);
                } else if part == "not_a_word=true" {
                    not_a_word = true;
                } else if part == "possibly_offensive=true" {
                    offensive = true;
                } else if let Some(fl) = part.strip_prefix("flags=") {
                    if fl.contains("abbreviation") {
                        is_abbrev = true;
                    }
                }
            }

            if raw_w.is_empty() || not_a_word {
                continue;
            }

            let alpha: Vec<char> = raw_w.chars().filter(|c| c.is_alphabetic()).collect();
            if alpha.is_empty() {
                continue;
            }
            if (is_abbrev || alpha.len() >= 2) && alpha.iter().all(|c| c.is_uppercase()) {
                continue;
            }
            if !raw_w
                .chars()
                .all(|c| c.is_alphabetic() || c == '\'' || c == '-')
            {
                continue;
            }
            if raw_w.contains('-') {
                continue;
            }

            let lower = raw_w.to_lowercase();
            let has_any_upper = raw_w.chars().any(char::is_uppercase);
            let entry = words.entry(lower.clone()).or_default();
            if offensive || freq == 0 {
                entry.flags |= FLAG_OFFENSIVE;
            } else {
                add_word_for_targets(entry, freq, target_variants);
                if has_any_upper {
                    entry.upper_freq = entry.upper_freq.max(freq);
                } else {
                    entry.lower_freq = entry.lower_freq.max(freq);
                }
                if capture_bigrams {
                    current_word = Some(lower);
                }
            }
        } else if capture_bigrams {
            if let (Some(prev), Some(rest)) =
                (current_word.as_ref(), trimmed.strip_prefix("bigram="))
            {
                let mut target = "";
                let mut rank: u8 = 3;
                for part in rest.split(',') {
                    if target.is_empty() && !part.contains('=') {
                        target = part;
                    } else if let Some(fval) = part.strip_prefix("f=") {
                        rank = fval.parse::<u8>().unwrap_or(3);
                    }
                }
                if !target.is_empty() {
                    let score = match rank {
                        1 => 210,
                        2 => 185,
                        _ => 160,
                    };
                    aosp_bigrams.push((prev.clone(), target.to_lowercase(), score));
                }
            }
        }
    }
}

fn parse_wordlist(
    content: &str,
    target_variants: &[(usize, u8)],
    words: &mut BTreeMap<String, RawWord>,
) {
    for line in content.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let (raw_w, freq) = if let Some((w, f_str)) = s.split_once('\t') {
            let parsed_f = f_str.trim().parse::<u8>().unwrap_or(160);
            (w.trim(), parsed_f)
        } else if let Some((w, f_str)) = s.split_once(' ') {
            if let Ok(parsed_f) = f_str.trim().parse::<u8>() {
                (w.trim(), parsed_f)
            } else {
                (s, 160)
            }
        } else {
            (s, 160)
        };
        if raw_w.is_empty() || freq == 0 {
            continue;
        }
        let alpha: Vec<char> = raw_w.chars().filter(|c| c.is_alphabetic()).collect();
        if alpha.is_empty() {
            continue;
        }
        if alpha.len() >= 2 && alpha.iter().all(|c| c.is_uppercase()) {
            continue;
        }
        if !raw_w.chars().all(|c| c.is_alphabetic() || c == '\'') {
            continue;
        }
        let lower = raw_w.to_lowercase();
        let has_any_upper = raw_w.chars().any(char::is_uppercase);
        let entry = words.entry(lower).or_default();
        add_word_for_targets(entry, freq, target_variants);
        if has_any_upper {
            entry.upper_freq = entry.upper_freq.max(freq);
        } else {
            entry.lower_freq = entry.lower_freq.max(freq);
        }
    }
}

fn parse_fcitx_cm_dict(content: &str, syllables: &mut BTreeSet<String>) {
    for line in content.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        syllables.insert(s.to_string());
    }
}

/// Builds a deterministic `.skdict` v3 binary image from `dicts/<lang>/pack.toml`.
pub fn build_pack_from_dir(pack_dir: &Path, opts: &PackBuildOptions<'_>) -> Result<BuiltPack, String> {
    let pack_toml_path = pack_dir.join("pack.toml");
    let pack_toml_raw = fs::read_to_string(&pack_toml_path)
        .map_err(|e| format!("failed to read {}: {e}", pack_toml_path.display()))?;
    let (recipe, ordered_variants) = parse_pack_recipe(&pack_toml_raw)?;

    if recipe.pack.format_version != 3 {
        return Err(format!(
            "{}: unsupported format_version {} (expected 3)",
            pack_toml_path.display(),
            recipe.pack.format_version
        ));
    }
    if recipe.pack.code.is_empty()
        || recipe.pack.code.len() > 255
        || !recipe
            .pack
            .code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "{}: invalid [pack].code {:?}",
            pack_toml_path.display(),
            recipe.pack.code
        ));
    }
    if recipe.pack.license.trim().is_empty() {
        return Err(format!(
            "{}: missing required [pack].license",
            pack_toml_path.display()
        ));
    }
    let pack_version = parse_semver(&recipe.pack.version)?;
    let tier = match recipe.pack.tier.as_str() {
        "data" => PackTier::Data,
        "ime_bridge" => PackTier::ImeBridge,
        other => {
            return Err(format!(
                "{}: invalid [pack].tier {other:?} (expected \"data\" or \"ime_bridge\")",
                pack_toml_path.display()
            ))
        }
    };

    if !(1..=8).contains(&ordered_variants.len()) {
        return Err(format!(
            "{}: [variants] must declare 1..=8 variants, found {}",
            pack_toml_path.display(),
            ordered_variants.len()
        ));
    }

    let mut variant_names = Vec::with_capacity(ordered_variants.len());
    let mut variant_slots = Vec::with_capacity(ordered_variants.len());
    let mut default_idxs = Vec::new();
    let mut max_slot = 0u8;
    for (idx, (vname, vspec)) in ordered_variants.iter().enumerate() {
        if vname.is_empty() || vname.len() > 255 || !vname.is_ascii() {
            return Err(format!("invalid variant tag {vname:?}"));
        }
        if vspec.freq_slot > 1 {
            return Err(format!(
                "variant {vname:?} has freq_slot {} (supported: 0 or 1)",
                vspec.freq_slot
            ));
        }
        if vspec.default {
            default_idxs.push(idx as u8);
        }
        max_slot = max_slot.max(vspec.freq_slot);
        variant_names.push(vname.clone());
        variant_slots.push(vspec.freq_slot);
    }
    if default_idxs.len() > 1 {
        return Err(format!(
            "{}: multiple variants marked default = true",
            pack_toml_path.display()
        ));
    }
    let default_variant_idx = default_idxs.first().copied().unwrap_or(0);

    let freq_slot_count = (max_slot as usize) + 1;
    let mut freq_slots = vec![0u8; freq_slot_count];
    for (idx, &slot) in variant_slots.iter().enumerate() {
        freq_slots[slot as usize] |= 1u8 << idx;
    }
    let has_slot0 = !freq_slots.is_empty() && freq_slots[0] != 0;
    let has_slot1 = freq_slots.len() > 1 && freq_slots[1] != 0;
    let all_variants_mask: u8 = ((1u16 << variant_names.len()) - 1) as u8;

    let cache_dir = resolve_cache_dir(pack_dir, opts);
    let mut warnings = Vec::new();
    let mut manifest = Vec::new();

    let mut words: BTreeMap<String, RawWord> = BTreeMap::new();
    let mut aosp_bigrams: Vec<(String, String, u8)> = Vec::new();
    let mut aosp_wordlists: Vec<String> = Vec::new();
    let mut syllables: BTreeSet<String> = BTreeSet::new();
    let mut typos_csv_texts: Vec<String> = Vec::new();
    let mut variant_map_sources: Vec<(SourceSpec, String)> = Vec::new();
    let mut bigram_count_texts: Vec<String> = Vec::new();
    let mut leipzig_en_trigram_texts: Vec<String> = Vec::new();
    let mut trigram_count_texts: Vec<String> = Vec::new();
    let mut leipzig_vi_sentence_texts: Vec<String> = Vec::new();
    let mut vi_syllable_freq_texts: Vec<String> = Vec::new();
    let mut vi_compound_bigram_texts: Vec<String> = Vec::new();
    let mut vi_compound_attestation_texts: Vec<String> = Vec::new();

    let resolve_source_targets = |src_variants: &[String]| -> Result<Vec<(usize, u8)>, String> {
        if src_variants.is_empty() {
            return Ok(variant_slots.iter().copied().enumerate().collect());
        }
        let mut out = Vec::with_capacity(src_variants.len());
        for tag in src_variants {
            let idx = variant_names
                .iter()
                .position(|v| v == tag)
                .ok_or_else(|| format!("source references unknown variant {tag:?}"))?;
            out.push((idx, variant_slots[idx]));
        }
        Ok(out)
    };

    for (src_name, src_spec) in &recipe.sources {
        if opts
            .skip_sources
            .iter()
            .any(|s| *s == src_name || *s == src_spec.format)
        {
            let msg = format!(
                "skipping source {src_name:?} (format={:?}) via build option",
                src_spec.format
            );
            eprintln!("warning: {msg}");
            warnings.push(msg);
            continue;
        }

        check_license_policy(src_name, &src_spec.license, opts.strict_gpl_licenses, &mut warnings)?;
        let expected_sha = validate_sha256_hex(src_name, &src_spec.sha256)?;
        let (src_path, is_local_path) =
            resolve_source_path(pack_dir, &cache_dir, &recipe.pack.code, src_name, src_spec)?;

        if opts.fetch && !is_local_path {
            fetch_source_if_needed(src_name, src_spec, &src_path, &expected_sha)?;
        }

        let raw_bytes = match fs::read(&src_path) {
            Ok(bytes) => bytes,
            Err(e) if src_spec.optional && !opts.fetch && e.kind() == std::io::ErrorKind::NotFound => {
                let msg = format!(
                    "optional source {src_name:?} not cached at {} — skipping (run with --fetch to download)",
                    src_path.display()
                );
                eprintln!("warning: {msg}");
                warnings.push(msg);
                continue;
            }
            Err(e) => {
                return Err(format!(
                    "missing source {src_name:?} at {}: {e}{}",
                    src_path.display(),
                    if !is_local_path && !opts.fetch {
                        " (run with --fetch to download)"
                    } else {
                        ""
                    }
                ));
            }
        };
        let actual_digest = sha256_bytes(&raw_bytes);
        let actual_hex = sha256_hex(&raw_bytes);
        if actual_hex != expected_sha {
            return Err(format!(
                "SHA-256 mismatch for source {src_name:?} ({}): expected {expected_sha}, got {actual_hex}",
                src_path.display()
            ));
        }

        manifest.push(SourceManifestEntry {
            name: src_name.clone(),
            sha256: actual_digest,
            license: src_spec.license.trim().to_string(),
        });

        let text = String::from_utf8(raw_bytes).map_err(|e| {
            format!(
                "source {src_name:?} ({}) is not valid UTF-8: {e}",
                src_path.display()
            )
        })?;

        let target_variants = resolve_source_targets(&src_spec.variants)?;
        match src_spec.format.as_str() {
            "aosp_combined" => {
                parse_aosp_combined(
                    &text,
                    &target_variants,
                    src_spec.capture_bigrams,
                    &mut words,
                    &mut aosp_bigrams,
                );
                aosp_wordlists.push(text);
            }
            "wordlist" => {
                parse_wordlist(&text, &target_variants, &mut words);
            }
            "fcitx_cm_dict" => {
                parse_fcitx_cm_dict(&text, &mut syllables);
            }
            "typos_csv" => {
                typos_csv_texts.push(text);
            }
            "variant_map_json" => {
                variant_map_sources.push((src_spec.clone(), text));
            }
            "bigram_counts" => {
                bigram_count_texts.push(text);
            }
            "leipzig_en_sentences_trigrams" => {
                leipzig_en_trigram_texts.push(text);
            }
            "trigram_counts" => {
                trigram_count_texts.push(text);
            }
            "leipzig_vi_sentences" => {
                leipzig_vi_sentence_texts.push(text);
            }
            "vi_syllable_freqs" => {
                vi_syllable_freq_texts.push(text);
            }
            "vi_compound_bigrams" => {
                vi_compound_bigram_texts.push(text);
            }
            "vi_compound_attestation" => {
                vi_compound_attestation_texts.push(text);
            }
            other => {
                return Err(format!(
                    "source {src_name:?} has unsupported format {other:?}"
                ));
            }
        }
    }

    // Overlays: shorthand
    let mut shorthand_map: BTreeMap<String, String> = BTreeMap::new();
    for rel in &recipe.overlays.shorthand {
        let p = pack_dir.join(rel);
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("failed to read shorthand overlay {}: {e}", p.display()))?;
        for (line_no, line) in raw.lines().enumerate() {
            let trimmed_eol = line.trim_end_matches(['\r', '\n']);
            let trimmed = trimmed_eol.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((raw_trig, rest)) = trimmed_eol.split_once('\t') else {
                return Err(format!(
                    "{}:{}: malformed shorthand row (missing TAB delimiter)",
                    p.display(),
                    line_no + 1
                ));
            };
            // Allow optional `<TAB>#notes` 3rd column.
            let raw_exp = rest.split('\t').next().unwrap_or("");
            let trig = raw_trig.trim().to_lowercase();
            let exp = raw_exp.trim();
            if trig.is_empty() || exp.is_empty() || exp.starts_with('#') {
                return Err(format!(
                    "{}:{}: empty shorthand trigger or expansion",
                    p.display(),
                    line_no + 1
                ));
            }
            if let Some(prev_exp) = shorthand_map.insert(trig.clone(), exp.to_string()) {
                return Err(format!(
                    "{}:{}: duplicate shorthand trigger {:?} (previous={:?}, new={:?})",
                    p.display(),
                    line_no + 1,
                    trig,
                    prev_exp,
                    exp
                ));
            }
        }
    }
    let shorthand_pairs: Vec<(String, String)> = shorthand_map.into_iter().collect();
    if tier == PackTier::Data && !recipe.build.syllable_dict {
        for (trig, _) in &shorthand_pairs {
            let entry = words.entry(trig.clone()).or_default();
            entry.flags = (entry.flags & !FLAG_OFFENSIVE) | FLAG_SHIELD;
            entry.variant_mask |= all_variants_mask;
        }
    }

    // Overlays: slang
    let mut slang_words: BTreeSet<String> = BTreeSet::new();
    for rel in &recipe.overlays.slang {
        let p = pack_dir.join(rel);
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("failed to read slang overlay {}: {e}", p.display()))?;
        for line in raw.lines() {
            let w = line.trim();
            if w.is_empty() || w.starts_with('#') {
                continue;
            }
            let lower = w.to_lowercase();
            slang_words.insert(lower.clone());
            if tier == PackTier::Data && !recipe.build.syllable_dict {
                let entry = words.entry(lower).or_default();
                entry.flags = (entry.flags & !FLAG_OFFENSIVE) | FLAG_SHIELD;
                entry.variant_mask |= all_variants_mask;
            }
        }
    }

    // Overlays: dev_terms
    for rel in &recipe.overlays.dev_terms {
        let p = pack_dir.join(rel);
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("failed to read dev_terms overlay {}: {e}", p.display()))?;
        for line in raw.lines() {
            let w = line.trim();
            if w.is_empty() || w.starts_with('#') {
                continue;
            }
            let lower = w.to_lowercase();
            let entry = words.entry(lower).or_default();
            entry.flags = (entry.flags & !FLAG_OFFENSIVE) | FLAG_SHIELD;
            add_word_all_slots(
                entry,
                recipe.build.tech_freq,
                all_variants_mask,
                has_slot0,
                has_slot1,
            );
        }
    }

    // Overlays: proper_nouns + homograph lint
    let mut proper_raw_combined = String::new();
    for rel in &recipe.overlays.proper_nouns {
        let p = pack_dir.join(rel);
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("failed to read proper_nouns overlay {}: {e}", p.display()))?;
        proper_raw_combined.push_str(&raw);
        proper_raw_combined.push('\n');
    }

    let aosp_refs: Vec<&str> = aosp_wordlists.iter().map(String::as_str).collect();
    let lint = if !proper_raw_combined.is_empty() && !aosp_refs.is_empty() {
        lint_proper_nouns(&aosp_refs, &proper_raw_combined)
    } else {
        Default::default()
    };
    for w in &lint.warnings {
        let msg = format!("proper_nouns.tsv: {w}");
        warnings.push(msg);
    }

    let mut ambiguous_lowers: BTreeSet<String> = BTreeSet::new();
    if !lint.errors.is_empty() {
        if opts.allow_ambiguous {
            for err in &lint.errors {
                if let Some(after_quote) = err.strip_prefix('"') {
                    if let Some((lower, _)) = after_quote.split_once('"') {
                        ambiguous_lowers.insert(lower.to_string());
                    }
                }
                let msg = format!("proper_nouns.tsv (ambiguous flagged): {err}");
                eprintln!("warning: {msg}");
                warnings.push(msg);
            }
        } else {
            return Err(format!(
                "proper_nouns.tsv homograph lint failed (gap < {PROPER_NOUN_MIN_CASE_GAP}; pass --allow-ambiguous to mark FLAG_AMBIGUOUS_PROPER):\n  {}",
                lint.errors.join("\n  ")
            ));
        }
    }

    let mut proper_nouns: Vec<(String, String)> = Vec::new();
    let mut proper_noun_lowers: BTreeSet<String> = BTreeSet::new();
    for line in proper_raw_combined.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (lower, proper) = if let Some((l, p)) = line.split_once('\t') {
            (l.trim().to_lowercase(), p.trim().to_string())
        } else {
            (line.to_lowercase(), line.to_string())
        };
        if lower.is_empty() || proper.is_empty() || lower == proper {
            continue;
        }
        let entry = words.entry(lower.clone()).or_default();
        entry.flags &= !FLAG_OFFENSIVE;
        if ambiguous_lowers.contains(&lower) {
            entry.flags |= FLAG_AMBIGUOUS_PROPER;
        }
        add_word_all_slots(
            entry,
            recipe.build.proper_noun_freq,
            all_variants_mask,
            has_slot0,
            has_slot1,
        );
        proper_noun_lowers.insert(lower.clone());
        proper_nouns.push((lower, proper));
    }
    proper_nouns.sort_unstable();
    proper_nouns.dedup_by(|a, b| a.0 == b.0);

    // Overlays: rules.toml -> LanguageRules
    let mut language_rules: Option<LanguageRules> = None;
    for rel in &recipe.overlays.rules {
        let p = pack_dir.join(rel);
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("failed to read rules overlay {}: {e}", p.display()))?;
        let parsed: LanguageRules = toml_edit::de::from_str(&raw)
            .map_err(|e| format!("failed to parse {}: {e}", p.display()))?;
        match &mut language_rules {
            None => language_rules = Some(parsed),
            Some(existing) => {
                existing.capitalize_standalone_i |= parsed.capitalize_standalone_i;
                existing.function_words.extend(parsed.function_words);
                existing.clitics.suffixes.extend(parsed.clitics.suffixes);
                existing.clitics.prefixes.extend(parsed.clitics.prefixes);
                existing
                    .casing
                    .leading_apostrophes
                    .extend(parsed.casing.leading_apostrophes);
                existing
                    .casing
                    .abbreviations
                    .extend(parsed.casing.abbreviations);
                existing.casing.exclusions.extend(parsed.casing.exclusions);
                existing.bigram_boosts.extend(parsed.bigram_boosts);
                existing.replacements.extend(parsed.replacements);
            }
        }
    }

    // Variant rewrites (`variant_map_json`)
    let mut rewrites_by_target: BTreeMap<u8, Vec<(String, String)>> = BTreeMap::new();
    for (src_spec, json_text) in &variant_map_sources {
        let targets = resolve_source_targets(&src_spec.variants)?;
        if targets.len() != 2 {
            return Err(format!(
                "variant_map_json requires exactly 2 variants, found {}",
                targets.len()
            ));
        }
        let (to_idx, to_slot) = targets[0];
        let (from_idx, from_slot) = targets[1];

        let raw_map: BTreeMap<String, String> = serde_json::from_str(json_text)
            .map_err(|e| format!("invalid variant_map_json: {e}"))?;
        let mut forward = Vec::new();
        let mut reverse_scored: Vec<(String, String, u8, u8)> = Vec::new();
        for (from_raw, to_raw) in raw_map {
            let from_w = from_raw.to_lowercase();
            let to_w = to_raw.to_lowercase();
            if from_w == to_w
                || (from_w == "tranquilly" && to_w == "tranquility")
                || from_w.contains(' ')
                || to_w.contains(' ')
                || from_w.contains('-')
                || to_w.contains('-')
            {
                continue;
            }
            let slot_freq = |w: &str, slot: u8| -> u8 {
                words
                    .get(w)
                    .map(|m| if slot == 0 { m.freq0 } else { m.freq1 })
                    .unwrap_or(0)
            };
            let to_f = slot_freq(&to_w, to_slot);
            let from_f = slot_freq(&from_w, from_slot);
            let orig_from_f = from_f;
            let orig_from_any_f = words
                .get(&from_w)
                .map(|m| m.freq0.max(m.freq1))
                .unwrap_or(0);
            let shared_f = to_f.max(from_f).max(120);
            {
                let e = words.entry(from_w.clone()).or_default();
                add_word_for_targets(e, shared_f, &[(from_idx, from_slot)]);
            }
            {
                let e = words.entry(to_w.clone()).or_default();
                add_word_for_targets(e, shared_f, &[(to_idx, to_slot)]);
            }
            reverse_scored.push((to_w.clone(), from_w.clone(), orig_from_f, orig_from_any_f));
            forward.push((from_w, to_w));
        }
        forward.sort_unstable();
        forward.dedup_by(|a, b| a.0 == b.0);
        reverse_scored.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| std::cmp::Reverse(a.2).cmp(&std::cmp::Reverse(b.2)))
                .then_with(|| std::cmp::Reverse(a.3).cmp(&std::cmp::Reverse(b.3)))
                .then_with(|| a.1.cmp(&b.1))
        });
        reverse_scored.dedup_by(|a, b| a.0 == b.0);
        let reverse: Vec<(String, String)> = reverse_scored
            .into_iter()
            .map(|(from_w, to_w, _, _)| (from_w, to_w))
            .collect();

        if !forward.is_empty() {
            let entry = rewrites_by_target.entry(to_idx as u8).or_default();
            entry.extend(forward);
            entry.sort_unstable();
            entry.dedup_by(|a, b| a.0 == b.0);
        }
        if !reverse.is_empty() {
            let entry = rewrites_by_target.entry(from_idx as u8).or_default();
            entry.extend(reverse);
            entry.sort_unstable();
            entry.dedup_by(|a, b| a.0 == b.0);
        }
    }
    let variant_rewrites: Vec<(u8, Vec<(String, String)>)> =
        rewrites_by_target.into_iter().collect();

    // Assign `word_id` (`1..=65535`) to top 65,535 non-offensive words by max freq
    let mut freq_rank: Vec<(&String, u8)> = words
        .iter()
        .filter(|(_, m)| (m.flags & FLAG_OFFENSIVE) == 0 && m.freq0.max(m.freq1) > 0)
        .map(|(w, m)| (w, m.freq0.max(m.freq1)))
        .collect();
    freq_rank.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    let mut word_ids: HashMap<String, u16> = HashMap::with_capacity(freq_rank.len().min(65_535));
    for (idx, (w, _)) in freq_rank.into_iter().take(65_535).enumerate() {
        word_ids.insert(w.clone(), (idx + 1) as u16);
    }

    // Build `WORDS_FST` & `SMASH_INDEX`
    let word_count = words.len();
    let mut words_fst_bytes = Vec::new();
    let mut smash_entries: Vec<(u32, u8, u8, String)> = Vec::new();
    if !words.is_empty() {
        let mut words_builder = MapBuilder::memory();
        for (w, m) in &words {
            let wid = word_ids.get(w).copied().unwrap_or(0);
            let is_tech = (m.flags & FLAG_SHIELD) != 0;
            let is_offensive = (m.flags & FLAG_OFFENSIVE) != 0;
            let in_proper_nouns_tsv = proper_noun_lowers.contains(w);
            let mut flags = m.flags;
            if m.upper_freq > 0
                && m.lower_freq < 30
                && !is_tech
                && !in_proper_nouns_tsv
                && !is_offensive
            {
                flags |= FLAG_CASED_ONLY;
            }
            let meta = WordMeta {
                freq0: m.freq0,
                freq1: m.freq1,
                variant_mask: m.variant_mask,
                flags,
                word_id: wid,
            };
            words_builder
                .insert(w.as_bytes(), meta.pack())
                .map_err(|e| format!("failed to insert word {w:?} into FST: {e}"))?;

            let max_f = m.freq0.max(m.freq1);
            if (m.flags & FLAG_OFFENSIVE) == 0
                && w.is_ascii()
                && !w.contains('\'')
                && (7..=16).contains(&w.len())
                && max_f >= recipe.build.smash_min_freq
            {
                smash_entries.push((ascii_letter_mask(w), w.len() as u8, max_f, w.clone()));
            }
        }
        words_fst_bytes = words_builder
            .into_inner()
            .map_err(|e| format!("failed to finalize words FST: {e}"))?;
    }

    // Build `KNOWN_TYPOS`
    let mut typos_map: BTreeMap<String, String> = BTreeMap::new();
    for csv_text in &typos_csv_texts {
        for line in csv_text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split(',');
            let Some(raw_typo) = parts.next() else {
                continue;
            };
            let typo = raw_typo.trim().to_lowercase();
            if typo.chars().count() < 3 || !typo.chars().all(|c| c.is_alphabetic()) {
                continue;
            }
            if let Some(existing) = words.get(&typo) {
                if (existing.variant_mask & all_variants_mask) != 0
                    || (existing.flags & (FLAG_SHIELD | FLAG_OFFENSIVE)) != 0
                {
                    continue;
                }
            }
            let targets: Vec<&str> = parts
                .map(str::trim)
                .filter(|t| !t.is_empty() && !t.contains(' '))
                .collect();
            if targets.is_empty() {
                continue;
            }
            typos_map.insert(typo, targets.join("\n"));
        }
    }
    if let Some(rules) = &language_rules {
        for r in rules
            .replacements
            .iter()
            .filter(|r| r.kind == ReplacementKind::TypoOverride)
        {
            typos_map.insert(r.typed.clone(), r.fix.clone());
        }
    }

    let typo_count = typos_map.len();
    let mut typos_fst_bytes = Vec::new();
    let mut typo_pool: Vec<u8> = Vec::new();
    if !typos_map.is_empty() {
        let mut typos_builder = MapBuilder::memory();
        for (typo, joined_targets) in &typos_map {
            let offset = typo_pool.len() as u64;
            let len = joined_targets.len() as u64;
            typo_pool.extend_from_slice(joined_targets.as_bytes());
            let packed = offset | (len << 32);
            typos_builder
                .insert(typo.as_bytes(), packed)
                .map_err(|e| format!("failed to insert typo {typo:?} into FST: {e}"))?;
        }
        typos_fst_bytes = typos_builder
            .into_inner()
            .map_err(|e| format!("failed to finalize typos FST: {e}"))?;
    }

    // Build `BIGRAMS`
    let mut bigram_map: BTreeMap<u32, u8> = BTreeMap::new();
    for (p, n, sc) in aosp_bigrams {
        if let (Some(&pid), Some(&nid)) = (word_ids.get(&p), word_ids.get(&n)) {
            let key = ((pid as u32) << 16) | (nid as u32);
            let e = bigram_map.entry(key).or_insert(0);
            *e = (*e).max(sc);
        }
    }
    if !bigram_count_texts.is_empty() && !word_ids.is_empty() {
        let mut raw_counts: HashMap<u32, u64> = HashMap::new();
        for counts_text in &bigram_count_texts {
            for line in counts_text.lines() {
                let mut parts = line.split_whitespace();
                let (Some(w1), Some(w2), Some(count_str), None) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let Ok(cnt) = count_str.parse::<u64>() else {
                    continue;
                };
                let l1 = w1.to_lowercase();
                let l2 = w2.to_lowercase();
                if let (Some(&pid), Some(&nid)) = (word_ids.get(&l1), word_ids.get(&l2)) {
                    let key = ((pid as u32) << 16) | (nid as u32);
                    *raw_counts.entry(key).or_insert(0) += cnt;
                }
            }
        }
        let mut ranked_bg: Vec<(u32, u64)> = raw_counts.into_iter().collect();
        ranked_bg.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let ln_max = ranked_bg
            .first()
            .map(|&(_, cnt)| (cnt.max(1) as f64).ln())
            .unwrap_or(20.5);
        let ln_base = (ln_max - 10.0).max(10.5);
        for (key, cnt) in ranked_bg.into_iter().take(recipe.build.bigram_top_n) {
            let ln_val = (cnt.max(1) as f64).ln();
            let norm = ((ln_val - ln_base) / 10.0).clamp(0.0, 1.0);
            let q = (80.0 + norm * 175.0).round() as u8;
            let e = bigram_map.entry(key).or_insert(0);
            *e = (*e).max(q);
        }
    }
    if let Some(rules) = &language_rules {
        for b in &rules.bigram_boosts {
            if let (Some(&pid), Some(&nid)) = (word_ids.get(&b.prev), word_ids.get(&b.next)) {
                let key = ((pid as u32) << 16) | (nid as u32);
                bigram_map.insert(key, b.score);
            }
        }
    }

    // Build `TRIGRAMS` (`word_id` in `1..=16_383`)
    let trigrams: Vec<[u8; 6]> = build_trigrams_section(
        &word_ids,
        &leipzig_en_trigram_texts,
        &trigram_count_texts,
        recipe.build.trigram_top_n,
    );

    let syllable_dict: Vec<String> = if recipe.build.syllable_dict {
        syllables.into_iter().collect()
    } else {
        Vec::new()
    };
    let (syllable_freqs, syllable_bigrams) = build_vi_syllable_sections(
        &syllable_dict,
        &leipzig_vi_sentence_texts,
        &vi_syllable_freq_texts,
        &vi_compound_bigram_texts,
        &vi_compound_attestation_texts,
        recipe.build.vi_bigram_top_n,
    );
    let slang_set: Vec<String> = if recipe.build.syllable_dict || tier == PackTier::ImeBridge {
        slang_words.into_iter().collect()
    } else {
        Vec::new()
    };

    let header = PackHeader {
        lang: recipe.pack.code,
        pack_version,
        tier,
        variants: variant_names,
        freq_slots,
        default_variant_idx,
        feature_flags: 0,
    };

    let neural_model_bytes: Vec<u8> = if let Some(rel) = recipe.overlays.neural_model.as_deref() {
        let p = pack_dir.join(rel);
        let bytes = fs::read(&p)
            .map_err(|e| format!("failed to read neural_model overlay {}: {e}", p.display()))?;
        smartkey_core::neural_ctx::NeuralContextModel::from_bytes(&bytes)
            .map_err(|e| format!("invalid neural_model overlay {}: {e}", p.display()))?;
        bytes
    } else {
        Vec::new()
    };

    let gbdt_model_bytes: Vec<u8> = if let Some(rel) = recipe.overlays.gbdt_model.as_deref() {
        let p = pack_dir.join(rel);
        let bytes = fs::read(&p)
            .map_err(|e| format!("failed to read gbdt_model overlay {}: {e}", p.display()))?;
        smartkey_core::reranker::MonotonicGbdt::from_bytes(&bytes)
            .map_err(|e| format!("invalid gbdt_model overlay {}: {e}", p.display()))?;
        bytes
    } else {
        Vec::new()
    };

    let bytes = serialize_skdict_v3(&SkdictV3Payload {
        header: &header,
        words_fst: &words_fst_bytes,
        typos_fst: &typos_fst_bytes,
        typo_pool: &typo_pool,
        variant_rewrites: &variant_rewrites,
        bigrams: &bigram_map,
        trigrams: &trigrams,
        smash_entries: &smash_entries,
        proper_nouns: &proper_nouns,
        shorthand: &shorthand_pairs,
        slang_set: &slang_set,
        rules: language_rules.as_ref(),
        syllable_dict: &syllable_dict,
        syllable_freqs: &syllable_freqs,
        syllable_bigrams: &syllable_bigrams,
        gbdt_model: &gbdt_model_bytes,
        neural_model: &neural_model_bytes,
        source_manifest: &manifest,
    });

    // Self-verify deterministic binary roundtrip before returning.
    let verified = PackLexicon::from_owned_bytes(bytes.clone())
        .map_err(|e| format!("built pack failed roundtrip verification: {e}"))?;
    if verified.header() != &header {
        return Err("built pack header mismatch on roundtrip verification".to_string());
    }

    Ok(BuiltPack {
        header,
        bytes,
        warnings,
        manifest,
        word_count,
        typo_count,
        bigram_count: bigram_map.len(),
        trigram_count: trigrams.len(),
        smash_count: smash_entries.len(),
        proper_noun_count: proper_nouns.len(),
        shorthand_count: shorthand_pairs.len(),
        slang_count: slang_set.len(),
        syllable_count: syllable_dict.len(),
        syllable_freq_count: syllable_freqs.len(),
        syllable_bigram_count: syllable_bigrams.len(),
    })
}

const MAX_TRIGRAM_WORD_ID: u16 = 16_383;

#[inline]
fn pack_trigram_key(id0: u16, id1: u16, id2: u16) -> u64 {
    ((id0 as u64) << 28) | ((id1 as u64) << 14) | (id2 as u64)
}

#[inline]
fn pack_trigram_record(id0: u16, id1: u16, id2: u16, pmi_q: u8) -> [u8; 6] {
    let packed: u64 = ((id0 as u64) << 34)
        | ((id1 as u64) << 20)
        | ((id2 as u64) << 6)
        | ((pmi_q.min(63)) as u64);
    packed.to_le_bytes()[0..6].try_into().unwrap()
}

#[inline]
fn is_clause_end_punct(ch: char) -> bool {
    matches!(
        ch,
        '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '…' | '—' | '–'
    )
}

fn build_trigrams_section(
    word_ids: &HashMap<String, u16>,
    leipzig_texts: &[String],
    trigram_count_texts: &[String],
    top_n: usize,
) -> Vec<[u8; 6]> {
    if top_n == 0 || word_ids.is_empty() || (leipzig_texts.is_empty() && trigram_count_texts.is_empty()) {
        return Vec::new();
    }

    let mut merged: BTreeMap<u64, u8> = BTreeMap::new();

    if !leipzig_texts.is_empty() {
        let mut total_tokens: u64 = 0;
        let mut unigrams: HashMap<u16, u64> = HashMap::new();
        let mut bigrams_01: HashMap<u32, u64> = HashMap::new();
        let mut trigrams: HashMap<u64, u64> = HashMap::new();

        for text in leipzig_texts {
            for line in text.lines() {
                let sentence = line.split_once('\t').map_or(line, |(_, s)| s);
                let mut prev0: Option<u16> = None;
                let mut prev1: Option<u16> = None;

                for raw_tok in sentence.split_whitespace() {
                    let trimmed_start = raw_tok.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
                    let stripped_end = trimmed_start.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
                    let trailing = &trimmed_start[stripped_end.len()..];
                    let clause_break = trailing.chars().any(is_clause_end_punct);

                    if stripped_end.is_empty() || !stripped_end.bytes().all(|b| b.is_ascii_alphabetic()) {
                        prev0 = None;
                        prev1 = None;
                        continue;
                    }
                    let lower = stripped_end.to_ascii_lowercase();
                    let wid = word_ids
                        .get(&lower)
                        .copied()
                        .filter(|&id| (1..=MAX_TRIGRAM_WORD_ID).contains(&id));
                    let Some(id) = wid else {
                        prev0 = None;
                        prev1 = None;
                        continue;
                    };

                    total_tokens += 1;
                    *unigrams.entry(id).or_insert(0) += 1;
                    if let Some(p1) = prev1 {
                        let bg_key = ((p1 as u32) << 16) | (id as u32);
                        *bigrams_01.entry(bg_key).or_insert(0) += 1;
                    }
                    if let (Some(p0), Some(p1)) = (prev0, prev1) {
                        let tg_key = pack_trigram_key(p0, p1, id);
                        *trigrams.entry(tg_key).or_insert(0) += 1;
                    }

                    if clause_break {
                        prev0 = None;
                        prev1 = None;
                    } else {
                        prev0 = prev1;
                        prev1 = Some(id);
                    }
                }
            }
        }

        if total_tokens > 0 {
            // (key_42, pmi, salience = count * pmi)
            let mut scored: Vec<(u64, f64, f64)> = Vec::new();
            for (key, cnt) in trigrams {
                if cnt < 2 {
                    continue;
                }
                let id0 = ((key >> 28) & 0x3FFF) as u16;
                let id1 = ((key >> 14) & 0x3FFF) as u16;
                let id2 = (key & 0x3FFF) as u16;
                let bg_key = ((id0 as u32) << 16) | (id1 as u32);
                let Some(&c01) = bigrams_01.get(&bg_key) else {
                    continue;
                };
                let Some(&c2) = unigrams.get(&id2) else {
                    continue;
                };
                if c01 == 0 || c2 == 0 {
                    continue;
                }
                let pmi = ((cnt as f64) * (total_tokens as f64) / (c01 as f64 * c2 as f64)).ln();
                if !pmi.is_finite() || pmi <= 0.0 {
                    continue;
                }
                scored.push((key, pmi, (cnt as f64) * pmi));
            }
            scored.sort_unstable_by(|a, b| {
                b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0))
            });
            scored.truncate(top_n);
            let pmi_max = scored
                .iter()
                .map(|x| x.1)
                .fold(0.0_f64, f64::max)
                .max(1e-9);
            for (key, pmi, _) in scored {
                let q = ((pmi / pmi_max) * 63.0).round().clamp(1.0, 63.0) as u8;
                merged.entry(key).and_modify(|e| *e = (*e).max(q)).or_insert(q);
            }
        }
    }

    if !trigram_count_texts.is_empty() {
        let mut raw_counts: HashMap<u64, u64> = HashMap::new();
        for text in trigram_count_texts {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                let (Some(w0), Some(w1), Some(w2), Some(cnt_str), None) =
                    (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let Ok(cnt) = cnt_str.parse::<u64>() else {
                    continue;
                };
                if cnt == 0 {
                    continue;
                }
                let (Some(&id0), Some(&id1), Some(&id2)) = (
                    word_ids.get(&w0.to_lowercase()),
                    word_ids.get(&w1.to_lowercase()),
                    word_ids.get(&w2.to_lowercase()),
                ) else {
                    continue;
                };
                if id0 == 0
                    || id1 == 0
                    || id2 == 0
                    || id0 > MAX_TRIGRAM_WORD_ID
                    || id1 > MAX_TRIGRAM_WORD_ID
                    || id2 > MAX_TRIGRAM_WORD_ID
                {
                    continue;
                }
                *raw_counts.entry(pack_trigram_key(id0, id1, id2)).or_insert(0) += cnt;
            }
        }
        let mut ranked: Vec<(u64, u64)> = raw_counts.into_iter().collect();
        ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(top_n);
        let ln_max = ranked
            .first()
            .map(|&(_, c)| (c.max(1) as f64).ln())
            .unwrap_or(1.0);
        let ln_base = (ln_max - 10.0).max(0.0);
        let span = (ln_max - ln_base).max(1.0);
        for (key, cnt) in ranked {
            let ln_val = (cnt.max(1) as f64).ln();
            let norm = ((ln_val - ln_base) / span).clamp(0.0, 1.0);
            let q = (1.0 + norm * 62.0).round().clamp(1.0, 63.0) as u8;
            merged.entry(key).and_modify(|e| *e = (*e).max(q)).or_insert(q);
        }
    }

    merged
        .into_iter()
        .map(|(key, q)| {
            let id0 = ((key >> 28) & 0x3FFF) as u16;
            let id1 = ((key >> 14) & 0x3FFF) as u16;
            let id2 = (key & 0x3FFF) as u16;
            pack_trigram_record(id0, id1, id2, q)
        })
        .collect()
}

fn build_vi_syllable_sections(
    syllable_dict: &[String],
    leipzig_vi_texts: &[String],
    vi_syllable_freq_texts: &[String],
    vi_compound_bigram_texts: &[String],
    vi_compound_attestation_texts: &[String],
    vi_bigram_top_n: usize,
) -> (Vec<u8>, BTreeMap<u32, u8>) {
    if syllable_dict.is_empty()
        || (leipzig_vi_texts.is_empty()
            && vi_syllable_freq_texts.is_empty()
            && vi_compound_bigram_texts.is_empty()
            && vi_compound_attestation_texts.is_empty())
    {
        return (Vec::new(), BTreeMap::new());
    }

    let mut syl_counts = vec![0u64; syllable_dict.len()];
    let mut total_syl_tokens: u64 = 0;
    let mut vi_bg_counts: HashMap<u32, u64> = HashMap::new();

    for text in leipzig_vi_texts {
        for line in text.lines() {
            let sentence = line.split_once('\t').map_or(line, |(_, s)| s);
            let mut prev_idx: Option<u16> = None;

            for raw_tok in sentence.split_whitespace() {
                let trimmed_start = raw_tok.trim_start_matches(|c: char| !c.is_alphabetic());
                let stripped_end = trimmed_start.trim_end_matches(|c: char| !c.is_alphabetic());
                let trailing = &trimmed_start[stripped_end.len()..];
                let clause_break = trailing.chars().any(is_clause_end_punct);

                if stripped_end.is_empty() {
                    prev_idx = None;
                    continue;
                }
                let lower = stripped_end.to_lowercase();
                let Some(idx) = resolve_vi_syllable_index(syllable_dict, &lower) else {
                    prev_idx = None;
                    continue;
                };
                if idx > u16::MAX as usize {
                    prev_idx = None;
                    continue;
                }

                syl_counts[idx] += 1;
                total_syl_tokens += 1;
                if let Some(p_idx) = prev_idx {
                    let key = ((p_idx as u32) << 16) | (idx as u32);
                    *vi_bg_counts.entry(key).or_insert(0) += 1;
                }
                prev_idx = if clause_break {
                    None
                } else {
                    Some(idx as u16)
                };
            }
        }
    }

    for text in vi_syllable_freq_texts {
        for line in text.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            let mut parts = s.split_whitespace();
            let (Some(syl), Some(cnt_str), None) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let Ok(cnt) = cnt_str.parse::<u64>() else {
                continue;
            };
            if cnt == 0 {
                continue;
            }
            let lower = syl.to_lowercase();
            if let Some(idx) = resolve_vi_syllable_index(syllable_dict, &lower) {
                syl_counts[idx] += cnt;
                total_syl_tokens += cnt;
            }
        }
    }

    for text in vi_compound_bigram_texts {
        for line in text.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            let mut parts = s.split_whitespace();
            let (Some(s1), Some(s2), Some(cnt_str), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(cnt) = cnt_str.parse::<u64>() else {
                continue;
            };
            if cnt == 0 {
                continue;
            }
            if let (Some(i1), Some(i2)) = (
                resolve_vi_syllable_index(syllable_dict, &s1.to_lowercase()),
                resolve_vi_syllable_index(syllable_dict, &s2.to_lowercase()),
            ) {
                if i1 <= u16::MAX as usize && i2 <= u16::MAX as usize {
                    let key = ((i1 as u32) << 16) | (i2 as u32);
                    *vi_bg_counts.entry(key).or_insert(0) += cnt;
                }
            }
        }
    }

    let has_any_syl_count = syl_counts.iter().any(|&c| c > 0);
    let syllable_freqs: Vec<u8> = if has_any_syl_count {
        let max_cnt = syl_counts.iter().copied().max().unwrap_or(1).max(1) as f64;
        let denom = (1.0 + max_cnt).ln().max(1e-9);
        syl_counts
            .iter()
            .map(|&c| {
                if c == 0 {
                    0
                } else {
                    (((1.0 + c as f64).ln() / denom) * 255.0)
                        .round()
                        .clamp(1.0, 255.0) as u8
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut syllable_bigrams: BTreeMap<u32, u8> = BTreeMap::new();
    if vi_bigram_top_n > 0 && !vi_bg_counts.is_empty() {
        let mut ranked: Vec<(u32, f64)> = Vec::new();
        if has_any_syl_count && total_syl_tokens > 0 {
            let n_total = total_syl_tokens as f64;
            for (key, cnt) in vi_bg_counts {
                if cnt < 2 {
                    continue;
                }
                let i1 = (key >> 16) as usize;
                let i2 = (key & 0xFFFF) as usize;
                let c1 = syl_counts[i1] as f64;
                let c2 = syl_counts[i2] as f64;
                if c1 <= 0.0 || c2 <= 0.0 {
                    continue;
                }
                let pmi = ((cnt as f64) * n_total / (c1 * c2)).ln();
                if !pmi.is_finite() || pmi <= 0.0 {
                    continue;
                }
                let salience = (cnt as f64) * pmi;
                ranked.push((key, salience));
            }
        } else {
            for (key, cnt) in vi_bg_counts {
                if cnt > 0 {
                    ranked.push((key, cnt as f64));
                }
            }
        }
        ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(vi_bigram_top_n);
        let max_sal = ranked
            .first()
            .map(|x| x.1)
            .unwrap_or(1.0)
            .max(1e-9);
        let denom = (1.0 + max_sal).ln().max(1e-9);
        for (key, sal) in ranked {
            let q = (((1.0 + sal).ln() / denom) * 255.0)
                .round()
                .clamp(1.0, 255.0) as u8;
            syllable_bigrams.insert(key, q);
        }
    }

    if !vi_compound_attestation_texts.is_empty() && !syllable_freqs.is_empty() {
        for text in vi_compound_attestation_texts {
            for line in text.lines() {
                let s = line.trim();
                if s.is_empty() || s.starts_with('#') {
                    continue;
                }
                let mut parts = s.split_whitespace();
                let (Some(s1), Some(s2)) = (parts.next(), parts.next()) else {
                    continue;
                };
                if let (Some(i1), Some(i2)) = (
                    resolve_vi_syllable_index(syllable_dict, &s1.to_lowercase()),
                    resolve_vi_syllable_index(syllable_dict, &s2.to_lowercase()),
                ) {
                    if i1 <= u16::MAX as usize && i2 <= u16::MAX as usize {
                        let f1 = syllable_freqs[i1] as f32;
                        let f2 = syllable_freqs[i2] as f32;
                        if f1 > 0.0 && f2 > 0.0 {
                            let geom = (f1 * f2).sqrt().round().clamp(1.0, 255.0) as u8;
                            let key = ((i1 as u32) << 16) | (i2 as u32);
                            syllable_bigrams
                                .entry(key)
                                .and_modify(|e| *e = (*e).max(geom))
                                .or_insert(geom);
                        }
                    }
                }
            }
        }
    }

    (syllable_freqs, syllable_bigrams)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use smartkey_core::types::Dialect;

    fn tmp_pack_dir(tag: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "smartkey_pack_builder_test_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_matches_nist_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // 2-block NIST vector (112 bytes)
        assert_eq!(
            sha256_hex(
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );
    }

    #[test]
    fn sha256_mismatch_and_missing_license_fail_hard() {
        let dir = tmp_pack_dir("bad_sha");
        fs::write(dir.join("words.txt"), "hola\t200\n").unwrap();

        let pack_toml = format!(
            "[pack]\ncode = \"es\"\nversion = \"0.1.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.es_ES]\nfreq_slot = 0\ndefault = true\n\n[sources.wl]\nformat = \"wordlist\"\npath = \"words.txt\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\n",
            "0".repeat(64)
        );
        fs::write(dir.join("pack.toml"), pack_toml).unwrap();
        let err = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "got: {err}");

        // Missing license fails hard
        let good_sha = sha256_hex(b"hola\t200\n");
        let missing_lic = format!(
            "[pack]\ncode = \"es\"\nversion = \"0.1.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.es_ES]\nfreq_slot = 0\ndefault = true\n\n[sources.wl]\nformat = \"wordlist\"\npath = \"words.txt\"\nsha256 = \"{good_sha}\"\n"
        );
        fs::write(dir.join("pack.toml"), missing_lic).unwrap();
        let err = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap_err();
        assert!(err.contains("missing required `license`"), "got: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn warnings_manifest_homograph_and_shorthand_lints_work() {
        let dir = tmp_pack_dir("lints");
        let aosp = " word=polish,f=92\n word=Polish,f=126\n word=cleanword,f=180\n";
        let bg = "polish cleanword\t500000\n";
        fs::write(dir.join("words.combined"), aosp).unwrap();
        fs::write(dir.join("bigrams.txt"), bg).unwrap();
        fs::write(dir.join("proper.tsv"), "polish\tPolish\n").unwrap();
        fs::write(dir.join("short.tsv"), "pls\tplease\npls\tplease2\n").unwrap();

        let pack_toml = format!(
            "[pack]\ncode = \"en\"\nversion = \"0.3.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.en_US]\nfreq_slot = 0\ndefault = true\n\n[sources.main]\nformat = \"aosp_combined\"\npath = \"words.combined\"\nsha256 = \"{}\"\nlicense = \"CC-BY-NC-4.0\"\n\n[sources.bigram_counts]\nformat = \"bigram_counts\"\npath = \"bigrams.txt\"\nsha256 = \"{}\"\nlicense = \"UNVERIFIED\"\n\n[overlays]\nshorthand = [\"short.tsv\"]\nproper_nouns = [\"proper.tsv\"]\n",
            sha256_hex(aosp.as_bytes()),
            sha256_hex(bg.as_bytes())
        );
        fs::write(dir.join("pack.toml"), pack_toml).unwrap();

        // 1. Duplicate shorthand trigger fails hard
        let err = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap_err();
        assert!(err.contains("duplicate shorthand trigger"), "got: {err}");

        // Fix duplicate, check empty expansion fails hard
        fs::write(dir.join("short.tsv"), "pls\t\n").unwrap();
        let err = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap_err();
        assert!(err.contains("empty shorthand"), "got: {err}");

        // Fix shorthand, now homograph error fails unless --allow-ambiguous is set
        fs::write(dir.join("short.tsv"), "pls\tplease\n").unwrap();
        let err = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap_err();
        assert!(err.contains("homograph lint failed"), "got: {err}");

        // With --allow-ambiguous: succeeds, sets FLAG_AMBIGUOUS_PROPER, records manifest & warnings
        let built = build_pack_from_dir(
            &dir,
            &PackBuildOptions {
                allow_ambiguous: true,
                ..PackBuildOptions::default()
            },
        )
        .expect("allow_ambiguous build passes");
        assert!(built.warnings.iter().any(|w| w.contains("NC/ND")));
        assert!(built.warnings.iter().any(|w| w.contains("UNVERIFIED")));
        assert_eq!(built.manifest.len(), 2);
        assert!(built.bigram_count > 0);

        let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
        let meta = lex.lookup_word("polish").unwrap();
        assert!(meta.is_ambiguous_proper());
        assert!(lex.contains_valid("cleanword", Dialect::Mixed));

        // With skip_sources = ["bigram_counts"]: bigram_counts skipped cleanly
        let ablated = build_pack_from_dir(
            &dir,
            &PackBuildOptions {
                allow_ambiguous: true,
                skip_sources: &["bigram_counts"],
                ..PackBuildOptions::default()
            },
        )
        .unwrap();
        assert_eq!(ablated.manifest.len(), 1);
        assert_eq!(ablated.bigram_count, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn variant_map_reverse_dedup_prefers_higher_freq_and_skips_tranquilly() {
        let dir = tmp_pack_dir("variant_dedup");
        let us_aosp = " word=edema,f=150\n word=yogurt,f=170\n word=tranquility,f=140\n";
        let gb_aosp = " word=edoema,f=40\n word=oedema,f=130\n word=yoghourt,f=50\n word=yoghurt,f=160\n word=tranquilly,f=120\n";
        let vmap = r#"{
  "edoema": "edema",
  "oedema": "edema",
  "yoghourt": "yogurt",
  "yoghurt": "yogurt",
  "tranquilly": "tranquility"
}"#;
        fs::write(dir.join("us.combined"), us_aosp).unwrap();
        fs::write(dir.join("gb.combined"), gb_aosp).unwrap();
        fs::write(dir.join("vmap.json"), vmap).unwrap();

        let pack_toml = format!(
            "[pack]\ncode = \"en\"\nversion = \"0.3.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.en_US]\nfreq_slot = 0\ndefault = true\n\n[variants.en_GB]\nfreq_slot = 1\ndefault = false\n\n[sources.us]\nformat = \"aosp_combined\"\npath = \"us.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"en_US\"]\n\n[sources.gb]\nformat = \"aosp_combined\"\npath = \"gb.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"en_GB\"]\n\n[sources.vmap]\nformat = \"variant_map_json\"\npath = \"vmap.json\"\nsha256 = \"{}\"\nlicense = \"MIT\"\nvariants = [\"en_US\", \"en_GB\"]\n",
            sha256_hex(us_aosp.as_bytes()),
            sha256_hex(gb_aosp.as_bytes()),
            sha256_hex(vmap.as_bytes()),
        );
        fs::write(dir.join("pack.toml"), pack_toml).unwrap();

        let built = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap();
        let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
        assert_eq!(lex.strict_dialect_rewrite("edema", Dialect::EnGb), Some("oedema"));
        assert_eq!(lex.strict_dialect_rewrite("yogurt", Dialect::EnGb), Some("yoghurt"));
        assert_eq!(lex.strict_dialect_rewrite("tranquilly", Dialect::EnUs), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strict_gpl_licenses_and_optional_source_semantics() {
        let dir = tmp_pack_dir("strict_gpl");
        let aosp = " word=hello,f=180\n word=world,f=170\n";
        fs::write(dir.join("words.combined"), aosp).unwrap();

        for bad_lic in [
            "UNVERIFIED",
            "CC-BY-NC-4.0",
            "CC-BY-2.0",
            "CC-BY-SA-4.0",
            "GPL-2.0-only",
            "GPL-3.0",
        ] {
            let pack_toml = format!(
                "[pack]\ncode = \"en\"\nversion = \"0.3.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.en_US]\nfreq_slot = 0\ndefault = true\n\n[sources.main]\nformat = \"aosp_combined\"\npath = \"words.combined\"\nsha256 = \"{}\"\nlicense = \"{bad_lic}\"\n",
                sha256_hex(aosp.as_bytes()),
            );
            fs::write(dir.join("pack.toml"), pack_toml).unwrap();
            let err = build_pack_from_dir(
                &dir,
                &PackBuildOptions {
                    strict_gpl_licenses: true,
                    ..PackBuildOptions::default()
                },
            )
            .unwrap_err();
            assert!(
                err.contains("GPL-3.0-or-later-compatible allowlist"),
                "expected reject for {bad_lic}, got: {err}"
            );
        }

        // Optional uncached source is skipped when !fetch, and fails when cached sha mismatches
        let cache_dir = dir.join("cache");
        fs::create_dir_all(cache_dir.join("en")).unwrap();
        let fake_sha = "a".repeat(64);
        let pack_toml = format!(
            "[pack]\ncode = \"en\"\nversion = \"0.3.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.en_US]\nfreq_slot = 0\ndefault = true\n\n[sources.main]\nformat = \"aosp_combined\"\npath = \"words.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\n\n[sources.opt]\nformat = \"leipzig_en_sentences_trigrams\"\ncache_file = \"en/missing.txt\"\nsha256 = \"{fake_sha}\"\nlicense = \"CC-BY-4.0\"\noptional = true\n",
            sha256_hex(aosp.as_bytes()),
        );
        fs::write(dir.join("pack.toml"), pack_toml).unwrap();

        let built = build_pack_from_dir(
            &dir,
            &PackBuildOptions {
                sources_cache_dir: Some(&cache_dir),
                strict_gpl_licenses: true,
                ..PackBuildOptions::default()
            },
        )
        .unwrap();
        assert!(built.warnings.iter().any(|w| w.contains("optional source")));

        // Corrupt cached optional file must fail hard even when !fetch
        fs::write(cache_dir.join("en/missing.txt"), "corrupt").unwrap();
        let err = build_pack_from_dir(
            &dir,
            &PackBuildOptions {
                sources_cache_dir: Some(&cache_dir),
                strict_gpl_licenses: true,
                ..PackBuildOptions::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "got: {err}");

        // Optional source with fetch=true and missing url fails hard
        let _ = fs::remove_file(cache_dir.join("en/missing.txt"));
        let err = build_pack_from_dir(
            &dir,
            &PackBuildOptions {
                sources_cache_dir: Some(&cache_dir),
                fetch: true,
                strict_gpl_licenses: true,
                ..PackBuildOptions::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("missing `url`"), "got: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn leipzig_trigrams_and_vi_syllable_pmi_merge_tones() {
        let dir = tmp_pack_dir("leipzig_pmi");
        let en_aosp = " word=the,f=220\n word=quick,f=180\n word=brown,f=175\n word=fox,f=160\n word=jumps,f=150\n word=lazy,f=145\n word=dog,f=170\n";
        let sentences = "\
1\tThe quick brown fox jumps.
2\tThe quick brown fox runs.
3\tThe quick brown fox sleeps.
4\tA lazy dog sleeps in the park.
5\tA lazy dog barks at the cat.
6\tThe lazy dog rests.
";
        fs::write(dir.join("en.combined"), en_aosp).unwrap();
        fs::write(dir.join("en_sent.txt"), sentences).unwrap();
        let pack_toml = format!(
            "[pack]\ncode = \"en\"\nversion = \"0.3.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.en_US]\nfreq_slot = 0\ndefault = true\n\n[sources.main]\nformat = \"aosp_combined\"\npath = \"en.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\n\n[sources.sent]\nformat = \"leipzig_en_sentences_trigrams\"\npath = \"en_sent.txt\"\nsha256 = \"{}\"\nlicense = \"CC-BY-4.0\"\n",
            sha256_hex(en_aosp.as_bytes()),
            sha256_hex(sentences.as_bytes()),
        );
        fs::write(dir.join("pack.toml"), pack_toml).unwrap();
        let built = build_pack_from_dir(
            &dir,
            &PackBuildOptions {
                strict_gpl_licenses: true,
                ..PackBuildOptions::default()
            },
        )
        .unwrap();
        assert!(built.trigram_count >= 1);
        let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
        assert!(lex.trigram_score("quick", "brown", "fox") > 0.0);

        // VI tone merging (`hòa` + `hoà`) and syllable bigram PMI
        let vi_dir = tmp_pack_dir("leipzig_vi_pmi");
        let cm = "hoà\nhoà\nhòa\nnam\nviệt\ncông\nnghệ\n";
        let vi_sent = "\
1\tViệt Nam công nghệ.
2\tViệt Nam phát triển.
3\tHòa nam hoà nam.
4\tCông nghệ mới.
5\tCông nghệ cao.
6\tViệt Nam.
";
        fs::write(vi_dir.join("vi.dict"), cm).unwrap();
        fs::write(vi_dir.join("vi_sent.txt"), vi_sent).unwrap();
        let vi_toml = format!(
            "[pack]\ncode = \"vi\"\nversion = \"0.2.0\"\nformat_version = 3\ntier = \"ime_bridge\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.vi]\nfreq_slot = 0\ndefault = true\n\n[sources.lotus]\nformat = \"fcitx_cm_dict\"\npath = \"vi.dict\"\nsha256 = \"{}\"\nlicense = \"GPL-3.0-or-later\"\n\n[sources.vi_sent]\nformat = \"leipzig_vi_sentences\"\npath = \"vi_sent.txt\"\nsha256 = \"{}\"\nlicense = \"CC-BY-4.0\"\n\n[build]\nsyllable_dict = true\n",
            sha256_hex(cm.as_bytes()),
            sha256_hex(vi_sent.as_bytes()),
        );
        fs::write(vi_dir.join("pack.toml"), vi_toml).unwrap();
        let vi_built = build_pack_from_dir(
            &vi_dir,
            &PackBuildOptions {
                strict_gpl_licenses: true,
                ..PackBuildOptions::default()
            },
        )
        .unwrap();
        let vi_lex = PackLexicon::from_owned_bytes(vi_built.bytes).unwrap();
        assert!(vi_lex.vi_syllable_freq("hòa") > 0);
        assert_eq!(vi_lex.vi_syllable_freq("hòa"), vi_lex.vi_syllable_freq("hoà"));
        assert!(vi_lex.vi_bigram_score("việt", "nam") > 0.0);
        assert!(vi_lex.vi_bigram_score("công", "nghệ") > 0.0);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&vi_dir);
    }

    #[test]
    fn tar_gz_ustar_extractor_handles_prefix_and_typeflag() {
        let dir = tmp_pack_dir("ustar");
        let payload = b"1\tHello world.\n";
        let mut tar = Vec::new();
        let mut hdr = [0u8; 512];
        hdr[0..18].copy_from_slice(b"test-sentences.txt");
        hdr[124..136].copy_from_slice(&format!("{:011o}\0", payload.len()).as_bytes()[..12]);
        hdr[156] = b'0';
        hdr[345..354].copy_from_slice(b"corpus/v1");
        tar.extend_from_slice(&hdr);
        tar.extend_from_slice(payload);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
        tar.extend_from_slice(&[0u8; 1024]);

        let tar_path = dir.join("test.tar");
        fs::write(&tar_path, &tar).unwrap();
        let status = Command::new("gzip")
            .args(["-f", tar_path.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(status.success());
        let gz_path = dir.join("test.tar.gz");
        let out_path = dir.join("extracted.txt");
        extract_tar_gz_member(&gz_path, "-sentences.txt", &out_path, "test").unwrap();
        assert_eq!(fs::read(&out_path).unwrap(), payload);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_builder_packs_and_validates_neural_and_gbdt_models() {
        use crate::neural_train::{train_neural_context_model, NeuralTrainConfig};
        use smartkey_core::reranker::MonotonicGbdt;

        let dir = tmp_pack_dir("neural_gbdt_overlays");
        let wl = "hello\t200\nworld\t180\n";
        fs::write(dir.join("words.txt"), wl).unwrap();

        let corpus = "1\tHello world today.\n2\tWorld hello tomorrow.\n";
        let cfg = NeuralTrainConfig {
            vocab_size: 16,
            epochs: 2,
            num_negatives: 2,
            batch_size: 4,
            val_mod: 10,
            run_syntactic_probes: false,
            ..NeuralTrainConfig::default()
        };
        let (neural_model, _) = train_neural_context_model(&[corpus], None, &cfg).unwrap();
        let neural_bytes = neural_model.to_bytes().unwrap();
        fs::write(dir.join("neural_ctx.bin"), &neural_bytes).unwrap();

        let gbdt_bytes = MonotonicGbdt::neutral().to_bytes().unwrap();
        fs::write(dir.join("reranker.bin"), &gbdt_bytes).unwrap();

        let pack_toml = format!(
            "[pack]\ncode = \"en\"\nversion = \"0.4.2\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n[variants.en_US]\nfreq_slot = 0\ndefault = true\n\n[sources.wl]\nformat = \"wordlist\"\npath = \"words.txt\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\n\n[overlays]\nneural_model = \"neural_ctx.bin\"\ngbdt_model = \"reranker.bin\"\n",
            sha256_hex(wl.as_bytes())
        );
        fs::write(dir.join("pack.toml"), pack_toml).unwrap();

        let built = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap();
        let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
        assert!(lex.neural_model().is_some());
        assert_eq!(lex.gbdt_model(), gbdt_bytes.as_slice());

        // Corrupt neural model fails validation
        fs::write(dir.join("neural_ctx.bin"), b"BAD").unwrap();
        let err = build_pack_from_dir(&dir, &PackBuildOptions::default()).unwrap_err();
        assert!(err.contains("invalid neural_model overlay"), "got: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn f11_resolve_source_path_rejects_traversal() {
        let pack_dir = Path::new("/tmp/pack");
        let cache_dir = Path::new("/tmp/cache");
        let make_spec = |path: Option<&str>, cache_file: Option<&str>| SourceSpec {
            format: "wordlist".to_string(),
            url: None,
            path: path.map(ToString::to_string),
            cache_file: cache_file.map(ToString::to_string),
            decompress: None,
            sha256: String::new(),
            license: String::new(),
            variants: Vec::new(),
            capture_bigrams: false,
            optional: false,
        };
        let spec_ok = make_spec(Some("data/words.txt"), None);
        assert!(resolve_source_path(pack_dir, cache_dir, "../en", "s", &spec_ok).is_err());
        assert!(resolve_source_path(pack_dir, cache_dir, "en/sub", "s", &spec_ok).is_err());
        assert!(resolve_source_path(pack_dir, cache_dir, "", "s", &spec_ok).is_err());
        assert!(resolve_source_path(pack_dir, cache_dir, "en", "s", &spec_ok).is_ok());

        let spec_bad_rel = make_spec(Some("../secret.txt"), None);
        assert!(resolve_source_path(pack_dir, cache_dir, "en", "s", &spec_bad_rel).is_err());

        let spec_bad_abs = make_spec(None, Some("/etc/passwd"));
        assert!(resolve_source_path(pack_dir, cache_dir, "en", "s", &spec_bad_abs).is_err());

        let mut spec_query = make_spec(None, None);
        spec_query.url = Some("https://example.com/dict/words.txt?token=abc".to_string());
        let (resolved, is_local) =
            resolve_source_path(pack_dir, cache_dir, "en", "s", &spec_query).unwrap();
        assert!(!is_local);
        assert_eq!(resolved, cache_dir.join("en").join("words.txt"));
    }

}
