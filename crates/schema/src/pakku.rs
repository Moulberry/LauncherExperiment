use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::loader::Loader;

/// `pakku-lock.json`
#[derive(Deserialize, Debug)]
pub struct PakkuLockJson {
    #[serde(default)]
    pub mc_versions: Vec<Arc<str>>,
    #[serde(default)]
    pub loaders: IndexMap<Arc<str>, Arc<str>>,
    #[serde(default)]
    pub projects: Vec<PakkuProject>,
    pub lockfile_version: u32,
}

/// `pakku.json`
#[derive(Deserialize, Debug, Default)]
#[serde(default)]
pub struct PakkuConfigJson {
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub author: Arc<str>,
    pub overrides: Vec<Arc<str>>,
    pub client_overrides: Vec<Arc<str>>,
    pub paths: IndexMap<Arc<str>, Arc<str>>,
    pub projects: IndexMap<Arc<str>, PakkuProjectConfig>,
    /// Only present when the pack is a fork of another pack
    pub parent: Option<serde::de::IgnoredAny>,
    pub export_server_side_projects_to_client: bool,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
pub struct PakkuProjectConfig {
    pub r#type: Option<PakkuProjectType>,
    pub side: Option<PakkuProjectSide>,
    pub subpath: Option<Arc<str>>,
    pub aliases: Option<Vec<Arc<str>>>,
    pub export: Option<bool>,
}

#[derive(Deserialize, Debug)]
pub struct PakkuProject {
    pub r#type: PakkuProjectType,
    #[serde(default)]
    pub side: Option<PakkuProjectSide>,
    /// Provider name -> slug
    #[serde(default)]
    pub slug: IndexMap<Arc<str>, Arc<str>>,
    /// Provider name -> name
    #[serde(default)]
    pub name: IndexMap<Arc<str>, Arc<str>>,
    /// Provider name -> id
    #[serde(default)]
    pub id: IndexMap<Arc<str>, Arc<str>>,
    #[serde(default)]
    pub subpath: Option<Arc<str>>,
    #[serde(default)]
    pub aliases: Option<Vec<Arc<str>>>,
    #[serde(default)]
    pub export: Option<bool>,
    #[serde(default)]
    pub files: Vec<PakkuProjectFile>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct PakkuProjectFile {
    /// Provider name
    pub r#type: Arc<str>,
    #[serde(default)]
    pub file_name: Arc<str>,
    /// Pakku stores this percent-decoded
    #[serde(default)]
    pub url: Option<Arc<str>>,
    #[serde(default)]
    pub id: Arc<str>,
    #[serde(default)]
    pub parent_id: Arc<str>,
    #[serde(default)]
    pub hashes: Option<IndexMap<Arc<str>, Arc<str>>>,
    #[serde(default)]
    pub size: usize,
    #[serde(default)]
    pub date_published: Option<DateTime<Utc>>,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PakkuProjectType {
    Mod,
    ResourcePack,
    DataPack,
    World,
    Shader,
}

impl PakkuProjectType {
    /// Key used by `paths` in `pakku.json`
    pub fn config_key(self) -> &'static str {
        match self {
            Self::Mod => "mods",
            Self::ResourcePack => "resource_packs",
            Self::DataPack => "data_packs",
            Self::World => "worlds",
            Self::Shader => "shader_packs",
        }
    }

    pub fn default_path(self) -> &'static str {
        match self {
            Self::Mod => "mods",
            Self::ResourcePack => "resourcepacks",
            Self::DataPack => "datapacks",
            Self::World => "saves",
            Self::Shader => "shaderpacks",
        }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PakkuProjectSide {
    Client,
    Server,
    Both,
}

/// `pandora.pakku.json`, written by Pandora when importing a Pakku modpack.
/// Everything specific to Pakku has already been resolved at this point.
#[derive(Serialize, Deserialize, Debug)]
pub struct PakkuIndexJson {
    pub name: Arc<str>,
    pub version: Arc<str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Arc<str>>,
    pub minecraft_version: Arc<str>,
    pub loader: Loader,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader_version: Option<Arc<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PakkuGithubOrigin>,
    pub files: Vec<PakkuIndexFile>,
}

/// Where a modpack was downloaded from, used to check for updates
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PakkuGithubOrigin {
    pub owner: Arc<str>,
    pub repo: Arc<str>,
    /// Branch, tag or commit. The default branch is used if this is `None`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<Arc<str>>,
    /// Folder of the modpack inside of the repository
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Arc<str>>,
    /// The commit that is installed
    pub commit: Arc<str>,
}

impl PakkuIndexJson {
    pub const FILE_NAME: &'static str = "pandora.pakku.json";
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PakkuIndexFile {
    /// Relative to `.minecraft`
    pub path: Arc<str>,
    pub sha1: Arc<str>,
    pub size: usize,
    pub source: PakkuIndexSource,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PakkuIndexSource {
    Url(Arc<str>),
    /// Resolved through the CurseForge API, so that the author's distribution setting is respected
    CurseforgeFile(u32),
}
