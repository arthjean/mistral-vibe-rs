use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::config::encode::basic_string;
use crate::platform::resolve_lenient;

pub const REGISTRY_LATEST_ALIAS: &str = "latest";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum ManifestVersion {
    Frozen(i64),
    Alias(String),
}

impl Default for ManifestVersion {
    fn default() -> Self {
        Self::Alias(REGISTRY_LATEST_ALIAS.to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ManifestEntry {
    pub name: String,
    pub skill_id: String,
    #[serde(default)]
    pub version: ManifestVersion,
    #[serde(default)]
    pub description: String,
}

impl ManifestEntry {
    #[must_use]
    pub fn alias(&self) -> Option<&str> {
        match &self.version {
            ManifestVersion::Alias(alias) => Some(alias),
            ManifestVersion::Frozen(_) => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SkillManifest {
    #[serde(default)]
    pub skills: Vec<ManifestEntry>,
}

impl SkillManifest {
    pub fn upsert(&mut self, entry: ManifestEntry) {
        self.skills
            .retain(|existing| existing.name != entry.name && existing.skill_id != entry.skill_id);
        self.skills.push(entry);
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.skills.len();
        self.skills.retain(|existing| existing.name != name);
        self.skills.len() != before
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoadedManifest {
    pub manifest: SkillManifest,
    pub warning: Option<String>,
}

#[must_use]
pub fn global_manifest_path(vibe_home: &Path) -> PathBuf {
    vibe_home.join("skills.toml")
}

#[must_use]
pub fn project_manifest_paths(vibe_home: &Path, project_roots: &[PathBuf]) -> Vec<PathBuf> {
    let global = resolve_lenient(&global_manifest_path(vibe_home));
    let mut out: Vec<PathBuf> = Vec::new();
    for root in project_roots {
        let path = resolve_lenient(&root.join(".vibe").join("skills.toml"));
        if path == global || out.contains(&path) {
            continue;
        }
        out.push(path);
    }
    out
}

#[must_use]
pub fn load(path: &Path) -> LoadedManifest {
    let Ok(text) = fs::read_to_string(path) else {
        return LoadedManifest::default();
    };
    let Ok(table) = text.parse::<toml::Table>() else {
        return LoadedManifest::default();
    };
    match SkillManifest::deserialize(toml::Value::Table(table)) {
        Ok(manifest) => LoadedManifest {
            manifest,
            warning: None,
        },
        Err(error) => LoadedManifest {
            manifest: SkillManifest::default(),
            warning: Some(format!(
                "ignoring the malformed skills manifest at {}: {error}",
                path.display()
            )),
        },
    }
}

pub fn save(path: &Path, manifest: &SkillManifest) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, render(manifest))
}

fn render(manifest: &SkillManifest) -> String {
    if manifest.skills.is_empty() {
        return "skills = []\n".to_owned();
    }
    let mut out = String::from("skills = [\n");
    for entry in &manifest.skills {
        let version = match &entry.version {
            ManifestVersion::Frozen(version) => version.to_string(),
            ManifestVersion::Alias(alias) => basic_string(alias),
        };
        out.push_str(&format!(
            "    {{ name = {}, skill_id = {}, version = {version}, description = {} }},\n",
            basic_string(&entry.name),
            basic_string(&entry.skill_id),
            basic_string(&entry.description),
        ));
    }
    out.push_str("]\n");
    out
}
