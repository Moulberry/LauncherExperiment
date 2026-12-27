use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{import::ImportFromOtherLauncherJob, modal_action::ModalAction};
use rustc_hash::FxHashMap;
use schema::{instance::InstanceConfiguration, loader::Loader};

use crate::{BackendState, launcher_import::InstanceToImport};

fn table_exists(conn: &rusqlite::Connection, table_name: &str) -> bool {
    conn.query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name = ?1", [table_name], |_| Ok(()))
        .is_ok()
}

pub fn import_instances_from_modrinth(
    backend: &BackendState,
    import_job: ImportFromOtherLauncherJob,
    modal_action: &ModalAction,
) -> rusqlite::Result<()> {
    if import_job.paths.is_empty() {
        return Ok(());
    }

    let app_db = import_job.root.join("app.db");
    if !app_db.exists() {
        modal_action.set_finished_with_error("Unable to find app.db in selected directory".into());
        return Ok(());
    }

    let all_tracker = modal_action.push_tracker("Importing instances".into());

    let conn = rusqlite::Connection::open(app_db)?;

    let mut stmt = if table_exists(&conn, "instances") && table_exists(&conn, "instance_content_sets") {
        conn.prepare(
            "SELECT i.path, i.icon_path, cs.game_version, cs.loader \
             FROM instances i \
             LEFT JOIN instance_content_sets cs ON i.applied_content_set_id = cs.id",
        )?
    } else {
        conn.prepare("SELECT path, icon_path, game_version, mod_loader FROM profiles")?
    };

    let mut query = stmt.query([])?;

    let mut to_import = Vec::new();

    let mut name_to_path = FxHashMap::default();
    for path in import_job.paths.iter() {
        let Some(file_name) = path.file_name() else {
            continue;
        };
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        name_to_path.insert(file_name.to_string(), path.clone());
    }

    while let Ok(Some(row)) = query.next() {
        let filename: String = row.get(0)?;

        let pandora_path = backend.directories.instances_dir.join(&filename);
        if pandora_path.exists() {
            continue;
        }

        let Some(profile) = name_to_path.get(&filename) else {
            continue;
        };
        if !profile.is_dir() {
            continue;
        }

        let icon_path: Option<String> = row.get(1)?;
        let game_version: String = row.get(2)?;
        let mod_loader: String = row.get(3)?;

        let loader = Loader::from_name(&mod_loader).unwrap_or(Loader::Vanilla);

        let configuration = InstanceConfiguration::new(game_version.into(), loader);

        to_import.push(InstanceToImport {
            pandora_path,
            configuration,
            stats: None,
            minecraft_folder: Some(profile.to_path_buf()),
            icon_path: icon_path.map(|icon_path| PathBuf::from(&icon_path)),
        });
    }

    super::import_instances(&all_tracker, modal_action, &to_import, &|_| {});

    all_tracker.set_finished(bridge::modal_action::ProgressTrackerFinishType::Normal);

    Ok(())
}

pub fn read_profiles_from_modrinth_db(modrinth: &Path) -> rusqlite::Result<Option<Vec<Arc<Path>>>> {
    let app_db = modrinth.join("app.db");

    if !app_db.exists() {
        log::warn!("app.db doesn't exist in modrinth folder");
        return Ok(None);
    }

    let conn = rusqlite::Connection::open(app_db)?;

    let custom_dir = conn.query_one("SELECT custom_dir FROM settings", [], |row| row.get::<_, String>(0)).ok();

    let mut profile_dir_main = modrinth.join("profiles");
    let mut profile_dir_fallback = None;

    if let Some(custom_dir) = custom_dir {
        let custom_dir_path = Path::new(&custom_dir);

        if custom_dir_path != modrinth {
            log::info!("Changing import root to {:?} because of custom_dir", custom_dir_path);

            profile_dir_fallback = Some(profile_dir_main);
            profile_dir_main = custom_dir_path.join("profiles");
        }
    }

    let mut stmt = if table_exists(&conn, "instances") {
        conn.prepare("SELECT path FROM instances")?
    } else {
        conn.prepare("SELECT path FROM profiles")?
    };

    let query = stmt.query([])?;
    Ok(Some(paths_from_query(profile_dir_main, profile_dir_fallback, query)?))
}

fn paths_from_query(
    profile_dir_main: PathBuf,
    profile_dir_fallback: Option<PathBuf>,
    mut query: rusqlite::Rows<'_>,
) -> Result<Vec<Arc<Path>>, rusqlite::Error> {
    let mut paths = Vec::new();

    while let Ok(Some(row)) = query.next() {
        let path: String = row.get(0)?;

        // Check main directory
        let profile = profile_dir_main.join(&path);
        if profile.is_dir() {
            paths.push(profile.into());
            continue;
        }

        // Check fallback directory (if not present in custom_dir)
        if let Some(fallback) = &profile_dir_fallback {
            let profile = fallback.join(&path);
            if profile.is_dir() {
                paths.push(profile.into());
                continue;
            }
        }

        log::warn!("Modrinth profile folder {:?} doesn't exist", profile);
    }

    Ok(paths)
}
