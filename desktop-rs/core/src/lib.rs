//! CogNotez core: everything that is not UI. Mirrors desktop-v5/src/main (no Electron there either).
pub mod ai;
pub mod crypto;
pub mod db;
pub mod guards;
pub mod hlc;
pub mod backup;
pub mod bulk;
pub mod export;
pub mod import;
pub mod media;
pub mod secrets;
pub mod model;
pub mod store;

pub use store::Store;

#[cfg(test)]
mod tests;
pub mod templates;
pub mod text;
