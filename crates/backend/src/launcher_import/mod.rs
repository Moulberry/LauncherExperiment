use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    BackendState,
    instance::InstanceStats,
    launcher_import::{
        atlauncher::import_from_atlauncher,
        curseforge::import_from_curseforge,
        modrinth::{import_instances_from_modrinth, read_profiles_from_modrinth_db},
        multimc::{import_from_multimc, try_load_from_multimc},
    },
};
use bridge::{
    import::{ImportFromOtherLauncherJob, OtherLauncher},
    modal_action::{ModalAction, ProgressTracker},
};
use image::ImageFormat;
use schema::instance::InstanceConfiguration;

mod atlauncher;
mod curseforge;
mod modrinth;
mod multimc;

pub fn get_import_from_other_launcher_job(
    other_launcher: OtherLauncher,
    path: Arc<Path>,
) -> Option<ImportFromOtherLauncherJob> {
    if !path.is_dir() {
        return None;
    }
    match other_launcher {
        OtherLauncher::Prism | OtherLauncher::MultiMC => {
            if !path.join("prismlauncher.cfg").is_file()
                && !path.join("multimc.cfg").is_file()
                && !path.join("fjordlauncher.cfg").is_file()
            {
                return None;
            }
            Some(ImportFromOtherLauncherJob {
                import_accounts: path.join("accounts.json").is_file(),
                paths: collect_subfolders_matching(&path.join("instances"), &|path| {
                    path.join("instance.cfg").exists() && path.join("mmc-pack.json").exists()
                }),
                root: path,
            })
        },
        OtherLauncher::CurseForge => Some(ImportFromOtherLauncherJob {
            import_accounts: false,
            paths: collect_subfolders_matching(&path.join("Instances"), &|path| {
                path.join("minecraftinstance.json").exists()
            }),
            root: path,
        }),
        OtherLauncher::Modrinth => {
            let paths = match read_profiles_from_modrinth_db(&path) {
                Ok(paths) => paths?,
                Err(err) => {
                    log::error!("Unable to read modrinth profile database: {err}");
                    return None;
                },
            };

            Some(ImportFromOtherLauncherJob {
                import_accounts: false,
                paths,
                root: path,
            })
        },
        OtherLauncher::ATLauncher => {
            if !path.join("configs/ATLauncher.json").is_file() {
                return None;
            }
            Some(ImportFromOtherLauncherJob {
                import_accounts: path.join("configs/accounts.json").is_file(),
                paths: collect_subfolders_matching(&path.join("instances"), &|path| {
                    path.join("instance.json").exists()
                }),
                root: path,
            })
        },
    }
}

fn collect_subfolders_matching(folder: &Path, check: &dyn Fn(&Path) -> bool) -> Vec<Arc<Path>> {
    let Ok(read_dir) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for entry in read_dir {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if !(check)(&path) {
            continue;
        }
        paths.push(path.into());
    }
    paths
}

pub fn try_load_from_other_launcher_formats(folder: &Path) -> Option<InstanceConfiguration> {
    let multimc_instance_cfg = folder.join("instance.cfg");
    let multimc_mmc_pack = folder.join("mmc-pack.json");
    if multimc_instance_cfg.exists() && multimc_mmc_pack.exists() {
        return Some(try_load_from_multimc(&multimc_instance_cfg, &multimc_mmc_pack)?.0);
    }

    None
}

pub async fn import_from_other_launcher(
    backend: &BackendState,
    launcher: OtherLauncher,
    import_job: ImportFromOtherLauncherJob,
    modal_action: ModalAction,
) {
    match launcher {
        OtherLauncher::Prism | OtherLauncher::MultiMC => {
            import_from_multimc(backend, import_job, modal_action).await;
        },
        OtherLauncher::CurseForge => {
            import_from_curseforge(backend, import_job, modal_action);
        },
        OtherLauncher::Modrinth => {
            if let Err(err) = import_instances_from_modrinth(backend, import_job, &modal_action) {
                log::error!("Sqlite error while importing from modrinth: {err}");
                modal_action.set_finished_with_error(
                    "Sqlite error while importing from modrinth, see logs for more info".into(),
                );
            } else {
                modal_action.set_finished();
            }
        },
        OtherLauncher::ATLauncher => {
            import_from_atlauncher(backend, import_job, modal_action).await;
        },
    }
}

pub(super) struct InstanceToImport {
    pandora_path: PathBuf,
    configuration: InstanceConfiguration,
    stats: Option<InstanceStats>,
    minecraft_folder: Option<PathBuf>,
    icon_path: Option<PathBuf>,
}

pub(super) fn import_instances(
    all_tracker: &ProgressTracker,
    modal_action: &ModalAction,
    to_import: &[InstanceToImport],
    process_dot_minecraft: &dyn Fn(&Path),
) {
    all_tracker.set_total(to_import.len());

    for to_import in to_import {
        if modal_action.has_requested_cancel() {
            return;
        }
        let Some(file_name) = to_import.pandora_path.file_name() else {
            continue;
        };

        let title = format!("Importing {}", file_name.to_string_lossy());
        let tracker = modal_action.push_tracker(title.into());

        let Ok(configuration_bytes) = serde_json::to_vec(&to_import.configuration) else {
            tracker.set_finished(bridge::modal_action::ProgressTrackerFinishType::Error);
            continue;
        };

        _ = std::fs::create_dir_all(&to_import.pandora_path);

        // Copy .minecraft folder
        if let Some(minecraft_folder) = &to_import.minecraft_folder {
            let target_dot_minecraft = to_import.pandora_path.join(".minecraft");
            _ = std::fs::create_dir_all(&target_dot_minecraft);
            let progress = &|copied, total| {
                tracker.set_total(total as usize);
                tracker.set_count(copied as usize);
                !modal_action.has_requested_cancel()
            };
            let result = crate::fs::copy_content_recursive(minecraft_folder, &target_dot_minecraft, false, progress);
            if modal_action.has_requested_cancel() {
                _ = std::fs::remove_dir_all(&to_import.pandora_path);
                return;
            }
            if let Err(err) = result {
                log::error!("Error while copying content: {err}");
                _ = std::fs::remove_dir_all(&to_import.pandora_path);
                tracker.set_finished(bridge::modal_action::ProgressTrackerFinishType::Error);
                continue;
            }
            (process_dot_minecraft)(&target_dot_minecraft);
        }

        // Copy icon
        if let Some(icon_path) = &to_import.icon_path {
            if let Ok(icon_bytes) = std::fs::read(icon_path) {
                if let Ok(format) = image::guess_format(&icon_bytes) {
                    if format == ImageFormat::Png {
                        _ = crate::fs::write_safe(&to_import.pandora_path.join("icon.png"), &icon_bytes);
                    } else if let Ok(image) = image::load_from_memory_with_format(&icon_bytes, format) {
                        let mut png_bytes = Vec::new();
                        let mut cursor = Cursor::new(&mut png_bytes);
                        if image.write_to(&mut cursor, image::ImageFormat::Png).is_ok() {
                            _ = crate::fs::write_safe(&to_import.pandora_path.join("icon.png"), &png_bytes);
                        }
                    }
                }
            }
        }

        // Write info_v1.json
        let info_path = to_import.pandora_path.join("info_v1.json");
        _ = crate::fs::write_safe(&info_path, &configuration_bytes);

        // Write stats_v1.json if we have some stats
        if let Some(stats) = &to_import.stats
            && stats != &InstanceStats::default()
        {
            let stats_path = to_import.pandora_path.join("stats_v1.json");
            if let Ok(stats_bytes) = serde_json::to_vec(&stats) {
                _ = crate::fs::write_safe(&stats_path, &stats_bytes);
            }
        }

        all_tracker.add_count(1);

        tracker.set_finished(bridge::modal_action::ProgressTrackerFinishType::Fast);
    }
}
