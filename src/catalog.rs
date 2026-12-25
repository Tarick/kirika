//! Package metadata is independent of the runtime registry. Receipts must
//! remain readable even when a user's catalog has changed or disappeared.
use crate::model::Family;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::LazyLock,
};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    Inference,
    Design,
    Training,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Gguf,
    Safetensors,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub family: Family,
    pub purpose: Purpose,
    pub format: Format,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub license: String,
    pub source: String,
    pub filename: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, Asset>,
}

type Packages = BTreeMap<String, Package>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundled {
    pub models: Packages,
    pub training_result: String,
    pub exports: BTreeMap<String, String>,
    #[cfg(feature = "server")]
    pub import: BTreeMap<String, String>,
    #[cfg(not(feature = "server"))]
    #[serde(rename = "import")]
    _import: serde::de::IgnoredAny,
}

pub static BUILTIN: LazyLock<Bundled> = LazyLock::new(|| {
    let catalog: Bundled =
        toml::from_str(include_str!("../models.toml")).expect("bundled models.toml");
    assert!(safe_name(&catalog.training_result));
    assert!(
        catalog
            .exports
            .values()
            .all(|f| safe_name(f) && f.ends_with(".gguf"))
    );
    let mut names = BTreeSet::new();
    for (id, package) in &catalog.models {
        package.validate(id).expect("invalid built-in model");
        assert!(
            names.insert(&package.filename),
            "duplicate built-in model path"
        );
    }
    catalog
});

pub fn builtin(id: &str) -> &'static Package {
    &BUILTIN.models[id]
}

#[cfg(feature = "server")]
pub fn checkpoint_file(role: &str) -> &'static str {
    &builtin("qwen-base-bf16").files[role].filename
}

pub fn checkpoint_files() -> impl Iterator<Item = &'static str> {
    builtin("qwen-base-bf16")
        .files
        .values()
        .map(|f| f.filename.as_str())
}

fn safe_name(name: &str) -> bool {
    name.len() <= 255
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

pub fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Package {
    fn validate(&self, id: &str) -> Result<()> {
        ensure!(
            safe_name(id) && id.len() <= 64 && safe_name(&self.filename),
            "invalid package ID or filename"
        );
        let url = reqwest::Url::parse(&self.source).context("invalid model source")?;
        ensure!(
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && self.source.starts_with("https://")
                && !self.source.ends_with('/')
                && !self.source.contains(['{', '}', '[', ']', '\\'])
                && !self.source.contains(char::is_whitespace)
                && !self.source.contains(char::is_control),
            "expected an HTTPS source directory without credentials, query, fragment or trailing slash"
        );
        ensure!(
            self.size > 0
                && !self.description.contains(char::is_control)
                && !self.license.contains(char::is_control),
            "invalid size, description or license"
        );
        match (self.purpose, self.format) {
            (Purpose::Inference | Purpose::Design, Format::Gguf) => {
                ensure!(
                    self.filename.ends_with(".gguf")
                        && valid_digest(&self.sha256)
                        && self.files.is_empty(),
                    "expected one GGUF with a lowercase SHA-256"
                );
            }
            (Purpose::Training, Format::Safetensors) => {
                ensure!(
                    self.sha256.is_empty() && !self.files.is_empty(),
                    "expected a snapshot with per-file hashes"
                );
                let mut names = BTreeSet::new();
                let mut total = 0u64;
                for file in self.files.values() {
                    ensure!(
                        safe_member(&file.filename)
                            && names.insert(&file.filename)
                            && file.size > 0
                            && valid_digest(&file.sha256),
                        "invalid or duplicate snapshot file"
                    );
                    total = total
                        .checked_add(file.size)
                        .context("snapshot size overflow")?;
                }
                ensure!(total == self.size, "snapshot size does not match files");
            }
            _ => anyhow::bail!("incompatible model format and purpose"),
        }
        Ok(())
    }
}

fn safe_member(name: &str) -> bool {
    name.split('/').all(safe_name)
        && [".json", ".safetensors", ".txt"]
            .iter()
            .any(|ext| name.ends_with(ext))
}

// Custom assets live in their own namespace. Do not let a catalog entry
// authorize the removal of arbitrary files from a shared models directory.
pub fn managed_path(relative: &Path) -> bool {
    if let Ok(custom) = relative.strip_prefix("catalog") {
        let Some((id, name)) = custom.to_str().and_then(|s| s.split_once('/')) else {
            return false;
        };
        return id.len() <= 64
            && safe_name(id)
            && (safe_name(name) && name.ends_with(".gguf")
                || name
                    .split_once('/')
                    .is_some_and(|(dir, member)| safe_name(dir) && safe_member(member)));
    }
    BUILTIN.models.values().any(|p| {
        if p.files.is_empty() {
            relative == Path::new(&p.filename)
        } else {
            relative
                .strip_prefix(&p.filename)
                .is_ok_and(|part| p.files.values().any(|f| part == Path::new(&f.filename)))
        }
    })
}

#[cfg(feature = "server")]
pub fn load() -> Result<Packages> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Extensions {
        models: Packages,
    }
    let path = crate::paths::xdg("XDG_CONFIG_HOME", ".config")?.join("models.toml");
    let mut packages = BUILTIN.models.clone();
    if !crate::setup::absent(&path)? {
        use std::{fs::File, io::Read, os::unix::fs::OpenOptionsExt};
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        ensure!(
            file.metadata()?.is_file(),
            "expected a regular catalog file"
        );
        let mut text = String::new();
        file.take(1024 * 1024 + 1).read_to_string(&mut text)?;
        ensure!(text.len() <= 1024 * 1024, "models.toml exceeds 1 MiB");
        let extensions: Extensions =
            toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        for (id, package) in extensions.models {
            ensure!(
                !packages.contains_key(&id),
                "cannot replace a built-in package in models.toml"
            );
            package
                .validate(&id)
                .with_context(|| format!("invalid package {id:?} in {}", path.display()))?;
            packages.insert(id, package);
        }
    }
    Ok(packages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_packages_have_distinct_destinations_and_safe_receipts() {
        for package in BUILTIN.models.values() {
            let path = Path::new(&package.filename);
            assert_eq!(managed_path(path), package.files.is_empty());
            for file in package.files.values() {
                assert!(managed_path(&path.join(&file.filename)));
            }
        }
        for path in [
            "unrelated.gguf",
            "catalog/../outside.gguf",
            "catalog/example/unrelated.txt",
            "catalog/example/base/../file.json",
            "catalog/example/base/link.so",
        ] {
            assert!(!managed_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn package_validation_rejects_unsafe_sources_paths_and_invalid_hashes() {
        let mut package = builtin("qwen-voicedesign").clone();
        for source in [
            "http://example.invalid",
            "https://name@example.invalid",
            "https://example.invalid/?query",
            "file:///tmp",
        ] {
            package.source = source.into();
            assert!(package.validate("example").is_err());
        }
        let mut package = builtin("higgs").clone();
        assert!(package.validate("../outside").is_err());
        package.filename = "../outside.gguf".into();
        assert!(package.validate("example").is_err());
        package.filename = "valid.gguf".into();
        package.sha256.pop();
        assert!(package.validate("example").is_err());
        let mut snapshot = builtin("qwen-base-bf16").clone();
        snapshot.size += 1;
        assert!(snapshot.validate("example").is_err());
        snapshot.size -= 1;
        snapshot.files.get_mut("weights").unwrap().filename =
            "codec/../../outside.safetensors".into();
        assert!(snapshot.validate("example").is_err());
    }
}
