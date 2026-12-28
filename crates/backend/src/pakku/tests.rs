use bridge::instance::{ContentType, ModpackFile, ModpackFileSource};
use serde_json::{Value, json};

use super::*;
use crate::mod_metadata::ModMetadataManager;

const SHA1_A: &str = "c2757db9c8b124c6def1f384e6b412e4ce70a5b5";
const SHA1_B: &str = "0000000000000000000000000000000000000001";

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pandora-pakku-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        _ = std::fs::remove_dir_all(&self.0);
    }
}

fn file(provider: &str, name: &str, sha1: &str, date: &str) -> Value {
    json!({
        "type": provider,
        "file_name": name,
        "url": format!("https://example.com/{provider}/{name}"),
        "id": "5814089",
        "parent_id": "1121489",
        "hashes": { "sha1": sha1 },
        "size": 10,
        "date_published": date,
    })
}

fn project(slug: &str, properties: Value, files: Vec<Value>) -> Value {
    let mut project = json!({
        "type": "MOD",
        "slug": { "modrinth": slug },
        "name": { "modrinth": format!("{slug} Name") },
        "id": { "modrinth": format!("{slug}-id") },
        "files": files,
    });
    project.as_object_mut().unwrap().extend(properties.as_object().unwrap().clone());
    project
}

fn simple_project(slug: &str, properties: Value) -> Value {
    project(
        slug,
        properties,
        vec![file("modrinth", &format!("{slug}.jar"), SHA1_A, "2024-10-15T12:06:26Z")],
    )
}

fn lock(projects: Vec<Value>) -> Value {
    json!({
        "target": "multiplatform",
        "mc_versions": ["1.20.1"],
        "loaders": { "forge": "47.4.10" },
        "projects": projects,
        "lockfile_version": 2,
    })
}

fn resolve(lock: Value, config: Value, extra: &[&str]) -> Result<PakkuPack, PakkuError> {
    let mut files: FxHashMap<String, Vec<u8>> =
        extra.iter().map(|path| (path.to_string(), path.as_bytes().to_vec())).collect();
    files.insert(LOCK_FILE.into(), lock.to_string().into_bytes());
    files.insert(CONFIG_FILE.into(), config.to_string().into_bytes());
    let paths: Vec<String> = files.keys().cloned().collect();
    PakkuPack::resolve(&paths, &|path| Ok(files[path].clone()), "fallback")
}

fn file_paths(pack: &PakkuPack) -> Vec<&str> {
    pack.files.iter().map(|file| file.path.as_str()).collect()
}

fn override_paths(pack: &PakkuPack) -> Vec<&str> {
    pack.overrides.keys().map(|path| path.as_str()).collect()
}

fn make_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn reads_pack_properties() {
    let pack = resolve(lock(vec![]), json!({ "name": "Pack", "version": "1.0", "author": "Someone" }), &[]).unwrap();
    assert_eq!(&*pack.name, "Pack");
    assert_eq!(pack.author.as_deref(), Some("Someone"));
    assert_eq!(&*pack.minecraft_version, "1.20.1");
    assert_eq!(pack.loader, Loader::Forge);
    assert_eq!(pack.loader_version.as_deref(), Some("47.4.10"));

    let pack = resolve(lock(vec![]), json!({ "name": " " }), &[]).unwrap();
    assert_eq!(&*pack.name, "fallback");
    assert_eq!(pack.author, None);
}

#[test]
fn rejects_unsupported_packs() {
    let with = |key: &str, value: Value| {
        let mut lock = lock(vec![]);
        lock[key] = value;
        resolve(lock, json!({}), &[]).err()
    };
    assert!(matches!(
        with("loaders", json!({ "quilt": "0.20" })),
        Some(PakkuError::UnsupportedLoader(_))
    ));
    assert!(matches!(with("lockfile_version", json!(3)), Some(PakkuError::UnsupportedVersion(3))));
    assert!(matches!(with("mc_versions", json!([])), Some(PakkuError::MissingMinecraftVersion)));

    let fork = json!({ "parent": { "type": "git", "id": "https://github.com/a/b" } });
    assert!(matches!(resolve(lock(vec![]), fork, &[]).err(), Some(PakkuError::Fork)));

    let no_files = lock(vec![project("a", json!({}), vec![])]);
    assert!(matches!(resolve(no_files, json!({}), &[]).err(), Some(PakkuError::MissingFile(_))));
}

#[test]
fn uses_newest_file_of_any_provider() {
    let old = "2024-10-15T12:06:26.817Z";
    let new = "2024-10-16T12:06:26Z";
    let pack = resolve(
        lock(vec![
            project(
                "a",
                json!({}),
                vec![
                    file("curseforge", "a-1.jar", SHA1_A, old),
                    file("modrinth", "a-2.jar", SHA1_B, new),
                ],
            ),
            project(
                "b",
                json!({}),
                vec![
                    file("modrinth", "b-1.jar", SHA1_B, old),
                    file("curseforge", "b-2.jar", SHA1_A, new),
                ],
            ),
        ]),
        json!({}),
        &[],
    )
    .unwrap();

    assert_eq!(file_paths(&pack), ["mods/a-2.jar", "mods/b-2.jar"]);
    assert_eq!(pack.files[0].source, PakkuIndexSource::Url("https://example.com/modrinth/a-2.jar".into()));
    // The URL in the lock file isn't used for CurseForge
    assert_eq!(pack.files[1].source, PakkuIndexSource::CurseforgeFile(5814089));
}

#[test]
fn prefers_modrinth_url_for_identical_file() {
    let date = "2024-10-15T12:06:26Z";
    let files = vec![
        file("curseforge", "cf.jar", SHA1_A, date),
        file("modrinth", "mr.jar", SHA1_A, date),
    ];
    let pack = resolve(lock(vec![project("a", json!({}), files)]), json!({}), &[]).unwrap();

    assert_eq!(file_paths(&pack), ["mods/cf.jar"]);
    assert_eq!(pack.files[0].source, PakkuIndexSource::Url("https://example.com/modrinth/mr.jar".into()));
}

#[test]
fn skips_server_side_projects() {
    let projects = || {
        vec![
            simple_project("both", json!({ "side": "BOTH" })),
            simple_project("client", json!({ "side": "CLIENT" })),
            simple_project("server", json!({ "side": "SERVER" })),
            simple_project("none", json!({})),
        ]
    };
    let client_only = ["mods/both.jar", "mods/client.jar", "mods/none.jar"];
    let all = ["mods/both.jar", "mods/client.jar", "mods/server.jar", "mods/none.jar"];

    let pack = resolve(lock(projects()), json!({}), &[]).unwrap();
    assert_eq!(file_paths(&pack), client_only);

    let config = json!({ "export_server_side_projects_to_client": true });
    let pack = resolve(lock(projects()), config, &[]).unwrap();
    assert_eq!(file_paths(&pack), all);

    let mut old_lock = lock(projects());
    old_lock["lockfile_version"] = json!(1);
    let pack = resolve(old_lock, json!({}), &[]).unwrap();
    assert_eq!(file_paths(&pack), all);
}

#[test]
fn applies_config() {
    let pack = resolve(
        lock(vec![
            simple_project("by-slug", json!({})),
            simple_project("by-name", json!({})),
            simple_project("by-id", json!({})),
            simple_project("by-alias", json!({ "aliases": ["some-alias"] })),
            simple_project("data", json!({ "type": "DATA_PACK" })),
            simple_project("shader", json!({ "type": "SHADER" })),
            simple_project("texture", json!({ "type": "RESOURCE_PACK", "subpath": "a/b" })),
        ]),
        json!({
            "paths": { "data_packs": "./config/openloader/data", "shader_packs": "../escape" },
            "projects": {
                "by-slug": { "side": "SERVER" },
                "BY-NAMEname": { "export": false },
                "by-id-id": { "subpath": "nested" },
                "some-alias": { "type": "RESOURCE_PACK" },
            },
        }),
        &[],
    )
    .unwrap();

    assert_eq!(
        file_paths(&pack),
        [
            "mods/nested/by-id.jar",
            "resourcepacks/by-alias.jar",
            "config/openloader/data/data.jar",
            "shaderpacks/shader.jar",
            "resourcepacks/a/b/texture.jar",
        ]
    );
}

#[test]
fn rejects_unsafe_paths() {
    for name in ["../a.jar", "a/b.jar", "a\\b.jar", "", ".."] {
        let files = vec![file("modrinth", name, SHA1_A, "2024-10-15T12:06:26Z")];
        let result = resolve(lock(vec![project("a", json!({}), files)]), json!({}), &[]);
        assert!(matches!(result.err(), Some(PakkuError::InvalidPath(_))), "{name}");
    }
    let result = resolve(lock(vec![simple_project("a", json!({ "subpath": "../.." }))]), json!({}), &[]);
    assert!(matches!(result.err(), Some(PakkuError::InvalidPath(_))));
}

#[test]
fn resolves_overrides() {
    let config = json!({
        "overrides": ["config", "./kubejs/", "!kubejs/probe/**", "kubejs/probe/keep.js", "options.txt"],
        "client_overrides": ["resourcepacks"],
        "server_overrides": ["server.properties"],
    });
    let pack = resolve(
        lock(vec![]),
        config,
        &[
            "config/a.toml",
            "config/nested/b.toml",
            "kubejs/main.js",
            "kubejs/probe/ignored.js",
            "kubejs/probe/keep.js",
            "options.txt",
            "resourcepacks/pack.zip",
            "server.properties",
            "README.md",
            ".pakku/overrides/config/a.toml",
            ".pakku/client-overrides/mods/client.jar",
            ".pakku/server-overrides/mods/server.jar",
        ],
    )
    .unwrap();

    assert_eq!(
        override_paths(&pack),
        [
            "config/a.toml",
            "config/nested/b.toml",
            "kubejs/main.js",
            "kubejs/probe/keep.js",
            "mods/client.jar",
            "options.txt",
            "resourcepacks/pack.zip",
        ]
    );
    // Manual overrides have priority
    let bytes = &pack.overrides[&SafePath::new("config/a.toml").unwrap()];
    assert_eq!(bytes, b".pakku/overrides/config/a.toml");
}

#[test]
fn override_replaces_project_file() {
    let config = json!({ "overrides": ["mods/a.jar"] });
    let projects = vec![simple_project("a", json!({})), simple_project("b", json!({}))];
    let pack = resolve(lock(projects), config, &["mods/a.jar"]).unwrap();
    assert_eq!(file_paths(&pack), ["mods/b.jar"]);
    assert_eq!(override_paths(&pack), ["mods/a.jar"]);
}

#[test]
fn globs_match_like_java() {
    for (glob, matching, not_matching) in [
        ("*.json", &["a.json"][..], &["a/b.json", "a.jsonc"][..]),
        ("config/**.json", &["config/a.json", "config/a/b.json"], &["a.json"]),
        ("**/a.txt", &["b/a.txt", "b/c/a.txt"], &["a.txt"]),
        ("a?c", &["abc"], &["a/c", "ac"]),
        ("[a-c]x", &["ax", "cx"], &["dx", "-x"]),
        ("[!a]x", &["bx"], &["ax", "/x"]),
        ("[a-]x", &["ax", "-x"], &["bx"]),
        ("*.{jar,zip}", &["a.jar", "a.zip"], &["a.jar,zip", "a.txt"]),
        ("a+(b).txt", &["a+(b).txt"], &["aab.txt"]),
        ("\\*", &["*"], &["a"]),
    ] {
        let regex = glob_to_regex(glob).unwrap();
        for path in matching {
            assert!(regex.is_match(path), "{glob} should match {path}");
        }
        for path in not_matching {
            assert!(!regex.is_match(path), "{glob} shouldn't match {path}");
        }
    }
    for glob in ["[a", "{a", "{a,{b}}", "a\\"] {
        assert!(glob_to_regex(glob).is_none(), "{glob} should be invalid");
    }
}

#[test]
fn encodes_urls() {
    for (raw, encoded) in [
        (
            "https://cdn.modrinth.com/data/a/FurSky Reborn.zip",
            "https://cdn.modrinth.com/data/a/FurSky%20Reborn.zip",
        ),
        ("https://cdn.modrinth.com/a+b [c]#1.jar", "https://cdn.modrinth.com/a+b%20[c]%231.jar"),
        ("https://example.com/100%.jar", "https://example.com/100%25.jar"),
        ("https://example.com/a%20b.jar", "https://example.com/a%20b.jar"),
    ] {
        assert_eq!(&*encode_url(raw), encoded);
    }
}

#[test]
fn verifies_files_without_sha1() {
    let with = |sha256: Option<&str>, url: &str| PackFile {
        path: SafePath::new("mods/a.jar").unwrap(),
        file_name: "a.jar".into(),
        sha1: None,
        sha256: sha256.map(Arc::from),
        sha512: None,
        size: 0,
        source: PakkuIndexSource::Url(url.into()),
    };
    let correct = hex::encode(Sha256::digest(b"data"));
    let sha1: [u8; 20] = Sha1::digest(b"data").into();

    assert_eq!(verify_and_hash(&with(Some(&correct), "http://a/"), b"data").unwrap(), sha1);
    assert_eq!(verify_and_hash(&with(None, "https://a/"), b"data").unwrap(), sha1);
    let result = verify_and_hash(&with(Some(&correct), "https://a/"), b"other");
    assert!(matches!(result, Err(PakkuError::WrongHash(_))));
    let result = verify_and_hash(&with(None, "http://a/"), b"data");
    assert!(matches!(result, Err(PakkuError::Unverifiable(_))));
}

#[test]
fn reads_zips_with_nested_pack() {
    let lock = lock(vec![]).to_string();
    let lock = lock.as_bytes();

    let zip = make_zip(&[
        ("repo-main/README.md", b""),
        ("repo-main/pack/pakku-lock.json", lock),
        ("repo-main/pack/pakku.json", br#"{ "name": "Nested", "overrides": ["config"] }"#),
        ("repo-main/pack/config/a.toml", b"a"),
        ("repo-main/config/b.toml", b"b"),
        ("repo-main/pack/examples/other/pakku-lock.json", lock),
    ]);
    let pack = PakkuPack::read_zip(&zip.as_slice(), None, "zip name").unwrap();
    assert_eq!(&*pack.name, "Nested");
    assert_eq!(override_paths(&pack), ["config/a.toml"]);

    let zip = make_zip(&[("a/pakku-lock.json", lock), ("b/pakku-lock.json", lock)]);
    assert!(matches!(
        PakkuPack::read_zip(&zip.as_slice(), None, "").err(),
        Some(PakkuError::MultiplePacks(_))
    ));

    let find = |path: &str| PakkuPack::read_zip(&zip.as_slice(), Some(path), "");
    assert!(
        matches!(find("a").err(), Some(PakkuError::MissingLockFile)),
        "should be relative to the repository"
    );
    let zip = make_zip(&[
        ("repo/a/pakku-lock.json", lock),
        ("repo/b/pakku-lock.json", lock),
        ("repo/b/icon.png", b"b"),
    ]);
    let find = |path: &str| PakkuPack::read_zip(&zip.as_slice(), Some(path), "");
    assert_eq!(find("a").unwrap().icon, None);
    assert_eq!(find("b").unwrap().icon.as_deref(), Some(&b"b"[..]));
    assert!(matches!(find("c").err(), Some(PakkuError::MissingLockFile)));

    let zip = make_zip(&[("not-pakku-lock.json", lock)]);
    assert!(matches!(
        PakkuPack::read_zip(&zip.as_slice(), None, "").err(),
        Some(PakkuError::MissingLockFile)
    ));
}

#[test]
fn written_pack_loads_as_modpack() {
    let dir = TempDir::new();
    let root = dir.0.join("My Pack");
    std::fs::create_dir_all(root.join("config")).unwrap();
    let projects = vec![
        simple_project("a", json!({})),
        project("b", json!({}), vec![file("curseforge", "b.jar.disabled", SHA1_B, "2024-10-15T12:06:26Z")]),
    ];
    std::fs::write(root.join(LOCK_FILE), lock(projects).to_string()).unwrap();
    std::fs::write(root.join(CONFIG_FILE), json!({ "version": "1.2", "overrides": ["config"] }).to_string()).unwrap();
    std::fs::write(root.join("config/a.toml"), "a").unwrap();

    let bytes = PakkuPack::read(&root).unwrap().write().unwrap();
    assert_eq!(bytes, PakkuPack::read(&root).unwrap().write().unwrap(), "output should be reproducible");

    let manager = Arc::new(ModMetadataManager::load(dir.0.join("meta").into(), dir.0.join("library").into()));
    let summary = manager.get_bytes(&bytes, Some("zip".as_ref()));
    assert_eq!(summary.name.as_deref(), Some("My Pack"));
    assert_eq!(&*summary.version_str, "v1.2");

    let ContentType::PakkuModpack { files, .. } = &summary.extra else {
        panic!("unexpected content type: {:?}", summary.extra);
    };
    let find = |path: &str| -> &ModpackFile { files.iter().find(|file| file.path.as_str() == path).unwrap() };
    assert_eq!(files.len(), 3);
    assert!(matches!(&find("config/a.toml").source, ModpackFileSource::Builtin { bytes } if **bytes == *b"a"));
    assert!(matches!(&find("mods/a.jar").source, ModpackFileSource::DownloadUrl { size: 10, .. }));
    assert_eq!(hex::encode(find("mods/a.jar").hash), SHA1_A);
    let disabled = find("mods/b.jar");
    assert!(disabled.default_disabled);
    assert!(matches!(disabled.source, ModpackFileSource::DownloadCurseforge { file_id: 5814089 }));
}

#[test]
fn parses_github_links() {
    let parse = |link: &str| {
        let link = GithubLink::parse(link)?;
        Some((link.owner.to_string(), link.repo.to_string(), link.tree.join("|")))
    };
    let expected = |tree: &str| Some(("owner".to_string(), "repo".to_string(), tree.to_string()));

    for link in [
        "https://github.com/owner/repo",
        " https://github.com/owner/repo/ ",
        "https://github.com/owner/repo.git",
        "https://www.github.com/owner/repo?tab=readme#readme",
        "http://github.com/owner/repo",
        "github.com/owner/repo",
    ] {
        assert_eq!(parse(link), expected(""), "{link}");
    }
    assert_eq!(parse("https://github.com/owner/repo/tree/main"), expected("main"));
    assert_eq!(parse("https://github.com/owner/repo/tree/main/My%20Pack"), expected("main|My Pack"));

    for link in [
        "",
        "owner/repo",
        "https://github.com/owner",
        "https://github.com/owner/repo/issues/1",
        "https://github.com/owner/repo/tree",
        "https://gitlab.com/owner/repo",
        "https://github.com.example.com/owner/repo",
        "ftp://github.com/owner/repo",
        "git@github.com:owner/repo.git",
    ] {
        assert_eq!(parse(link), None, "{link}");
    }
}

#[test]
fn finds_every_meaning_of_github_link() {
    let candidates = |link: &str| -> Vec<(Option<String>, Option<String>)> {
        let link = GithubLink::parse(link).unwrap();
        link.candidates()
            .into_iter()
            .map(|(a, b)| (a.map(|a| a.to_string()), b.map(|b| b.to_string())))
            .collect()
    };
    let some = |value: &str| Some(value.to_string());

    assert_eq!(candidates("github.com/a/b"), [(None, None)]);
    assert_eq!(candidates("github.com/a/b/tree/main"), [(some("main"), None)]);
    assert_eq!(
        candidates("github.com/a/b/tree/feature/x/pack"),
        [
            (some("feature"), some("x/pack")),
            (some("feature/x"), some("pack")),
            (some("feature/x/pack"), None),
        ]
    );
}

#[test]
fn creates_github_urls() {
    assert_eq!(
        commits_url("a", "b", None, None).as_str(),
        "https://api.github.com/repos/a/b/commits?per_page=1"
    );
    assert_eq!(
        commits_url("a", "b", Some("feature/x&y"), Some("My Pack")).as_str(),
        "https://api.github.com/repos/a/b/commits?per_page=1&sha=feature%2Fx%26y&path=My+Pack"
    );
    assert_eq!(
        archive_url(&origin()).as_str(),
        "https://codeload.github.com/owner/repo/zip/0123456789abcdef"
    );
}

fn origin() -> PakkuGithubOrigin {
    PakkuGithubOrigin {
        owner: "owner".into(),
        repo: "repo".into(),
        reference: None,
        path: Some("pack".into()),
        commit: "0123456789abcdef".into(),
    }
}

#[test]
fn origin_is_kept_in_written_pack() {
    let dir = TempDir::new();
    let path = dir.0.join("download.zip");
    std::fs::write(
        &path,
        make_zip(&[("repo-0123/pack/pakku-lock.json", lock(vec![]).to_string().as_bytes())]),
    )
    .unwrap();

    let pack = PakkuPack::read_github(&path, origin()).unwrap();
    assert_eq!(&*pack.name, "repo");

    let manager = Arc::new(ModMetadataManager::load(dir.0.join("meta").into(), dir.0.join("library").into()));
    let summary = manager.get_bytes(&pack.write().unwrap(), Some("zip".as_ref()));
    assert_eq!(&*summary.version_str, "(0123456)");
    let ContentType::PakkuModpack {
        origin: Some(loaded),
        loader,
        minecraft_version,
        ..
    } = &summary.extra
    else {
        panic!("unexpected content type: {:?}", summary.extra);
    };
    assert_eq!(*loaded, origin());
    assert_eq!(*loader, Loader::Forge);
    assert_eq!(&**minecraft_version, "1.20.1");
}

#[test]
fn rejects_git_lfs_pointers() {
    let lock = lock(vec![]).to_string();
    let pointer = b"version https://git-lfs.github.com/spec/v1\noid sha256:00\nsize 1\n";
    let zip = make_zip(&[
        ("pakku-lock.json", lock.as_bytes()),
        ("pakku.json", br#"{ "overrides": ["config"] }"#),
        ("config/big.bin", pointer),
    ]);
    assert!(matches!(
        PakkuPack::read_zip(&zip.as_slice(), None, "").err(),
        Some(PakkuError::GitLfs(_))
    ));
}

#[test]
fn distinguishes_missing_from_rate_limited() {
    let error = |status: u16| github_status_error(StatusCode::from_u16(status).unwrap());
    for status in [404, 409, 422] {
        assert!(matches!(error(status), Some(PakkuError::GithubNotFound)), "{status}");
    }
    for status in [403, 429] {
        assert!(matches!(error(status), Some(PakkuError::GithubRateLimit)), "{status}");
    }
    assert!(error(200).is_none());
}
