use std::{ffi::OsString, fmt::Write, path::Path, sync::Arc};

use bridge::{
    cli::{CliInstance, CliRequest},
    handle::FrontendHandle,
    instance::InstanceStatus,
    message::{MessageToFrontend, QuickPlayLaunch},
};
use clap::{Parser, Subcommand};
use schema::loader::Loader;
use serde::Serialize;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use crate::ipc::Reply;

/// Opens the launcher, unless a command is used
#[derive(Parser, Debug)]
#[command(
    version = option_env!("PANDORA_RELEASE_VERSION").unwrap_or("Dev"),
    args_conflicts_with_subcommands = true,
)]
pub struct Cli {
    /// Instance to launch
    #[arg(long, value_name = "NAME")]
    pub run_instance: Option<String>,
    /// Join a singleplayer world after launching, using the name of its folder
    #[arg(long, value_name = "FOLDER", requires = "run_instance", conflicts_with_all = ["server", "realm"])]
    pub world: Option<OsString>,
    /// Join a server after launching
    #[arg(long, value_name = "ADDRESS", requires = "run_instance", conflicts_with = "realm")]
    pub server: Option<OsString>,
    /// Join a realm after launching
    #[arg(long, value_name = "ID", requires = "run_instance")]
    pub realm: Option<OsString>,
    /// Account to use for this launch, by username or uuid
    #[arg(long, value_name = "ACCOUNT", requires = "run_instance")]
    pub account: Option<String>,
    /// Internal function to set traversable ACLs in an elevated context
    #[cfg(windows)]
    #[arg(long, hide = false, num_args = 2..)]
    pub internal_set_traverse_acls: Option<Vec<std::ffi::OsString>>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// These don't open the launcher
#[derive(Subcommand, Debug)]
pub enum Command {
    /// List all instances
    List {
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop a running instance
    Kill {
        /// Name of the instance
        instance: String,
    },
}

/// Handles the arguments on behalf of another process
pub async fn run_cli(cli: Cli, frontend: &FrontendHandle, cli_send: &UnboundedSender<CliRequest>) -> Reply {
    match cli.command {
        Some(Command::List { json }) => {
            let (reply, receiver) = oneshot::channel();
            _ = cli_send.send(CliRequest::ListInstances { reply });
            match receiver.await {
                Ok(instances) => Reply::success(format_instances(&instances, json)),
                Err(_) => quitting(),
            }
        },
        Some(Command::Kill { instance }) => {
            let (reply, receiver) = oneshot::channel();
            _ = cli_send.send(CliRequest::KillInstance { name: instance, reply });
            match receiver.await {
                Ok(Ok(name)) => Reply::success(format!("Stopping '{name}'")),
                Ok(Err(error)) => Reply::error(error.to_string()),
                Err(_) => quitting(),
            }
        },
        None => match open_launcher(cli, frontend, cli_send) {
            Some(receiver) => match receiver.await {
                Ok(Ok(())) => Reply::success(String::new()),
                Ok(Err(error)) => Reply::error(error.to_string()),
                Err(_) => quitting(),
            },
            None => Reply::success(String::new()),
        },
    }
}

fn quitting() -> Reply {
    Reply::error("The launcher is quitting".into())
}

/// Opens the main window, and launches an instance if one was given
pub fn open_launcher(
    cli: Cli,
    frontend: &FrontendHandle,
    cli_send: &UnboundedSender<CliRequest>,
) -> Option<oneshot::Receiver<Result<(), Arc<str>>>> {
    frontend.send(MessageToFrontend::OpenOrFocusMainWindow);

    let quick_play = cli.quick_play();
    let name = cli.run_instance?;

    let (reply, receiver) = oneshot::channel();
    _ = cli_send.send(CliRequest::StartInstance {
        name,
        quick_play,
        account: cli.account,
        reply,
    });
    Some(receiver)
}

pub fn run_command_without_launcher(command: &Command, launcher_dir: Arc<Path>) -> Reply {
    match command {
        Command::List { json } => match backend::list_instances_from_disk(launcher_dir) {
            Ok(instances) => Reply::success(format_instances(&instances, *json)),
            Err(err) => Reply::error(format!("Unable to read instances: {err}")),
        },
        Command::Kill { .. } => Reply::error("The launcher isn't running, so there is nothing to stop".into()),
    }
}

impl Cli {
    fn quick_play(&self) -> Option<QuickPlayLaunch> {
        let world = self.world.clone().map(QuickPlayLaunch::Singleplayer);
        let server = self.server.clone().map(QuickPlayLaunch::Multiplayer);
        let realm = self.realm.clone().map(QuickPlayLaunch::Realms);
        world.or(server).or(realm)
    }
}

fn status_name(status: InstanceStatus) -> &'static str {
    match status {
        InstanceStatus::NotRunning => "stopped",
        InstanceStatus::Launching => "launching",
        InstanceStatus::Running => "running",
        InstanceStatus::Stopping => "stopping",
    }
}

fn format_instances(instances: &[CliInstance], json: bool) -> String {
    if json {
        #[derive(Serialize)]
        struct JsonInstance<'a> {
            name: &'a str,
            minecraft_version: &'a str,
            loader: Loader,
            status: &'static str,
        }

        let instances: Vec<_> = instances
            .iter()
            .map(|instance| JsonInstance {
                name: instance.name.as_str(),
                minecraft_version: instance.minecraft_version.as_str(),
                loader: instance.loader,
                status: status_name(instance.status),
            })
            .collect();
        return serde_json::to_string_pretty(&instances).unwrap();
    }

    if instances.is_empty() {
        return "No instances".into();
    }

    let rows: Vec<_> = std::iter::once(["NAME", "VERSION", "LOADER", "STATUS"])
        .chain(instances.iter().map(|instance| {
            [
                instance.name.as_str(),
                instance.minecraft_version.as_str(),
                instance.loader.pretty_name(),
                status_name(instance.status),
            ]
        }))
        .collect();
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0);
    let (name_width, version_width, loader_width) = (width(0), width(1), width(2));

    let mut output = String::new();
    for [name, version, loader, status] in &rows {
        _ = writeln!(output, "{name:name_width$}  {version:version_width$}  {loader:loader_width$}  {status}");
    }
    output
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, error::ErrorKind};

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, ErrorKind> {
        Cli::try_parse_from(std::iter::once(&"pandora_launcher").chain(args)).map_err(|err| err.kind())
    }

    #[test]
    fn definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn launch_options() {
        assert!(parse(&[]).unwrap().run_instance.is_none());

        // Used by existing shortcuts
        let cli = parse(&["--run-instance", "My Instance"]).unwrap();
        assert_eq!(cli.run_instance.as_deref(), Some("My Instance"));
        assert_eq!(cli.quick_play(), None);

        let quick_play = |option| parse(&["--run-instance", "a", option, "b"]).unwrap().quick_play();
        assert_eq!(quick_play("--world"), Some(QuickPlayLaunch::Singleplayer("b".into())));
        assert_eq!(quick_play("--server"), Some(QuickPlayLaunch::Multiplayer("b".into())));
        assert_eq!(quick_play("--realm"), Some(QuickPlayLaunch::Realms("b".into())));

        let cli = parse(&["--run-instance", "a", "--server", "b", "--account", "c"]).unwrap();
        assert_eq!(cli.account.as_deref(), Some("c"));
    }

    #[test]
    fn launch_options_require_an_instance() {
        for option in ["--world", "--server", "--realm", "--account"] {
            assert_eq!(parse(&[option, "a"]).unwrap_err(), ErrorKind::MissingRequiredArgument);
        }
    }

    #[test]
    fn only_one_place_to_join() {
        for (first, second) in [("--world", "--server"), ("--world", "--realm"), ("--server", "--realm")] {
            let result = parse(&["--run-instance", "a", first, "b", second, "c"]);
            assert_eq!(result.unwrap_err(), ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn commands() {
        assert!(matches!(parse(&["list"]).unwrap().command, Some(Command::List { json: false })));
        assert!(matches!(parse(&["list", "--json"]).unwrap().command, Some(Command::List { json: true })));
        assert!(matches!(parse(&["kill", "a"]).unwrap().command, Some(Command::Kill { instance }) if instance == "a"));

        assert_eq!(parse(&["kill"]).unwrap_err(), ErrorKind::MissingRequiredArgument);
        assert!(parse(&["--run-instance", "a", "list"]).is_err());
    }

    #[test]
    fn instance_formatting() {
        let instances = [
            CliInstance {
                name: "Long name".into(),
                minecraft_version: "1.21.5".into(),
                loader: Loader::NeoForge,
                status: InstanceStatus::Running,
            },
            CliInstance {
                name: "b".into(),
                minecraft_version: "26.1".into(),
                loader: Loader::Vanilla,
                status: InstanceStatus::NotRunning,
            },
        ];

        assert_eq!(
            format_instances(&instances, false),
            "NAME       VERSION  LOADER    STATUS\n\
             Long name  1.21.5   NeoForge  running\n\
             b          26.1     Vanilla   stopped\n"
        );

        let json: serde_json::Value = serde_json::from_str(&format_instances(&instances, true)).unwrap();
        assert_eq!(
            json[0],
            serde_json::json!({
                "name": "Long name",
                "minecraft_version": "1.21.5",
                "loader": "neoforge",
                "status": "running",
            })
        );

        assert_eq!(format_instances(&[], true), "[]");
    }
}
