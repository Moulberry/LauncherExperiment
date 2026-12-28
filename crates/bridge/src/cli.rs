use std::sync::Arc;

use schema::loader::Loader;
use tokio::sync::oneshot::Sender;
use ustr::Ustr;

use crate::{instance::InstanceStatus, message::QuickPlayLaunch};

/// Requests from the command line. These are handled separately from `MessageToBackend`,
/// so that they get a reply even while the main loop is busy launching an instance
#[derive(Debug)]
pub enum CliRequest {
    StartInstance {
        name: String,
        quick_play: Option<QuickPlayLaunch>,
        /// Username or uuid
        account: Option<String>,
        reply: Sender<Result<(), Arc<str>>>,
    },
    ListInstances {
        reply: Sender<Vec<CliInstance>>,
    },
    KillInstance {
        name: String,
        /// Replies with the actual name of the instance
        reply: Sender<Result<Ustr, Arc<str>>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliInstance {
    pub name: Ustr,
    pub minecraft_version: Ustr,
    pub loader: Loader,
    pub status: InstanceStatus,
}
