//! Import of Pakku modpacks (https://juraj-hrivnak.github.io/Pakku/).
//!
//! A Pakku modpack is a development folder, so it is resolved once while importing. The result is written
//! to a zip containing [`PakkuIndexJson`] and the overrides, which is then handled like any other modpack.

use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    modal_action::{ModalAction, ProgressTrackerFinishType},
    safe_path::SafePath,
};
use futures::StreamExt;
use rand::RngCore;
use rc_zip_sync::{ReadZip, rc_zip::EntryKind};
use regex::Regex;
use reqwest::StatusCode;
use rustc_hash::FxHashMap;
use schema::{
    loader::Loader,
    pakku::{
        PakkuConfigJson, PakkuGithubOrigin, PakkuIndexFile, PakkuIndexJson, PakkuIndexSource, PakkuLockJson,
        PakkuProject, PakkuProjectConfig, PakkuProjectFile, PakkuProjectSide, PakkuProjectType,
    },
};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use sha2::{Sha256, Sha512};
use walkdir::WalkDir;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::BackendState;

const LOCK_FILE: &str = "pakku-lock.json";
const CONFIG_FILE: &str = "pakku.json";
const ICON_FILE: &str = "icon.png";
const MANUAL_OVERRIDES: &str = ".pakku/overrides/";
const MANUAL_CLIENT_OVERRIDES: &str = ".pakku/client-overrides/";
const GIT_LFS_POINTER: &[u8] = b"version https://git-lfs.github.com/spec/";
const MAX_LOCK_FILE_VERSION: u32 = 2;

#[derive(thiserror::Error, Debug)]
pub enum PakkuError {
    #[error("Failed to perform I/O operation:\n{0}")]
    Io(#[from] std::io::Error),
    #[error("Failed to read zip:\n{0}")]
    ReadZip(#[from] rc_zip_sync::rc_zip::Error),
    #[error("Failed to write zip:\n{0}")]
    WriteZip(#[from] zip::result::ZipError),
    #[error("Not a Pakku modpack, unable to find pakku-lock.json")]
    MissingLockFile,
    #[error(
        "Found more than one Pakku modpack:\n{0}\nImport one of these folders instead. For GitHub, use the link to the folder"
    )]
    MultiplePacks(String),
    #[error("Unable to parse {0}:\n{1}")]
    InvalidJson(&'static str, serde_json::Error),
    #[error("Unsupported pakku-lock.json version {0}, the latest supported version is {MAX_LOCK_FILE_VERSION}")]
    UnsupportedVersion(u32),
    #[error(
        "Forked Pakku modpacks aren't supported.\nExport the modpack with Pakku and import the exported file instead"
    )]
    Fork,
    #[error("The modpack doesn't specify a Minecraft version")]
    MissingMinecraftVersion,
    #[error("Unsupported mod loader: {0}")]
    UnsupportedLoader(String),
    #[error("The modpack has no downloadable file for {0}")]
    MissingFile(Arc<str>),
    #[error("The modpack has no download URL for {0}")]
    MissingUrl(Arc<str>),
    #[error("Invalid path in modpack: {0}")]
    InvalidPath(String),
    #[error("Invalid override pattern in pakku.json: {0}")]
    InvalidGlob(Arc<str>),
    #[error("Unable to verify {0}, because the modpack has no usable hash for it")]
    Unverifiable(Arc<str>),
    #[error("Downloaded file has the wrong hash: {0}")]
    WrongHash(Arc<str>),
    #[error("Failed to download {0}:\n{1}")]
    Download(Arc<str>, reqwest::Error),
    #[error("{0} is stored using Git LFS, which isn't supported")]
    GitLfs(String),
    #[error("Not a link to a GitHub repository: {0}")]
    InvalidGithubLink(Arc<str>),
    #[error("Unable to find the repository, branch or folder on GitHub")]
    GithubNotFound,
    #[error("Too many requests to GitHub, try again later")]
    GithubRateLimit,
    #[error("Failed to connect to GitHub:\n{0}")]
    Github(reqwest::Error),
    #[error("Cancelled")]
    Cancelled,
}

struct PackFile {
    path: SafePath,
    file_name: Arc<str>,
    sha1: Option<[u8; 20]>,
    sha256: Option<Arc<str>>,
    sha512: Option<Arc<str>>,
    size: usize,
    source: PakkuIndexSource,
}

/// A Pakku modpack that has been resolved for use on the client
pub struct PakkuPack {
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub author: Option<Arc<str>>,
    pub minecraft_version: Arc<str>,
    pub loader: Loader,
    pub loader_version: Option<Arc<str>>,
    pub origin: Option<PakkuGithubOrigin>,
    files: Vec<PackFile>,
    overrides: BTreeMap<SafePath, Vec<u8>>,
    icon: Option<Vec<u8>>,
}

impl PakkuPack {
    /// Reads a modpack from either a folder or a zip
    pub fn read(path: &Path) -> Result<Self, PakkuError> {
        if path.is_dir() {
            Self::read_folder(path)
        } else {
            let fallback_name = path.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default();
            Self::read_zip(&std::fs::File::open(path)?, None, &fallback_name)
        }
    }

    /// Reads a modpack from a zip that was downloaded using [`archive_url`]
    fn read_github(path: &Path, origin: PakkuGithubOrigin) -> Result<Self, PakkuError> {
        let mut pack = Self::read_zip(&std::fs::File::open(path)?, origin.path.as_deref(), &origin.repo)?;
        pack.origin = Some(origin);
        Ok(pack)
    }

    fn read_folder(root: &Path) -> Result<Self, PakkuError> {
        if !root.join(LOCK_FILE).is_file() {
            return Err(PakkuError::MissingLockFile);
        }

        let mut paths = Vec::new();
        let walker = WalkDir::new(root).into_iter().filter_entry(|entry| entry.file_name() != ".git");
        for entry in walker {
            let entry = entry.map_err(std::io::Error::from)?;
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(components) =
                entry.path().strip_prefix(root).ok().and_then(|relative| {
                    relative.iter().map(|component| component.to_str()).collect::<Option<Vec<_>>>()
                })
            else {
                log::warn!("Skipping file with invalid name: {:?}", entry.path());
                continue;
            };
            paths.push(components.join("/"));
        }

        let fallback_name = root.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();
        Self::resolve(&paths, &|path| Ok(std::fs::read(root.join(path))?), &fallback_name)
    }

    /// `repository_path` is relative to the folder named after the repository
    fn read_zip<R: ReadZip>(file: &R, repository_path: Option<&str>, fallback_name: &str) -> Result<Self, PakkuError> {
        let archive = file.read_zip()?;

        // Zips downloaded from git hosts contain a folder named after the repository, and the modpack
        // itself might also be in a subfolder of the repository
        let mut roots = Vec::new();
        for entry in archive.entries() {
            if entry.kind() == EntryKind::File
                && let Some(root) = entry.name.strip_suffix(LOCK_FILE)
                && (root.is_empty() || root.ends_with('/'))
                && repository_path
                    .is_none_or(|path| root.split_once('/').and_then(|(_, root)| root.strip_suffix('/')) == Some(path))
            {
                roots.push(root.to_string());
            }
        }
        let depth = |root: &str| root.matches('/').count();
        let min_depth = roots.iter().map(|root| depth(root)).min().ok_or(PakkuError::MissingLockFile)?;
        roots.retain(|root| depth(root) == min_depth);
        let root = match roots.as_slice() {
            [root] => root,
            _ => return Err(PakkuError::MultiplePacks(roots.join("\n"))),
        };

        let mut entries = FxHashMap::default();
        let mut paths = Vec::new();
        for entry in archive.entries() {
            if entry.kind() == EntryKind::File
                && let Some(path) = entry.name.strip_prefix(root)
                && !path.starts_with(".git/")
            {
                paths.push(path.to_string());
                entries.insert(path.to_string(), entry);
            }
        }

        let read = |path: &str| match entries.get(path) {
            Some(entry) => Ok(entry.bytes()?),
            None => Err(std::io::Error::from(std::io::ErrorKind::NotFound).into()),
        };
        Self::resolve(&paths, &read, fallback_name)
    }

    fn resolve(
        paths: &[String],
        read: &dyn Fn(&str) -> Result<Vec<u8>, PakkuError>,
        fallback_name: &str,
    ) -> Result<Self, PakkuError> {
        let has_file = |name: &str| paths.iter().any(|path| path == name);

        let lock: PakkuLockJson =
            serde_json::from_slice(&read(LOCK_FILE)?).map_err(|e| PakkuError::InvalidJson(LOCK_FILE, e))?;
        let config: PakkuConfigJson = if has_file(CONFIG_FILE) {
            serde_json::from_slice(&read(CONFIG_FILE)?).map_err(|e| PakkuError::InvalidJson(CONFIG_FILE, e))?
        } else {
            PakkuConfigJson::default()
        };

        if lock.lockfile_version > MAX_LOCK_FILE_VERSION {
            return Err(PakkuError::UnsupportedVersion(lock.lockfile_version));
        }
        if config.parent.is_some() {
            return Err(PakkuError::Fork);
        }

        let minecraft_version = lock.mc_versions.first().cloned().ok_or(PakkuError::MissingMinecraftVersion)?;
        let (loader, loader_version) = resolve_loader(&lock)?;

        let mut overrides = BTreeMap::new();
        for (path, source) in resolve_overrides(paths, &config)? {
            let bytes = read(source)?;
            if bytes.starts_with(GIT_LFS_POINTER) {
                return Err(PakkuError::GitLfs(source.to_string()));
            }
            overrides.insert(path, bytes);
        }

        let mut files: Vec<PackFile> = Vec::new();
        for file in resolve_projects(&lock, &config)? {
            // An override replaces a project's file
            if !overrides.contains_key(&file.path) && !files.iter().any(|other| other.path == file.path) {
                files.push(file);
            }
        }

        let name = [&*config.name, fallback_name, "Pakku Modpack"]
            .into_iter()
            .map(str::trim)
            .find(|name| !name.is_empty())
            .unwrap()
            .into();

        Ok(Self {
            name,
            version: config.version,
            author: Some(config.author).filter(|author| !author.trim().is_empty()),
            minecraft_version,
            loader,
            loader_version,
            origin: None,
            files,
            overrides,
            icon: if has_file(ICON_FILE) {
                Some(read(ICON_FILE)?)
            } else {
                None
            },
        })
    }

    /// Filename used for the modpack in the mods folder
    pub fn filename(&self) -> Option<SafePath> {
        SafePath::new(&format!("{}.zip", sanitize_filename::sanitize(&*self.name)))
    }

    /// Writes the zip that is installed into the instance.
    /// The same modpack always results in the same bytes, since content is identified by hash.
    pub fn write(self) -> Result<Vec<u8>, PakkuError> {
        let mut files = Vec::with_capacity(self.files.len());
        for file in self.files {
            files.push(PakkuIndexFile {
                path: file.path.as_str().into(),
                sha1: hex::encode(file.sha1.ok_or(PakkuError::Unverifiable(file.file_name))?).into(),
                size: file.size,
                source: file.source,
            });
        }
        let index = PakkuIndexJson {
            name: self.name,
            version: self.version,
            author: self.author,
            minecraft_version: self.minecraft_version,
            loader: self.loader,
            loader_version: self.loader_version,
            origin: self.origin,
            files,
        };
        let index = serde_json::to_vec_pretty(&index).map_err(std::io::Error::from)?;

        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default());

        zip.start_file(PakkuIndexJson::FILE_NAME, options)?;
        zip.write_all(&index)?;
        if let Some(icon) = &self.icon {
            zip.start_file(ICON_FILE, options)?;
            zip.write_all(icon)?;
        }
        for (path, bytes) in &self.overrides {
            zip.start_file(format!("overrides/{}", path.as_str()), options)?;
            zip.write_all(bytes)?;
        }

        Ok(zip.finish()?.into_inner())
    }
}

fn resolve_loader(lock: &PakkuLockJson) -> Result<(Loader, Option<Arc<str>>), PakkuError> {
    if lock.loaders.is_empty() {
        return Ok((Loader::Vanilla, None));
    }
    for (name, version) in &lock.loaders {
        if let Some(loader) = Loader::from_name(&name.to_ascii_lowercase()) {
            let version = Some(version.clone()).filter(|v| loader != Loader::Vanilla && !v.trim().is_empty());
            return Ok((loader, version));
        }
    }
    let names: Vec<&str> = lock.loaders.keys().map(|name| &**name).collect();
    Err(PakkuError::UnsupportedLoader(names.join(", ")))
}

fn resolve_projects(lock: &PakkuLockJson, config: &PakkuConfigJson) -> Result<Vec<PackFile>, PakkuError> {
    // Version 1 modpacks predate the option, Pakku enables it when migrating them
    let include_server_side = config.export_server_side_projects_to_client || lock.lockfile_version < 2;

    let mut files = Vec::new();
    for project in &lock.projects {
        let project_config = merge_project_config(project, config);

        if project_config.export == Some(false) {
            continue;
        }

        let project_type = project_config.r#type.unwrap_or(project.r#type);
        let server_side = match project_type {
            PakkuProjectType::Mod | PakkuProjectType::DataPack => project_config.side == Some(PakkuProjectSide::Server),
            PakkuProjectType::World => true,
            PakkuProjectType::ResourcePack | PakkuProjectType::Shader => false,
        };
        if server_side && !include_server_side {
            continue;
        }

        let folder = config
            .paths
            .get(project_type.config_key())
            .and_then(|path| SafePath::new(path))
            .unwrap_or_else(|| SafePath::new(project_type.default_path()).unwrap());
        let folder = match &project_config.subpath {
            Some(subpath) => {
                folder.join(&SafePath::new(subpath).ok_or_else(|| PakkuError::InvalidPath(subpath.to_string()))?)
            },
            None => folder,
        };

        files.push(resolve_file(project, &folder)?);
    }
    Ok(files)
}

/// Combines the project's properties in the lock file with every matching entry in the config
fn merge_project_config(project: &PakkuProject, config: &PakkuConfigJson) -> PakkuProjectConfig {
    let mut merged = PakkuProjectConfig {
        r#type: Some(project.r#type),
        side: project.side,
        subpath: project.subpath.clone(),
        aliases: project.aliases.clone(),
        export: project.export,
    };

    let filter_name = |name: &str| -> String { name.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect() };

    for (key, entry) in &config.projects {
        let matches = project.slug.values().any(|slug| slug == key)
            || project.id.values().any(|id| id == key)
            || project.name.values().any(|name| filter_name(name) == filter_name(key))
            || merged.aliases.as_ref().is_some_and(|aliases| aliases.contains(key));
        if !matches {
            continue;
        }

        merged.r#type = entry.r#type.or(merged.r#type);
        merged.side = entry.side.or(merged.side);
        merged.subpath = entry.subpath.clone().or(merged.subpath);
        merged.aliases = entry.aliases.clone().or(merged.aliases);
        merged.export = entry.export.or(merged.export);
    }

    merged
}

fn resolve_file(project: &PakkuProject, folder: &SafePath) -> Result<PackFile, PakkuError> {
    // Pakku uses the newest file regardless of provider, and the first one if there are multiple
    let mut newest: Option<&PakkuProjectFile> = None;
    for file in &project.files {
        if matches!(&*file.r#type, "curseforge" | "modrinth" | "github")
            && newest.is_none_or(|newest| file.date_published > newest.date_published)
        {
            newest = Some(file);
        }
    }
    let Some(file) = newest else {
        let name = project.name.values().chain(project.slug.values()).next().cloned();
        return Err(PakkuError::MissingFile(name.unwrap_or_else(|| "unknown project".into())));
    };

    let hash = |file: &PakkuProjectFile, algorithm: &str| file.hashes.as_ref()?.get(algorithm).cloned();
    let sha1 = hash(file, "sha1");

    let source = if &*file.r#type == "curseforge" {
        // Pakku makes up a URL if the author has disabled third party downloads, so the URL can't be trusted.
        // If the exact same file is on Modrinth we can use that instead of asking CurseForge.
        let modrinth_url = project
            .files
            .iter()
            .filter(|other| &*other.r#type == "modrinth" && sha1.is_some() && hash(other, "sha1") == sha1)
            .find_map(|other| other.url.as_deref());
        if let Some(url) = modrinth_url {
            PakkuIndexSource::Url(encode_url(url))
        } else {
            let file_id = file.id.parse().map_err(|_| PakkuError::MissingUrl(file.file_name.clone()))?;
            PakkuIndexSource::CurseforgeFile(file_id)
        }
    } else {
        let url = file.url.as_deref().ok_or_else(|| PakkuError::MissingUrl(file.file_name.clone()))?;
        PakkuIndexSource::Url(encode_url(url))
    };

    let path = SafePath::new(&file.file_name)
        .filter(|_| !file.file_name.contains(['/', '\\']))
        .ok_or_else(|| PakkuError::InvalidPath(file.file_name.to_string()))?;

    Ok(PackFile {
        path: folder.join(&path),
        file_name: file.file_name.clone(),
        sha1: sha1.and_then(|sha1| {
            let mut bytes = [0_u8; 20];
            hex::decode_to_slice(&*sha1, &mut bytes).ok()?;
            Some(bytes)
        }),
        sha256: hash(file, "sha256"),
        sha512: hash(file, "sha512"),
        size: file.size,
        source,
    })
}

/// Reverses the percent-decoding that Pakku does on URLs
fn encode_url(raw: &str) -> Arc<str> {
    let is_encoded = raw
        .as_bytes()
        .windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit());
    if !is_encoded
        && let Some(path_start) = raw.find("://").and_then(|i| Some(i + 3 + raw[i + 3..].find('/')?))
        && let Ok(mut url) = url::Url::parse(&raw[..path_start])
    {
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.clear().extend(raw[path_start + 1..].split('/'));
        }
        return url.as_str().into();
    }
    raw.into()
}

/// Returns the overrides used by the client, as pairs of (path in .minecraft, path in modpack)
fn resolve_overrides<'a>(
    paths: &'a [String],
    config: &PakkuConfigJson,
) -> Result<BTreeMap<SafePath, &'a str>, PakkuError> {
    let common = OverrideGlobs::new(&config.overrides)?;
    let client = OverrideGlobs::new(&config.client_overrides)?;

    let mut overrides = BTreeMap::new();
    let mut insert = |path: &str, source: &'a str| {
        if let Some(path) = SafePath::new(path) {
            overrides.insert(path, source);
        } else {
            log::warn!("Skipping override because of invalid path: {path}");
        }
    };

    for path in paths {
        if !path.starts_with(".pakku/") && (common.matches(path) || client.matches(path)) {
            insert(path, path);
        }
    }
    // Later ones have priority
    for prefix in [MANUAL_OVERRIDES, MANUAL_CLIENT_OVERRIDES] {
        for path in paths {
            if let Some(relative) = path.strip_prefix(prefix) {
                insert(relative, path);
            }
        }
    }

    Ok(overrides)
}

struct OverrideGlobs(Vec<(Regex, bool)>);

impl OverrideGlobs {
    fn new(globs: &[Arc<str>]) -> Result<Self, PakkuError> {
        let mut patterns = Vec::with_capacity(globs.len());
        for glob in globs {
            let (pattern, include) = match glob.strip_prefix('!') {
                Some(pattern) => (pattern, false),
                None => (&**glob, true),
            };
            let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
            let pattern = pattern.strip_suffix('/').unwrap_or(pattern);
            let regex = glob_to_regex(pattern).ok_or_else(|| PakkuError::InvalidGlob(glob.clone()))?;
            patterns.push((regex, include));
        }
        Ok(Self(patterns))
    }

    /// A pattern that matches a folder applies to everything inside of it. The deepest match wins, and
    /// the last pattern wins if there are multiple for the same folder or file.
    fn matches(&self, path: &str) -> bool {
        let mut end = path.len();
        loop {
            if let Some((_, include)) = self.0.iter().rev().find(|(regex, _)| regex.is_match(&path[..end])) {
                return *include;
            }
            let Some(parent) = path[..end].rfind('/') else {
                return false;
            };
            end = parent;
        }
    }
}

/// Converts a glob using the syntax of Java's `FileSystem.getPathMatcher`, which is what Pakku uses.
/// Notably `**` crosses folders even if it isn't a whole path component.
fn glob_to_regex(glob: &str) -> Option<Regex> {
    let mut regex = String::from("(?s)^(?:");
    let mut in_group = false;
    let mut chars = glob.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\\' => regex.push_str(&regex::escape(&chars.next()?.to_string())),
            '*' => {
                if chars.next_if_eq(&'*').is_some() {
                    regex.push_str(".*");
                } else {
                    regex.push_str("[^/]*");
                }
            },
            '?' => regex.push_str("[^/]"),
            '[' => {
                regex.push_str("[[^/]&&[");
                if chars.next_if_eq(&'!').is_some() {
                    regex.push('^');
                }
                let mut is_empty = true;
                loop {
                    match chars.next()? {
                        ']' if !is_empty => break,
                        '/' => return None,
                        // Only a range if it's between two characters
                        '-' if !is_empty && chars.peek() != Some(&']') => regex.push('-'),
                        c => regex.push_str(&escape_in_class(c)),
                    }
                    is_empty = false;
                }
                regex.push_str("]]");
            },
            '{' if in_group => return None,
            '{' => {
                in_group = true;
                regex.push_str("(?:");
            },
            '}' if in_group => {
                in_group = false;
                regex.push(')');
            },
            ',' if in_group => regex.push('|'),
            c => regex.push_str(&regex::escape(&c.to_string())),
        }
    }
    if in_group {
        return None;
    }

    regex.push_str(")$");
    Regex::new(&regex).ok()
}

fn escape_in_class(c: char) -> String {
    if c.is_ascii_punctuation() {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

/// Checks a file without a known sha1 against the other hashes in the lock file, returning the sha1
fn verify_and_hash(file: &PackFile, bytes: &[u8]) -> Result<[u8; 20], PakkuError> {
    let mut verified = false;
    if let Some(expected) = &file.sha512 {
        if !hex::encode(Sha512::digest(bytes)).eq_ignore_ascii_case(expected) {
            return Err(PakkuError::WrongHash(file.file_name.clone()));
        }
        verified = true;
    }
    if let Some(expected) = &file.sha256 {
        if !hex::encode(Sha256::digest(bytes)).eq_ignore_ascii_case(expected) {
            return Err(PakkuError::WrongHash(file.file_name.clone()));
        }
        verified = true;
    }

    // Older GitHub releases don't have hashes. Like Pakku, rely on HTTPS in that case
    let is_https = matches!(&file.source, PakkuIndexSource::Url(url) if url.starts_with("https://"));
    if !verified && !is_https {
        return Err(PakkuError::Unverifiable(file.file_name.clone()));
    }

    Ok(Sha1::digest(bytes).into())
}

struct GithubLink {
    owner: Arc<str>,
    repo: Arc<str>,
    /// Everything after `/tree/`. This is a branch followed by a path, but either can contain slashes
    tree: Vec<String>,
}

impl GithubLink {
    fn parse(link: &str) -> Option<Self> {
        let link = link.trim();
        let url = match url::Url::parse(link) {
            Ok(url) => url,
            Err(url::ParseError::RelativeUrlWithoutBase) => url::Url::parse(&format!("https://{link}")).ok()?,
            Err(_) => return None,
        };
        if !matches!(url.scheme(), "http" | "https") || !matches!(url.host_str()?, "github.com" | "www.github.com") {
            return None;
        }

        let mut segments = url
            .path_segments()?
            .filter(|segment| !segment.is_empty())
            .map(|segment| urlencoding::decode(segment).ok().map(|segment| segment.into_owned()))
            .collect::<Option<Vec<_>>>()?
            .into_iter();

        let owner = segments.next()?;
        let repo = segments.next()?;
        let repo = repo.strip_suffix(".git").unwrap_or(&repo);
        if repo.is_empty() {
            return None;
        }

        let tree: Vec<String> = match segments.next().as_deref() {
            None => Vec::new(),
            Some("tree") if segments.len() > 0 => segments.collect(),
            Some(_) => return None,
        };

        Some(Self {
            owner: owner.into(),
            repo: repo.into(),
            tree,
        })
    }

    /// Every combination of (reference, path) that the link could be referring to
    fn candidates(&self) -> Vec<(Option<Arc<str>>, Option<Arc<str>>)> {
        if self.tree.is_empty() {
            return vec![(None, None)];
        }
        (1..=self.tree.len())
            .map(|split| {
                let (reference, path) = self.tree.split_at(split);
                let path = (!path.is_empty()).then(|| path.join("/").into());
                (Some(reference.join("/").into()), path)
            })
            .collect()
    }
}

fn commits_url(owner: &str, repo: &str, reference: Option<&str>, path: Option<&str>) -> url::Url {
    let mut url = url::Url::parse("https://api.github.com/repos").unwrap();
    url.path_segments_mut().unwrap().extend([owner, repo, "commits"]);
    let mut query = url.query_pairs_mut();
    query.append_pair("per_page", "1");
    if let Some(reference) = reference {
        query.append_pair("sha", reference);
    }
    if let Some(path) = path {
        query.append_pair("path", path);
    }
    drop(query);
    url
}

fn archive_url(origin: &PakkuGithubOrigin) -> url::Url {
    let mut url = url::Url::parse("https://codeload.github.com").unwrap();
    url.path_segments_mut()
        .unwrap()
        .extend([&*origin.owner, &*origin.repo, "zip", &*origin.commit]);
    url
}

fn github_status_error(status: StatusCode) -> Option<PakkuError> {
    match status {
        // No repository, empty repository, no reference
        StatusCode::NOT_FOUND | StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => {
            Some(PakkuError::GithubNotFound)
        },
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => Some(PakkuError::GithubRateLimit),
        _ => None,
    }
}

fn check_github_response(response: reqwest::Response) -> Result<reqwest::Response, PakkuError> {
    match github_status_error(response.status()) {
        Some(error) => Err(error),
        None => response.error_for_status().map_err(PakkuError::Github),
    }
}

impl BackendState {
    /// Finds the modpack that a link to GitHub refers to
    pub async fn find_pakku_origin(&self, link: &str) -> Result<PakkuGithubOrigin, PakkuError> {
        let parsed = GithubLink::parse(link).ok_or_else(|| PakkuError::InvalidGithubLink(link.into()))?;

        for (reference, path) in parsed.candidates() {
            match self
                .find_latest_pakku_commit(&parsed.owner, &parsed.repo, reference.as_deref(), path.as_deref())
                .await
            {
                Ok(commit) => {
                    return Ok(PakkuGithubOrigin {
                        owner: parsed.owner,
                        repo: parsed.repo,
                        reference,
                        path,
                        commit,
                    });
                },
                Err(PakkuError::GithubNotFound) => {},
                Err(error) => return Err(error),
            }
        }

        Err(PakkuError::GithubNotFound)
    }

    /// Finds the latest commit that changed something in `path`
    pub async fn find_latest_pakku_commit(
        &self,
        owner: &str,
        repo: &str,
        reference: Option<&str>,
        path: Option<&str>,
    ) -> Result<Arc<str>, PakkuError> {
        #[derive(Deserialize)]
        struct Commit {
            sha: Arc<str>,
        }

        let request = self.http_client_provider.redirecting().get(commits_url(owner, repo, reference, path));
        let response = check_github_response(request.send().await.map_err(PakkuError::Github)?)?;
        let commits: Vec<Commit> = response.json().await.map_err(PakkuError::Github)?;
        commits.into_iter().next().map(|commit| commit.sha).ok_or(PakkuError::GithubNotFound)
    }

    pub async fn download_pakku_pack(
        &self,
        origin: PakkuGithubOrigin,
        modal_action: &ModalAction,
    ) -> Result<PakkuPack, PakkuError> {
        let title = format!("Downloading {}/{}", origin.owner, origin.repo);
        let tracker = modal_action.push_tracker(title.as_str().into());

        let temp_path = self.directories.temp_dir.join(format!("pakku_{}.zip", rand::thread_rng().next_u64()));
        let _delete_temp = scopeguard::guard(temp_path.clone(), |path| _ = std::fs::remove_file(path));

        let result = async {
            let request = self.http_client_provider.redirecting().get(archive_url(&origin));
            let response = check_github_response(request.send().await.map_err(PakkuError::Github)?)?;

            // GitHub usually doesn't send the size, since it creates the zip while sending it
            tracker.set_total(response.content_length().unwrap_or(0) as usize);

            std::fs::create_dir_all(&self.directories.temp_dir)?;
            let mut file = std::fs::File::create(&temp_path)?;
            let mut stream = response.bytes_stream();
            let mut downloaded = 0;
            while let Some(chunk) = stream.next().await {
                if modal_action.has_requested_cancel() {
                    return Err(PakkuError::Cancelled);
                }
                let chunk = chunk.map_err(PakkuError::Github)?;
                file.write_all(&chunk)?;

                const MEGABYTE: usize = 1_000_000;
                let old_megabytes = downloaded / MEGABYTE;
                downloaded += chunk.len();
                if downloaded / MEGABYTE != old_megabytes {
                    tracker.set_title(format!("{title} ({} MB)", downloaded / MEGABYTE).into());
                }
                tracker.add_count(chunk.len());
            }
            Ok(())
        }
        .await;
        tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));
        result?;

        tokio::task::spawn_blocking(move || PakkuPack::read_github(&temp_path, origin))
            .await
            .unwrap()
    }

    /// Writes the modpack into the content library, returning the path
    pub async fn store_pakku_pack(
        &self,
        mut pack: PakkuPack,
        modal_action: &ModalAction,
    ) -> Result<PathBuf, PakkuError> {
        self.download_unhashed_pakku_files(&mut pack, modal_action).await?;
        if modal_action.has_requested_cancel() {
            return Err(PakkuError::Cancelled);
        }

        let content_library_dir = self.directories.content_library_dir.clone();
        tokio::task::spawn_blocking(move || {
            let bytes = pack.write()?;
            let hash = Sha1::digest(&bytes).into();
            let library_path = crate::fs::create_content_library_path(&content_library_dir, hash, Some("zip"));
            crate::fs::write_safe(&library_path, &bytes)?;
            Ok(library_path)
        })
        .await
        .unwrap()
    }

    /// Content is identified by sha1, but Pakku doesn't have it for files from GitHub.
    /// These files are downloaded now instead of when launching.
    async fn download_unhashed_pakku_files(
        &self,
        pack: &mut PakkuPack,
        modal_action: &ModalAction,
    ) -> Result<(), PakkuError> {
        let client = self.http_client_provider.redirecting();

        let tasks = pack.files.iter_mut().filter(|file| file.sha1.is_none()).map(|file| {
            let client = client.clone();
            async move {
                let PakkuIndexSource::Url(url) = &file.source else {
                    return Err(PakkuError::Unverifiable(file.file_name.clone()));
                };

                let _permit = self.content_install_semaphore.acquire().await.unwrap();
                if modal_action.has_requested_cancel() {
                    return Err(PakkuError::Cancelled);
                }

                let tracker = modal_action.push_tracker(format!("Downloading {}", file.file_name).into());
                tracker.set_total(1);
                let result = async { client.get(&**url).send().await?.error_for_status()?.bytes().await }.await;
                tracker.set_count(1);
                tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));
                let bytes = result.map_err(|err| PakkuError::Download(file.file_name.clone(), err))?;

                let sha1 = verify_and_hash(file, &bytes)?;
                let library_path = crate::fs::create_content_library_path(
                    &self.directories.content_library_dir,
                    sha1,
                    file.path.extension(),
                );
                tokio::task::spawn_blocking({
                    let bytes = bytes.clone();
                    move || crate::fs::write_safe(&library_path, &bytes)
                })
                .await
                .unwrap()?;

                file.sha1 = Some(sha1);
                file.size = bytes.len();
                Ok(())
            }
        });

        futures::future::try_join_all(tasks).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
