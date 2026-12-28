use std::{ffi::OsStr, path::Path, sync::Arc};

use bridge::{
    cli::{CliInstance, CliRequest},
    instance::{InstanceID, InstanceStatus},
    message::{MessageToFrontend, QuickPlayLaunch},
};
use tokio::sync::mpsc::UnboundedReceiver;
use ustr::Ustr;
use uuid::Uuid;

use crate::{BackendState, account::BackendAccountInfo, directories::LauncherDirectories, instance::Instance};

/// Lists instances without starting the backend, for when the launcher isn't running
pub fn list_instances_from_disk(launcher_dir: Arc<Path>) -> std::io::Result<Vec<CliInstance>> {
    let instances_dir = LauncherDirectories::new(launcher_dir).instances_dir;

    let read_dir = match std::fs::read_dir(&instances_dir) {
        Ok(read_dir) => read_dir,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };

    let mut instances = Vec::new();
    for entry in read_dir {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        if let Ok(mut instance) = Instance::load_from_folder(entry.path()) {
            instances.extend(create_cli_instance(&mut instance));
        }
    }
    sort_instances(&mut instances);
    Ok(instances)
}

fn create_cli_instance(instance: &mut Instance) -> Option<CliInstance> {
    if instance.name == schema::quickplay::INSTANCE_NAME {
        return None;
    }

    let configuration = instance.configuration.get();
    Some(CliInstance {
        name: instance.name,
        minecraft_version: configuration.minecraft_version,
        loader: configuration.loader,
        status: instance.status(),
    })
}

fn sort_instances(instances: &mut [CliInstance]) {
    instances.sort_by_cached_key(|instance| (instance.name.to_lowercase(), instance.name));
}

impl BackendState {
    pub async fn handle_cli_requests(self: Arc<Self>, mut recv: UnboundedReceiver<CliRequest>) {
        while let Some(request) = recv.recv().await {
            // Sending a reply only fails if nothing is waiting for it anymore
            match request {
                CliRequest::StartInstance {
                    name,
                    quick_play,
                    account,
                    reply,
                } => {
                    let result = self.start_instance_from_cli(&name, quick_play, account.as_deref());
                    if let Err(error) = &result {
                        self.send.send_error(error.clone());
                    }
                    _ = reply.send(result);
                },
                CliRequest::ListInstances { reply } => {
                    let mut instances: Vec<_> =
                        self.instance_state.write().instances.iter_mut().filter_map(create_cli_instance).collect();
                    sort_instances(&mut instances);
                    _ = reply.send(instances);
                },
                CliRequest::KillInstance { name, reply } => {
                    _ = reply.send(self.kill_instance_from_cli(&name));
                },
            }
        }
    }

    /// Checks the request, then has the frontend start the instance so that progress, errors and login prompts are shown
    fn start_instance_from_cli(
        &self,
        name: &str,
        quick_play: Option<QuickPlayLaunch>,
        account: Option<&str>,
    ) -> Result<(), Arc<str>> {
        let (id, name) = self.find_instance_by_name(name)?;

        if let Some(QuickPlayLaunch::Singleplayer(world)) = &quick_play
            && !self.world_exists(id, world)
        {
            return Err(format!("Instance '{name}' doesn't have a world folder named '{}'", world.display()).into());
        }

        let account = match account {
            Some(account) => Some(
                find_account(self.account_info.write().get(), account)
                    .ok_or_else(|| format!("There is no account named '{account}'"))?,
            ),
            None => None,
        };

        self.send.send(MessageToFrontend::StartInstance {
            id,
            name,
            quick_play,
            account,
        });
        Ok(())
    }

    fn kill_instance_from_cli(&self, name: &str) -> Result<Ustr, Arc<str>> {
        let (id, name) = self.find_instance_by_name(name)?;

        let status = self.instance_state.read().instances.get(id).map(|instance| instance.status());
        match status {
            Some(InstanceStatus::Launching) => {
                return Err(format!("Instance '{name}' is still launching, try again once it is running").into());
            },
            None | Some(InstanceStatus::NotRunning) => {
                return Err(format!("Instance '{name}' isn't running").into());
            },
            Some(InstanceStatus::Running | InstanceStatus::Stopping) => {},
        }

        self.kill_instance(id)?;
        Ok(name)
    }

    /// Prefers an exact match, but falls back to ignoring case
    fn find_instance_by_name(&self, name: &str) -> Result<(InstanceID, Ustr), Arc<str>> {
        let instance_state = self.instance_state.read();
        let instances = || instance_state.instances.iter();

        instances()
            .find(|instance| instance.name == name)
            .or_else(|| instances().find(|instance| instance.name.eq_ignore_ascii_case(name)))
            .map(|instance| (instance.id, instance.name))
            .ok_or_else(|| format!("There is no instance named '{name}'").into())
    }

    fn world_exists(&self, id: InstanceID, world: &OsStr) -> bool {
        if !crate::fs::is_single_component_path(Path::new(world)) {
            return false;
        }

        let mut instance_state = self.instance_state.write();
        let Some(instance) = instance_state.instances.get_mut(id) else {
            return false;
        };
        if instance.saves_path.join(world).is_dir() {
            return true;
        }

        // The synced saves folder might not be linked until the instance is launched
        !instance.configuration.get().disable_file_syncing
            && !instance.saves_path.exists()
            && self.config.lock().get().sync_targets.folders.contains("saves")
            && self.directories.synced_dir.join("saves").join(world).is_dir()
    }
}

fn find_account(account_info: &BackendAccountInfo, account: &str) -> Option<Uuid> {
    if let Ok(uuid) = Uuid::parse_str(account)
        && account_info.accounts.contains_key(&uuid)
    {
        return Some(uuid);
    }

    account_info
        .accounts
        .iter()
        .find(|(_, info)| info.username.eq_ignore_ascii_case(account))
        .map(|(uuid, _)| *uuid)
}
