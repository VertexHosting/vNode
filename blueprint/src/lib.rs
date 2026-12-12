#[cfg(feature = "packages")]
mod manifest;
#[cfg(feature = "packages")]
mod package;
mod resolved;

#[cfg(feature = "packages")]
pub use manifest::*;
#[cfg(feature = "packages")]
pub use package::*;
pub use resolved::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("Unsupported blueprint format {0}")]
    Version(u32),
    #[cfg(feature = "packages")]
    #[error("Could not read manifest: {0}")]
    Toml(#[from] toml::de::Error),
    #[cfg(feature = "packages")]
    #[error("Could not write manifest: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[cfg(feature = "packages")]
    #[error("Invalid ZIP package: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
