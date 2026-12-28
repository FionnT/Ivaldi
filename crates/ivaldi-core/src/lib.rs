pub mod admin;
pub mod assemble;
pub mod build;
pub mod cli;
pub mod collect;
pub mod commands;
pub mod config;
pub mod install;
pub mod launcher_hosts;
pub mod metadata;
pub mod paths;
pub mod payload;
pub mod run;
pub mod security;
pub mod settings;
pub mod status;
pub mod target;
pub mod version;

/// Give forked children time to exec and release inherited write descriptors after tests write
/// executable scripts, avoiding transient ETXTBSY failures on Linux.
#[cfg(test)]
pub(crate) fn settle_script() {
    std::thread::sleep(std::time::Duration::from_millis(5));
}
