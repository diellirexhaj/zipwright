//! Packs and unpacks zip files on all cores, and unpacks RAR and 7z. Unpacking a zip file can free the archive piece by piece, so that
//! archive and files never have to fit on the disk together.

pub mod deflate;
pub mod disk;
mod journal;
pub mod names;
pub mod other;
pub mod pack;
pub mod progress;
pub mod secret;
pub mod text;
pub mod unpack;
pub mod zip;
mod zone;

pub use progress::Progress;
