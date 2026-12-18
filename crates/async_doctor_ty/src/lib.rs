//! Ty/ruff adapter: the only crate allowed to depend on Astral's ty and ruff crates.

mod cache;
mod db;
mod doctor_system;
mod encoding;
mod env_discovery;
mod env_info;
mod extract;
mod memory;
mod scan;
mod scan_cache;
mod search_paths;
mod site_context;
mod sitepkgs;
pub mod source_lines;
mod timing;
mod twin_resolve;

pub use cache::{CacheCleanStats, clean_cache_dir, default_cache_root};
pub use db::AsyncDoctorDb;
pub use env_info::{discover_scan_environment, discover_scan_environment_with_python};
pub use extract::{discover_python_files, extract_path, extract_path_with_cache};
pub use memory::register_memory_purge_hook;
pub use scan::{ScanOptions, ScanProgress, scan, scan_path, scan_with_progress};
#[cfg(test)]
pub(crate) use scan::{scan_path_with_cache, scan_path_with_options};
pub use site_context::{SiteInspectResult, scan_and_inspect_sites};

#[cfg(test)]
mod hermetic_env;
#[cfg(test)]
mod tests;
