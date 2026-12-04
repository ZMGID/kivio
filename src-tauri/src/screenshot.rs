use std::{fs, path::Path};

pub use crate::app_data::temp_files::cleanup_orphan_temp_files;

/// Remove a temporary screenshot after its last use.
pub fn cleanup_temp_file(path: &Path) {
    let _ = fs::remove_file(path);
}
