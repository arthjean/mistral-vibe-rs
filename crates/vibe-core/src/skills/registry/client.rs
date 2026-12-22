use serde::de::DeserializeOwned;
use serde_json::Value;

use super::models::{
    ListSkillsResponse, ListVersionsResponse, RegistrySkillItem, SkillVersionInfo,
};

const MAX_PAGES: usize = 50;

const CATALOG_FIELDS: &str =
    "skillId,skill.skillName,skill.skillDescription,attributes,metadata,version";

#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct RegistrySkillsError {
    pub reason: String,
    pub status: Option<u16>,
}

impl RegistrySkillsError {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            status: None,
        }
    }

    fn with_status(reason: impl Into<String>, status: u16) -> Self {
        Self {
            reason: reason.into(),
            status: Some(status),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

pub trait RegistryTransport {
    fn get(
        &self,
        url: &str,
        params: &[(String, String)],
    ) -> impl Future<Output = Result<TransportResponse, String>> + Send;
}

#[derive(Debug)]
pub struct RegistrySkillsClient<T> {
    skills_url: String,
    transport: Option<T>,
}

impl<T: RegistryTransport> RegistrySkillsClient<T> {
    #[must_use]
    pub fn new(base_url: &str) -> Self {
        Self {
            skills_url: format!("{}/skills", base_url.trim_end_matches('/')),
            transport: None,
        }
    }

    pub fn open(&mut self, transport: T) {
        self.transport = Some(transport);
    }

    pub async fn list_catalog(
        &self,
        page_size: u32,
    ) -> Result<Vec<RegistrySkillItem>, RegistrySkillsError> {
        let mut items = Vec::new();
        let mut page_token = String::new();
        for _ in 0..MAX_PAGES {
            let mut params = vec![
                ("pageSize".to_owned(), page_size.to_string()),
                ("fields".to_owned(), CATALOG_FIELDS.to_owned()),
            ];
            if !page_token.is_empty() {
                params.push(("pageToken".to_owned(), page_token.clone()));
            }
            let payload = self.get_json(&self.skills_url, &params).await?;
            let page: ListSkillsResponse = parse(payload, "catalog")?;
            items.extend(page.data);
            if page.next_page_token.is_empty() {
                return Ok(items);
            }
            page_token = page.next_page_token;
        }
        Err(RegistrySkillsError::new(format!(
            "the catalog kept paging past the {MAX_PAGES}-page cap"
        )))
    }

    pub async fn list_versions(
        &self,
        skill_id: &str,
    ) -> Result<Vec<SkillVersionInfo>, RegistrySkillsError> {
        let url = format!("{}/{skill_id}/versions", self.skills_url);
        let payload = self.get_json(&url, &[]).await?;
        let parsed: ListVersionsResponse = parse(payload, "versions")?;
        let mut infos: Vec<SkillVersionInfo> = parsed
            .items
            .iter()
            .map(super::models::RegistryVersionRow::to_info)
            .collect();
        infos.sort_by_key(|info| std::cmp::Reverse(info.version));
        Ok(infos)
    }

    pub async fn get_skill(
        &self,
        skill_id: &str,
        version: Option<i64>,
        alias: Option<&str>,
    ) -> Result<RegistrySkillItem, RegistrySkillsError> {
        let mut params = Vec::new();
        if let Some(version) = version {
            params.push(("version".to_owned(), version.to_string()));
        } else if let Some(alias) = alias {
            params.push(("alias".to_owned(), alias.to_owned()));
        }
        let url = format!("{}/{skill_id}", self.skills_url);
        let payload = self.get_json(&url, &params).await?;
        parse(payload, "skill")
    }

    async fn get_json(
        &self,
        url: &str,
        params: &[(String, String)],
    ) -> Result<Value, RegistrySkillsError> {
        let Some(transport) = &self.transport else {
            return Err(RegistrySkillsError::new(
                "the client was used before a transport was opened",
            ));
        };
        let response = transport.get(url, params).await.map_err(|reason| {
            RegistrySkillsError::new(format!("the request could not be completed: {reason}"))
        })?;
        match response.status {
            401 | 403 => {
                return Err(RegistrySkillsError::with_status(
                    format!("unauthorized ({})", response.status),
                    response.status,
                ));
            }
            404 => return Err(RegistrySkillsError::with_status("not found (404)", 404)),
            status if !(200..300).contains(&status) => {
                return Err(RegistrySkillsError::with_status(
                    format!("unexpected status {status}"),
                    status,
                ));
            }
            _ => {}
        }
        serde_json::from_slice(&response.body)
            .map_err(|_| RegistrySkillsError::new("the response body is not valid JSON"))
    }
}

fn parse<M: DeserializeOwned>(payload: Value, what: &str) -> Result<M, RegistrySkillsError> {
    serde_json::from_value(payload).map_err(|_| {
        RegistrySkillsError::new(format!("the {what} response does not match its model"))
    })
}
