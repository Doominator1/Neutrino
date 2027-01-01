use core::fmt;

/// Every failure carries a human-readable "what we were doing" plus the
/// underlying cause. Setup errors are fatal and printed as-is.
#[derive(Debug)]
pub struct Error(pub String);

pub type Result<T> = core::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error(s)
    }
}

/// Adds context to Windows API errors: `dxgi.Foo().ctx("Foo")?`.
pub trait Context<T> {
    fn ctx(self, what: &str) -> Result<T>;
}

impl<T> Context<T> for windows::core::Result<T> {
    fn ctx(self, what: &str) -> Result<T> {
        self.map_err(|e| Error(format!("{what}: {e} (0x{:08X})", e.code().0 as u32)))
    }
}

pub fn fail<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error(msg.into()))
}
