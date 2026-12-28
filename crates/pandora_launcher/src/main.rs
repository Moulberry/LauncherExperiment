#![deny(unused_must_use)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fmt::Write;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bridge::cli::CliRequest;
use bridge::handle::FrontendHandle;
use bridge::message::{MessageToBackend, MessageToFrontend};
use bridge::quit::QuitCoordinator;
use clap::Parser;
use fern::colors::ColoredLevelConfig;
use native_dialog::DialogBuilder;
use parking_lot::RwLock;
use tokio::sync::mpsc::UnboundedSender;

use crate::cli::Cli;
use crate::ipc::{PlatformClientStream, PlatformListener, PlatformServerStream, Reply};

mod cli;
mod ipc;
pub mod panic;

/// How long to wait for the running launcher, which might still be starting
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            // Also used for --help and --version
            attach_parent_console();
            err.exit();
        },
    };
    if cli.command.is_some() {
        attach_parent_console();
    }

    #[cfg(windows)]
    if let Some(internal_set_traverse_acls) = cli.internal_set_traverse_acls.clone() {
        if let Err(err) = command::set_traverse_acls(internal_set_traverse_acls) {
            eprintln!("Unable to set traverse ACLs: {err}");
            std::process::exit(1);
        } else {
            std::process::exit(0);
        }
    }

    let data_dir = if let Some(portable_dir) = get_portable_dir() {
        portable_dir
    } else {
        let base_dirs = directories::BaseDirs::new().unwrap();
        base_dirs.data_dir().into()
    };

    let launcher_dir: Arc<Path> = data_dir.join("PandoraLauncher").into();
    _ = std::fs::create_dir_all(&launcher_dir);

    if !launcher_dir.is_dir() {
        show_startup_error(&cli, "Launcher root folder doesn't exist and couldn't be created".into());
        std::process::exit(1);
    }

    _ = std::env::set_current_dir(&launcher_dir);

    let socket = launcher_dir.join("launcher.sock");

    let lockfile_path = launcher_dir.join("launcher.lock");
    let lockfile = match OpenOptions::new().read(true).write(true).create(true).open(&lockfile_path) {
        Ok(lockfile) => lockfile,
        Err(err) => {
            show_startup_error(&cli, format!("Unable to open launcher.lock file: {err}"));
            std::process::exit(1);
        },
    };

    // Commands only need to know if the launcher is running, so they shouldn't block each other
    let locked = if cli.command.is_some() {
        lockfile.try_lock_shared()
    } else {
        lockfile.try_lock()
    };

    if locked.is_ok() {
        if let Some(command) = &cli.command {
            drop(lockfile);
            cli::run_command_without_launcher(command, launcher_dir).print_and_exit();
        }

        setup_launcher_logging(&launcher_dir);

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("Failed to initialize Tokio runtime");

        _ = std::fs::remove_file(&socket);

        log::info!("Starting local socket: {socket:?}");
        let enter_guard = runtime.enter();

        #[cfg(unix)]
        let bind = PlatformListener::bind(&socket);
        #[cfg(windows)]
        let bind = PlatformListener::bind(std::ffi::OsStr::new("pandora-launcher-socket"));

        let mut listener = match bind {
            Ok(listener) => listener,
            Err(err) => {
                show_error(format!("Unable to start listener: {err}"));
                return;
            },
        };
        drop(enter_guard);

        let panic_message = Arc::new(RwLock::new(None));
        let deadlock_message = Arc::new(RwLock::new(None));

        let (backend_recv, backend_handle, frontend_recv, frontend_handle) = bridge::handle::create_pair();
        let (cli_send, cli_recv) = tokio::sync::mpsc::unbounded_channel();

        crate::panic::install_hook(panic_message.clone(), frontend_handle.clone());
        start_deadlock_detection(&deadlock_message, &frontend_handle);

        let listen_cancel = tokio_util::sync::CancellationToken::new();

        // note: there are many possible race conditions with the whole single-process architecture
        // it's possible for a command to be sent to the main process while it is shutting down
        // it's possible for the socket to be dropped while the file lock is still present
        // it's possible for the file lock to be locked and the socket hasn't started yet
        // most of these can be fixed by implementing some sort of retry logic on the calling process
        // we might also need a semaphore between the listening logic and the shutdown logic, and to
        // potentially cancel the shutdown if we receive a command that results in the shutdown no longer
        // being necessary

        runtime.spawn({
            let frontend_handle = frontend_handle.clone();
            let cli_send = cli_send.clone();
            let listen_cancel = listen_cancel.clone();

            async move {
                loop {
                    tokio::select! {
                        conn = listener.accept() => {
                            let conn = match conn {
                                Ok(conn) => conn,
                                Err(err) => {
                                    log::error!("An error occurred trying to handle an incoming connection: {err}");
                                    continue;
                                },
                            };
                            tokio::spawn(handle_connection(conn, frontend_handle.clone(), cli_send.clone()));
                        },
                        _ = listen_cancel.cancelled() => {
                            break;
                        }
                    }
                }

                drop(listener);
                _ = std::fs::remove_file(&socket);
                drop(lockfile);
            }
        });

        let quit_handler = {
            let backend_handle = backend_handle.clone();
            QuitCoordinator::new(Box::new(move || {
                listen_cancel.cancel();
                backend_handle.send(MessageToBackend::Quit);
                // backend will send Quit to frontend when done
                // when frontend is done, frontend::start will be unblocked and program will exit
            }))
        };

        // Errors are shown by the launcher, so the reply isn't needed
        _ = cli::open_launcher(cli, &frontend_handle, &cli_send);

        backend::start(
            runtime,
            launcher_dir.clone(),
            frontend_handle,
            backend_handle.clone(),
            backend_recv,
            cli_recv,
            quit_handler.fork(),
        );
        frontend::start(
            launcher_dir.clone(),
            panic_message,
            deadlock_message,
            backend_handle,
            frontend_recv,
            quit_handler,
        );
        log::info!("Quitting...");
    } else {
        if cli.command.is_none() {
            eprintln!("Connecting to existing local socket: {socket:?}");
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("Failed to initialize Tokio runtime");

        attach_parent_console();

        match runtime.block_on(forward_args(&socket)) {
            Ok(Some(reply)) => reply.print_and_exit(),
            // Older versions never reply, so only fail if something was requested
            Ok(None) => {
                if cli.command.is_some() || cli.run_instance.is_some() {
                    Reply::error(
                        "The running launcher didn't reply. It might be an older version, or be quitting".into(),
                    )
                    .print_and_exit();
                }
            },
            Err(error) => {
                show_startup_error(&cli, error);
                std::process::exit(1);
            },
        }
    }
}

/// Sends the arguments of this process to the running launcher
async fn forward_args(socket: &Path) -> Result<Option<Reply>, String> {
    #[cfg(unix)]
    let connect = PlatformClientStream::connect(socket).await;
    #[cfg(windows)]
    let connect = {
        _ = socket;
        PlatformClientStream::connect(std::ffi::OsStr::new("pandora-launcher-socket")).await
    };

    let mut conn = connect.map_err(|err| format!("Error connecting to local socket: {err}"))?;

    let args: Vec<_> = std::env::args_os().collect();
    ipc::write_args(&mut conn, &args)
        .await
        .map_err(|err| format!("Error sending request to local socket: {err}"))?;

    match tokio::time::timeout(REPLY_TIMEOUT, ipc::read_reply(&mut conn)).await {
        Ok(reply) => Ok(reply),
        Err(_) => Err("Timed out waiting for the running launcher to reply".into()),
    }
}

/// Handles arguments sent by another process using `forward_args`
async fn handle_connection(
    conn: PlatformServerStream,
    frontend_handle: FrontendHandle,
    cli_send: UnboundedSender<CliRequest>,
) {
    let mut conn = tokio::io::BufReader::new(conn);

    let args = match tokio::time::timeout(CONNECTION_TIMEOUT, ipc::read_args(&mut conn)).await {
        Ok(Ok(args)) => args,
        Ok(Err(err)) => {
            log::error!("Error reading data from listener: {err}");
            return;
        },
        Err(_) => {
            log::error!("Timed out reading data from listener");
            return;
        },
    };

    let reply = match Cli::try_parse_from(&args) {
        Ok(cli) => cli::run_cli(cli, &frontend_handle, &cli_send).await,
        Err(err) => {
            log::error!("Error while parsing received arguments: {err}");
            Reply::error(err.to_string())
        },
    };

    // Older versions don't wait for a reply, so failing to send it is fine
    _ = tokio::time::timeout(CONNECTION_TIMEOUT, ipc::write_reply(&mut conn, &reply)).await;
}

/// Release builds on Windows aren't console applications, so to be able to
/// print anything we need to attach to the console we were started from
fn attach_parent_console() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // Fails if we weren't started from a console or already have one, neither is a problem
        _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn setup_launcher_logging(launcher_dir: &Path) {
    let log_file = launcher_dir.join("launcher.log");
    if log_file.exists() {
        let old_log_file = launcher_dir.join("launcher.log.old");
        _ = std::fs::rename(&log_file, old_log_file);
    }

    if let Err(error) = init_logging(log::LevelFilter::Debug, &log_file) {
        eprintln!("Unable to enable logging: {error:?}");
    }

    log::debug!("DEBUG logging enabled");
    log::trace!("TRACE logging enabled");

    panic::install_logging_hook();
}

fn show_error(error: String) {
    log::error!("{}", error);
    _ = DialogBuilder::message()
        .set_level(native_dialog::MessageLevel::Error)
        .set_title("An error occurred")
        .set_text(error)
        .alert()
        .show();
}

/// Commands are used in scripts, so they shouldn't open a dialog
fn show_startup_error(cli: &Cli, error: String) {
    eprintln!("{}", error);
    if cli.command.is_some() {
        return;
    }
    _ = DialogBuilder::message()
        .set_level(native_dialog::MessageLevel::Error)
        .set_title("An error occurred")
        .set_text(error)
        .alert()
        .show();
}

fn start_deadlock_detection(
    deadlock_message: &Arc<parking_lot::lock_api::RwLock<parking_lot::RawRwLock, Option<String>>>,
    frontend_handle: &bridge::handle::FrontendHandle,
) {
    std::thread::spawn({
        let deadlock_message = deadlock_message.clone();
        let frontend_handle = frontend_handle.clone();
        move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(10));
                let deadlocks = parking_lot::deadlock::check_deadlock();
                if deadlocks.is_empty() {
                    continue;
                }

                let mut message = String::new();
                _ = writeln!(&mut message, "{} deadlock(s) detected", deadlocks.len());
                for (i, threads) in deadlocks.iter().enumerate() {
                    _ = writeln!(&mut message, "==== Deadlock #{} ({} threads) ====", i, threads.len());
                    for (thread_index, t) in threads.iter().enumerate() {
                        _ = writeln!(&mut message, "== Thread #{} ({:?}) ==", thread_index, t.thread_id());
                        _ = writeln!(&mut message, "{:#?}", t.backtrace());
                    }
                }

                log::error!("{}", message);
                *deadlock_message.write() = Some(message);
                frontend_handle.send(MessageToFrontend::Refresh);
                return;
            }
        }
    });
}

fn init_logging(level: log::LevelFilter, log_file: &Path) -> Result<(), fern::InitError> {
    let base_config = fern::Dispatch::new()
        .level_for("pandora_launcher", level)
        .level_for("auth", level)
        .level_for("backend", level)
        .level_for("frontend", level)
        .level_for("bridge", level)
        .level_for("command", level)
        .level_for("gpui_component::text", log::LevelFilter::Off)
        .level(log::LevelFilter::Warn);

    let colors_line = ColoredLevelConfig::new().info(fern::colors::Color::BrightWhite);

    let file_config = fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "[{time} {level} {target}] {message}",
                time = humantime::format_rfc3339_seconds(SystemTime::now()),
                level = record.level(),
                target = record.target(),
                message = message
            ))
        })
        .chain(fern::log_file(log_file)?);

    let stdout_config = fern::Dispatch::new()
        .format(move |out, message, record| {
            out.finish(format_args!(
                "{color_line}[{time} {level} {target}{color_line}] {message}\x1B[0m",
                color_line = format_args!("\x1B[{}m", colors_line.get_color(&record.level()).to_fg_str()),
                time = humantime::format_rfc3339_seconds(SystemTime::now()),
                level = record.level(),
                target = record.target(),
                message = message
            ))
        })
        .chain(std::io::stdout());

    base_config.chain(file_config).chain(stdout_config).apply()?;

    Ok(())
}

fn get_portable_dir() -> Option<PathBuf> {
    let current_exe = std::env::current_exe().ok()?;
    let file_name = current_exe.file_name()?;
    let file_name = file_name.to_string_lossy();
    if file_name.to_lowercase().contains("portable") {
        Some(current_exe.parent()?.into())
    } else {
        None
    }
}
