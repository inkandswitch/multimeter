//! Results handed over by the host when the bench VM powers off
//! (modules/vm.nix): `<spool>/<time>/files/` from the job, `vm.json` from the
//! host.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;

pub struct Entry {
    path: PathBuf,
    name: String,
}

/// When the VM that produced an entry booted and powered off (unix seconds,
/// host clock). Written by the host, so trusted.
#[derive(Debug, Deserialize)]
pub struct VmTimes {
    pub booted: Option<i64>,
    pub stopped: i64,
}

/// Entries, oldest first. Names are the host's timestamps.
pub fn entries(spool: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for dirent in fs::read_dir(spool)? {
        let dirent = dirent?;
        let Ok(name) = dirent.file_name().into_string() else { continue };
        if !dirent.file_type()?.is_dir() || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        out.push(Entry { path: dirent.path(), name });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

impl Entry {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn files(&self) -> PathBuf {
        self.path.join("files")
    }

    pub fn vm(&self) -> Result<VmTimes, serde_json::Error> {
        let bytes = fs::read(self.path.join("vm.json")).map_err(serde_json::Error::io)?;
        serde_json::from_slice(&bytes)
    }

    /// Seconds since the VM powered off.
    pub fn age(&self, vm: &VmTimes) -> i64 {
        now() - vm.stopped
    }

    /// Where this entry's files were uploaded, if a previous attempt got that
    /// far (so a retry doesn't upload them again).
    pub fn uploaded(&self) -> Option<String> {
        fs::read_to_string(self.path.join("uploaded")).ok().map(|url| url.trim().to_owned())
    }

    pub fn mark_uploaded(&self, url: &str) -> io::Result<()> {
        fs::write(self.path.join("uploaded"), url)
    }

    pub fn remove(self) -> io::Result<()> {
        fs::remove_dir_all(&self.path)
    }
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("after 1970").as_secs() as i64
}
