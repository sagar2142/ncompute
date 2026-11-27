//! Bounded binary files for jobs. File contents are never printed in debug output.

use base64::{Engine, engine::general_purpose::STANDARD};
use nc_core::workspace::{MAX_FILE_BYTES, MAX_FILES, validate_paths};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DATASET_CHUNK_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_DATASET_BYTES: usize = 2 * 1024 * 1024 * 1024;
pub const LEGACY_DATASET_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetFile {
    pub path: String,
    pub bytes: usize,
    pub chunks: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobFiles(pub BTreeMap<String, String>);

impl std::fmt::Debug for JobFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobFiles")
            .field("count", &self.0.len())
            .finish()
    }
}

impl JobFiles {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn decode(&self) -> Result<BTreeMap<String, Vec<u8>>, String> {
        self.decode_bounded(MAX_FILE_BYTES)
    }

    pub fn decode_bounded(&self, limit: usize) -> Result<BTreeMap<String, Vec<u8>>, String> {
        if self.0.len() > MAX_FILES {
            return Err(format!("A job may contain at most {MAX_FILES} files."));
        }
        validate_paths(self.0.keys().map(String::as_str))?;
        let mut remaining = limit;
        let mut decoded = BTreeMap::new();
        for (path, encoded) in &self.0 {
            if encoded.len() > remaining.div_ceil(3) * 4 {
                return Err(format!(
                    "Input files exceed the {} MiB limit.",
                    limit / 1024 / 1024
                ));
            }
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| format!("Invalid file data for {path:?}."))?;
            remaining = remaining.checked_sub(bytes.len()).ok_or_else(|| {
                format!("Input files exceed the {} MiB limit.", limit / 1024 / 1024)
            })?;
            decoded.insert(path.clone(), bytes);
        }
        Ok(decoded)
    }

    pub fn summary(&self) -> Vec<FileInfo> {
        self.0
            .iter()
            .map(|(path, contents)| FileInfo {
                path: path.clone(),
                bytes: (contents.len() / 4 * 3).saturating_sub(
                    contents
                        .as_bytes()
                        .iter()
                        .rev()
                        .take_while(|c| **c == b'=')
                        .count(),
                ),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    pub path: String,
    pub bytes: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct WorkspaceFiles {
    pub project: Vec<FileInfo>,
    pub inline: Vec<FileInfo>,
    pub outputs: Vec<FileInfo>,
    pub output_warning: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct JobFileDownload {
    pub path: String,
    pub data: String,
}
