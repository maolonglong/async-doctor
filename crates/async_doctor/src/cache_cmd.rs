//! `async-doctor cache <clean|dir>` subcommand.

use std::process::ExitCode;

use anyhow::Context;
use async_doctor_core::EXIT_OK;

use crate::args::CacheCommand;

pub fn run_cache(action: CacheCommand) -> anyhow::Result<ExitCode> {
    let root = async_doctor_ty::default_cache_root();
    match action {
        CacheCommand::Dir => {
            println!("{}", root.display());
            Ok(ExitCode::from(EXIT_OK as u8))
        }
        CacheCommand::Clean => {
            let stats = async_doctor_ty::clean_cache_dir(&root)
                .with_context(|| format!("failed to clear cache at `{}`", root.display()))?;
            if !stats.existed {
                println!("no cache found at {}", stats.path.display());
            } else {
                let unit = if stats.files_removed == 1 {
                    "file"
                } else {
                    "files"
                };
                println!(
                    "cleared cache at {} (removed {} {unit}, freed {})",
                    stats.path.display(),
                    stats.files_removed,
                    format_bytes(stats.bytes_removed),
                );
            }
            Ok(ExitCode::from(EXIT_OK as u8))
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::format_bytes;

    #[test]
    fn formats_human_readable_byte_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");
    }
}
