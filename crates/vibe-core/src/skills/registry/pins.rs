use std::path::{Path, PathBuf};

use super::client::RegistrySkillsError;
use super::manifest::{self, ManifestEntry, ManifestVersion, REGISTRY_LATEST_ALIAS, SkillManifest};
use super::models::SkillVersionInfo;
use super::service::{RegistryEndpoint, open_client};
use super::store;
use crate::cache_store::CacheStore;
use crate::platform::resolve_lenient;

const RESOLVED_SECTION: &str = "registry_resolved_aliases";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillScope {
    Global,
    Project,
}

#[derive(Debug, Clone)]
pub struct PinTarget<'a> {
    pub vibe_home: &'a Path,
    pub roots: &'a [PathBuf],
}

impl PinTarget<'_> {
    fn store_root(&self) -> PathBuf {
        store::store_root(self.vibe_home)
    }

    fn project_manifests(&self) -> Vec<PathBuf> {
        manifest::project_manifest_paths(self.vibe_home, self.roots)
    }

    fn scope_paths(&self, scope: SkillScope) -> Vec<PathBuf> {
        match scope {
            SkillScope::Project => self.project_manifests(),
            SkillScope::Global => vec![manifest::global_manifest_path(self.vibe_home)],
        }
    }

    fn manifest_for_scope(&self, scope: SkillScope) -> Result<PathBuf, RegistrySkillsError> {
        if scope == SkillScope::Global {
            return Ok(manifest::global_manifest_path(self.vibe_home));
        }
        let path = self.project_manifests().into_iter().next().ok_or_else(|| {
            failure("a project-scoped pin needs a project skills manifest, and none is available")
        })?;
        if !within_roots(&path, self.roots) {
            return Err(failure(format!(
                "the project skills manifest {} lies outside the project root and is not written",
                path.display()
            )));
        }
        Ok(path)
    }

    fn find(&self, name: &str, scope: SkillScope) -> Option<(ManifestEntry, PathBuf)> {
        self.scope_paths(scope).into_iter().find_map(|path| {
            manifest::load(&path)
                .manifest
                .skills
                .into_iter()
                .find(|entry| entry.name == name)
                .map(|entry| (entry, path))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDetails {
    pub name: String,
    pub skill_id: String,
    pub version: i64,
    pub body: String,
    pub description: String,
    pub created_by: String,
    pub created_at: String,
    pub last_modified_at: String,
    pub sharing_scope: String,
    pub latest_version: i64,
    pub version_created_at: String,
    pub aliases: Vec<String>,
    pub notes: String,
}

fn failure(reason: impl Into<String>) -> RegistrySkillsError {
    RegistrySkillsError {
        reason: reason.into(),
        status: None,
    }
}

fn no_endpoint() -> RegistrySkillsError {
    failure("no authenticated Mistral endpoint available")
}

pub async fn skill_details(
    endpoint: Option<&RegistryEndpoint>,
    skill_id: &str,
    version: Option<i64>,
) -> Option<SkillDetails> {
    let client = open_client(endpoint?).ok()?;
    let item = client.get_skill(skill_id, version, None).await.ok()?;
    let latest_version = item.latest_version();
    Some(SkillDetails {
        name: item.resolved_name().unwrap_or_else(|| skill_id.to_owned()),
        skill_id: skill_id.to_owned(),
        version: item.version,
        description: item.resolved_description(),
        body: item.skill.skill_body,
        created_by: item.metadata.created_by,
        created_at: item.metadata.created_at,
        last_modified_at: item.metadata.last_modified_at,
        sharing_scope: item.metadata.sharing_scope,
        latest_version,
        version_created_at: item.version_metadata.created_at,
        aliases: item.version_attributes.aliases,
        notes: item.version_attributes.notes,
    })
}

pub async fn skill_body(
    endpoint: Option<&RegistryEndpoint>,
    skill_id: &str,
    version: Option<i64>,
) -> Result<String, RegistrySkillsError> {
    let client = open_client(endpoint.ok_or_else(no_endpoint)?)?;
    Ok(client
        .get_skill(skill_id, version, None)
        .await?
        .skill
        .skill_body)
}

pub async fn skill_versions(
    endpoint: Option<&RegistryEndpoint>,
    skill_id: &str,
) -> Vec<SkillVersionInfo> {
    let Some(endpoint) = endpoint else {
        return Vec::new();
    };
    let Ok(client) = open_client(endpoint) else {
        return Vec::new();
    };
    client.list_versions(skill_id).await.unwrap_or_default()
}

pub async fn import_skill(
    endpoint: Option<&RegistryEndpoint>,
    target: &PinTarget<'_>,
    skill_id: &str,
    version: Option<i64>,
    alias: Option<&str>,
    scope: SkillScope,
) -> Result<ManifestEntry, RegistrySkillsError> {
    let client = open_client(endpoint.ok_or_else(no_endpoint)?)?;
    let pin = match (version, alias) {
        (Some(version), _) => ManifestVersion::Frozen(version),
        (None, Some(alias)) => ManifestVersion::Alias(alias.to_owned()),
        (None, None) => ManifestVersion::Alias(REGISTRY_LATEST_ALIAS.to_owned()),
    };
    let item = match &pin {
        ManifestVersion::Frozen(version) => {
            client.get_skill(skill_id, Some(*version), None).await?
        }
        ManifestVersion::Alias(alias) => client.get_skill(skill_id, None, Some(alias)).await?,
    };
    let name = item
        .resolved_name()
        .ok_or_else(|| failure(format!("skill {skill_id} has no usable name")))?;
    let stored = store::materialize(&target.store_root(), &item, &name)
        .map_err(|error| failure(error.to_string()))?;
    if stored.is_none() {
        return Err(failure(format!("skill {skill_id} has an empty body")));
    }
    if let ManifestVersion::Alias(alias) = &pin
        && alias != REGISTRY_LATEST_ALIAS
    {
        record_resolved(
            target.vibe_home,
            &[(skill_id.to_owned(), alias.clone(), item.version)],
        );
    }
    let path = target.manifest_for_scope(scope)?;
    let mut manifest = manifest::load(&path).manifest;
    let entry = ManifestEntry {
        name,
        skill_id: skill_id.to_owned(),
        version: pin,
        description: item.resolved_description(),
    };
    manifest.upsert(entry.clone());
    manifest::save(&path, &manifest).map_err(|error| failure(error.to_string()))?;
    Ok(entry)
}

pub async fn repin_skill(
    endpoint: Option<&RegistryEndpoint>,
    target: &PinTarget<'_>,
    name: &str,
    version: Option<i64>,
    alias: Option<&str>,
    scope: SkillScope,
) -> Result<Option<ManifestEntry>, RegistrySkillsError> {
    let Some((entry, _)) = target.find(name, scope) else {
        return Ok(None);
    };
    import_skill(endpoint, target, &entry.skill_id, version, alias, scope)
        .await
        .map(Some)
}

pub fn remove_skill(
    target: &PinTarget<'_>,
    name: &str,
    scope: SkillScope,
) -> std::io::Result<bool> {
    let paths = match scope {
        SkillScope::Project => target
            .project_manifests()
            .into_iter()
            .filter(|path| within_roots(path, target.roots))
            .collect(),
        SkillScope::Global => vec![manifest::global_manifest_path(target.vibe_home)],
    };
    let mut removed = false;
    for path in paths {
        let mut manifest: SkillManifest = manifest::load(&path).manifest;
        if manifest.remove(name) {
            manifest::save(&path, &manifest)?;
            removed = true;
        }
    }
    Ok(removed)
}

pub fn convert_skill_to_local(
    target: &PinTarget<'_>,
    name: &str,
    scope: SkillScope,
) -> std::io::Result<Option<PathBuf>> {
    let Some((entry, manifest_path)) = target.find(name, scope) else {
        return Ok(None);
    };
    let root = target.store_root();
    let Some(version) = super::loader::pinned_version(
        target.vibe_home,
        &root,
        &entry,
        super::loader::RecordedAlias::Materialized,
    ) else {
        return Ok(None);
    };
    let materialized = store::skill_dir(&root, &entry.skill_id, version)
        .is_ok_and(|directory| directory.join("SKILL.md").is_file());
    if !materialized || !store::is_plain_component(name) {
        return Ok(None);
    }
    let destination = match scope {
        SkillScope::Global => target.vibe_home.join("skills").join(name),
        SkillScope::Project => {
            let base = manifest_path
                .parent()
                .map_or_else(|| manifest_path.clone(), Path::to_path_buf);
            let destination = base.join("skills").join(name);
            if !within_roots(&destination, target.roots) {
                return Ok(None);
            }
            destination
        }
    };
    if destination.exists() {
        return Ok(None);
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Err(error) = store::export_local(&root, &entry.skill_id, version, &destination) {
        let _ = std::fs::remove_dir_all(&destination);
        return Err(match error {
            store::StoreError::Io(error) => error,
            other => std::io::Error::other(other.to_string()),
        });
    }
    remove_skill(target, name, scope)?;
    Ok(Some(destination))
}

fn within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    let resolved = resolve_lenient(path);
    roots
        .iter()
        .any(|root| resolved.starts_with(resolve_lenient(root)))
}

pub(crate) fn resolved_alias(vibe_home: &Path, skill_id: &str, alias: &str) -> Option<i64> {
    CacheStore::new(vibe_home)
        .read_section(RESOLVED_SECTION)
        .get(&resolved_key(skill_id, alias))?
        .as_integer()
}

pub(crate) fn record_resolved(vibe_home: &Path, resolved: &[(String, String, i64)]) {
    if resolved.is_empty() {
        return;
    }
    let section = resolved
        .iter()
        .map(|(skill_id, alias, version)| {
            (
                resolved_key(skill_id, alias),
                toml::Value::Integer(*version),
            )
        })
        .collect();
    CacheStore::new(vibe_home).write_section(RESOLVED_SECTION, section);
}

fn resolved_key(skill_id: &str, alias: &str) -> String {
    format!("{skill_id}@{alias}")
}
