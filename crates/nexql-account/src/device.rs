use std::fs;
use std::path::Path;

use uuid::Uuid;

use crate::error::AccountError;

const DEVICE_ID_FILE: &str = "device_id";

/// Returns the persistent installation device ID from `data_dir/device_id`,
/// creating it with `0600` permissions if absent.
pub fn load_or_create_device_id(data_dir: &Path) -> Result<String, AccountError> {
    let path = data_dir.join(DEVICE_ID_FILE);
    if path.exists() {
        let raw = fs::read_to_string(&path)?;
        let trimmed = raw.trim();
        if Uuid::parse_str(trimmed).is_ok() {
            return Ok(trimmed.to_string());
        }
    }

    fs::create_dir_all(data_dir)?;
    let id = Uuid::new_v4().to_string();
    nexql_hub::write_private_atomic(&path, format!("{id}\n").as_bytes())?;
    Ok(id)
}
