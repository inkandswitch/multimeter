//! Uploads to DigitalOcean Spaces with the `aws` CLI, one object at a time
//! with an explicit content type, as Autometer does. Objects are public;
//! the bucket's listing is not.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use thiserror::Error;

pub struct Spaces {
    pub aws: PathBuf,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

impl Spaces {
    /// Public URL of `prefix` (no trailing slash).
    pub fn url(&self, prefix: &str) -> String {
        format!("https://{}.{}.digitaloceanspaces.com/{prefix}", self.bucket, self.region)
    }

    /// Uploads every file of `assets` under `prefix`.
    pub fn upload(&self, assets: &Path, prefix: &str) -> Result<(), Error> {
        let endpoint = format!("https://{}.digitaloceanspaces.com", self.region);
        for (path, key, content_type) in crate::page::files(assets).map_err(Error::Assets)? {
            let status = Command::new(&self.aws)
                .env_clear()
                .env("AWS_ACCESS_KEY_ID", &self.access_key)
                .env("AWS_SECRET_ACCESS_KEY", &self.secret_key)
                .env("AWS_CONFIG_FILE", "/dev/null")
                .env("AWS_SHARED_CREDENTIALS_FILE", "/dev/null")
                .env("AWS_DEFAULT_REGION", "us-east-1") // required by the CLI; Spaces ignores it
                .env("HOME", "/var/empty")
                .arg("s3")
                .arg("cp")
                .arg(&path)
                .arg(format!("s3://{}/{prefix}/{key}", self.bucket))
                .args(["--only-show-errors", "--acl", "public-read", "--content-type", content_type])
                .args(["--endpoint-url", &endpoint])
                .status()
                .map_err(Error::Run)?;
            if !status.success() {
                return Err(Error::Upload(key, status.code()));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("could not list the files to upload")]
    Assets(#[source] std::io::Error),

    #[error("could not run the aws CLI")]
    Run(#[source] std::io::Error),

    #[error("uploading {0} failed (exit {1:?})")]
    Upload(String, Option<i32>),
}
