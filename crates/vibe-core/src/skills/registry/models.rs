use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;

const MAX_NAME_LEN: usize = 64;

#[must_use]
pub fn sanitize_skill_name(raw: &str) -> Option<String> {
    let mut collapsed = String::new();
    let mut pending_hyphen = false;
    for character in raw.trim().chars().flat_map(char::to_lowercase) {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            if pending_hyphen && !collapsed.is_empty() {
                collapsed.push('-');
            }
            pending_hyphen = false;
            collapsed.push(character);
        } else {
            pending_hyphen = true;
        }
    }
    collapsed.truncate(MAX_NAME_LEN);
    let trimmed = collapsed.trim_end_matches('-');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryAssetContent {
    #[serde(default, alias = "text_content")]
    pub text_content: Option<String>,
    #[serde(default, alias = "raw_content")]
    pub raw_content: Option<String>,
    #[serde(default, alias = "is_executable")]
    pub is_executable: bool,
}

impl RegistryAssetContent {
    #[must_use]
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        if let Some(text) = &self.text_content {
            return Some(text.clone().into_bytes());
        }
        if let Some(raw) = &self.raw_content {
            return BASE64.decode(raw).ok();
        }
        None
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrySkillPayload {
    #[serde(default, alias = "skill_name")]
    pub skill_name: String,
    #[serde(default, alias = "skill_description")]
    pub skill_description: String,
    #[serde(default, alias = "skill_body")]
    pub skill_body: String,
    #[serde(default, alias = "skill_assets")]
    pub skill_assets: std::collections::BTreeMap<String, RegistryAssetContent>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryAttributes {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryMetadata {
    #[serde(default)]
    pub name: String,
    #[serde(default, alias = "latest_version")]
    pub latest_version: i64,
    #[serde(default, alias = "sharing_scope")]
    pub sharing_scope: String,
    #[serde(default, alias = "created_at")]
    pub created_at: String,
    #[serde(default, alias = "last_modified_at")]
    pub last_modified_at: String,
    #[serde(default, alias = "created_by")]
    pub created_by: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryVersionMetadata {
    #[serde(default, alias = "created_at")]
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryVersionAttributes {
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrySkillItem {
    #[serde(default, alias = "skill_id")]
    pub skill_id: String,
    #[serde(default)]
    pub skill: RegistrySkillPayload,
    #[serde(default)]
    pub attributes: RegistryAttributes,
    #[serde(default)]
    pub metadata: RegistryMetadata,
    #[serde(default)]
    pub version: i64,
    #[serde(default, alias = "version_metadata")]
    pub version_metadata: RegistryVersionMetadata,
    #[serde(default, alias = "version_attributes")]
    pub version_attributes: RegistryVersionAttributes,
}

impl RegistrySkillItem {
    #[must_use]
    pub fn resolved_name(&self) -> Option<String> {
        for candidate in [
            &self.metadata.name,
            &self.skill.skill_name,
            &self.attributes.title,
        ] {
            if let Some(name) = sanitize_skill_name(candidate) {
                return Some(name);
            }
        }
        if self.skill_id.is_empty() {
            return None;
        }
        sanitize_skill_name(&format!("skill-{}", self.skill_id.replace('-', "")))
    }

    #[must_use]
    pub fn resolved_description(&self) -> String {
        let payload = self.skill.skill_description.trim();
        if !payload.is_empty() {
            return payload.to_owned();
        }
        if let Some(description) = &self.attributes.description {
            let trimmed = description.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        String::new()
    }

    #[must_use]
    pub fn latest_version(&self) -> i64 {
        if self.metadata.latest_version != 0 {
            self.metadata.latest_version
        } else {
            self.version
        }
    }

    #[must_use]
    pub fn newest_version(&self) -> i64 {
        if self.metadata.latest_version > 0 {
            self.metadata.latest_version
        } else {
            self.version
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSkillsResponse {
    #[serde(default)]
    pub data: Vec<RegistrySkillItem>,
    #[serde(default, alias = "next_page_token")]
    pub next_page_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillVersionInfo {
    pub version: i64,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryVersionRow {
    pub version: i64,
    #[serde(default, alias = "version_attributes")]
    pub version_attributes: RegistryVersionAttributes,
}

impl RegistryVersionRow {
    #[must_use]
    pub fn to_info(&self) -> SkillVersionInfo {
        SkillVersionInfo {
            version: self.version,
            aliases: self.version_attributes.aliases.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListVersionsResponse {
    #[serde(default)]
    pub items: Vec<RegistryVersionRow>,
}
