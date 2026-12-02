pub mod calendar;
pub mod config;
pub mod itip;
pub mod mailbox;
pub mod mime;
pub mod sync;

/// A server refused the configured credentials.
///
/// Told apart from other failures because trying again soon does not help
/// and gets the service's address banned on servers counting failed logins,
/// as mailcow does.
#[derive(Debug)]
pub struct LoginRefused(pub String);

impl std::fmt::Display for LoginRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoginRefused {}
