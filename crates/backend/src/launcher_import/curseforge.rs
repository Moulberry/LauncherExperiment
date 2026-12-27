use std::{path::Path, sync::Arc};

use bridge::{import::ImportFromOtherLauncherJob, modal_action::ModalAction};
use schema::{
    curseforge::CurseforgeModLoaderType,
    instance::{InstanceConfiguration, InstanceMemoryConfiguration},
    loader::Loader,
};
use serde::Deserialize;
use ustr::Ustr;

use crate::{BackendState, launcher_import::InstanceToImport};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurseforgeInstanceBaseModLoader {
    r#type: u32,
    latest: bool,
    recommended: bool,
    #[serde(rename = "forgeVersion")]
    loader_version: Option<Arc<str>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurseforgeInstance {
    base_mod_loader: Option<CurseforgeInstanceBaseModLoader>,
    game_version: Ustr,
    #[serde(default)]
    is_memory_override: bool,
    #[serde(default)]
    allocated_memory: u32,
}

fn try_load_from_curseforge(config_path: &Path) -> Option<InstanceConfiguration> {
    let instance_cfg_bytes = match std::fs::read(config_path) {
        Ok(instance_cfg_bytes) => instance_cfg_bytes,
        Err(err) => {
            log::error!("CurseForge import: Unable to read {:?}: {:?}", config_path, err);
            return None;
        },
    };
    let instance_cfg = match serde_json::from_slice::<CurseforgeInstance>(&instance_cfg_bytes) {
        Ok(instance_cfg) => instance_cfg,
        Err(err) => {
            log::error!("Unable to parse CurseforgeInstance {:?}: {:?}", config_path, err);
            return None;
        },
    };

    let (loader, preferred_loader_version) = if let Some(base_mod_loader) = instance_cfg.base_mod_loader {
        let loader = CurseforgeModLoaderType::from_u32(base_mod_loader.r#type);
        if loader == CurseforgeModLoaderType::Any {
            log::warn!("CurseForge import: unknown mod loader type id {}", base_mod_loader.r#type);
            (Loader::Vanilla, None)
        } else if !base_mod_loader.latest
            && !base_mod_loader.recommended
            && let Some(loader_version) = base_mod_loader.loader_version
        {
            let preferred_loader_version = if loader == CurseforgeModLoaderType::Forge {
                format!("{}-{}", instance_cfg.game_version, loader_version).into()
            } else {
                loader_version.into()
            };
            (loader.as_pandora().unwrap_or(Loader::Vanilla), Some(preferred_loader_version))
        } else {
            (loader.as_pandora().unwrap_or(Loader::Vanilla), None)
        }
    } else {
        (Loader::Vanilla, None)
    };
    let mut configuration = InstanceConfiguration::new(instance_cfg.game_version, loader);
    configuration.preferred_loader_version = preferred_loader_version;
    if instance_cfg.is_memory_override {
        configuration.memory = Some(InstanceMemoryConfiguration {
            enabled: true,
            min: 0,
            max: instance_cfg.allocated_memory,
        })
    }

    Some(configuration)
}

pub fn import_from_curseforge(
    backend: &BackendState,
    import_job: ImportFromOtherLauncherJob,
    modal_action: ModalAction,
) {
    import_instances_from_curseforge(backend, &import_job, &modal_action);
    modal_action.set_finished();
}

pub fn import_instances_from_curseforge(
    backend: &BackendState,
    import_job: &ImportFromOtherLauncherJob,
    modal_action: &ModalAction,
) {
    if import_job.paths.is_empty() {
        return;
    }

    let all_tracker = modal_action.push_tracker("Importing instances".into());

    let mut to_import = Vec::new();

    for folder in import_job.paths.iter() {
        if !folder.is_dir() {
            continue;
        }

        let Some(filename) = folder.file_name() else {
            continue;
        };

        let pandora_path = backend.directories.instances_dir.join(filename);
        if pandora_path.exists() {
            continue;
        }

        let curseforge_config = folder.join("minecraftinstance.json");
        if !curseforge_config.exists() {
            continue;
        }

        let Some(configuration) = try_load_from_curseforge(&curseforge_config) else {
            log::error!("Failed to load config path from curseforge for {:?}", folder.file_name().unwrap());
            continue;
        };

        let mut icon_path = None;
        if let Ok(mut logo_dir) = folder.join("profileImage").read_dir() {
            while let Some(Ok(entry)) = logo_dir.next() {
                let path = entry.path();
                let Some(file_name) = path.file_name() else {
                    continue;
                };
                if file_name.as_encoded_bytes().starts_with(&[b'.']) {
                    continue;
                }
                icon_path = Some(path);
            }
        }

        to_import.push(InstanceToImport {
            pandora_path,
            configuration,
            stats: None,
            minecraft_folder: Some(folder.to_path_buf()),
            icon_path,
        });
    }

    super::import_instances(&all_tracker, modal_action, &to_import, &|folder| {
        _ = std::fs::remove_dir_all(folder.join("profileImage"));
        _ = std::fs::remove_file(folder.join("minecraftinstance.json"));
    });

    all_tracker.set_finished(bridge::modal_action::ProgressTrackerFinishType::Normal);
}
