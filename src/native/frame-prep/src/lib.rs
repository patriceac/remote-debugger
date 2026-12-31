//! The installed desktop loads only the signed maintenance page from the
//! companion DLL. The Rust executable links the application and receiver
//! directly and never loads native code by a path supplied by a caller.
#[cfg(windows)]
mod catalog_sources;
#[cfg(windows)]
mod installer;
#[cfg(windows)]
mod maintenance_client;
#[cfg(windows)]
#[path = "../../desktop-cli/src/user_context.rs"]
mod user_context;

#[cfg(all(windows, feature = "native-host"))]
include!("host.rs");
