#![forbid(unsafe_code)]

mod data;
mod encryption;
mod postgres;
mod snapshot;

pub use data::{BackupPaths, DataArchiveDatabase, backup_data_directory, restore_data_directory};
pub use encryption::{archive_reader, encrypt_stream};
pub use postgres::{
    POSTGRES_DUMP_ENTRY, backup_postgres_dump, open_postgres_dump, restore_postgres_dump,
    verify_backup, write_postgres_dump,
};
pub use snapshot::{SnapshotDatabase, create_scheduled_archive};
