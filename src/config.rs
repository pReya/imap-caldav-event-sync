//! Configuration, read from the environment.

use std::{env, fs, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use url::Url;

use crate::itip::normalize_address;

#[derive(Clone)]
pub struct Config {
    /// `imaps://host[:port]` for implicit TLS, `imap://host[:port]` for
    /// plain TCP (upgraded when `imap_starttls` is set).
    pub imap_url: Url,
    pub imap_starttls: bool,
    pub imap_user: String,
    pub imap_password: String,
    pub imap_folder: String,
    /// The CalDAV server, e.g. `https://mail.example.org/SOGo/dav/`.
    pub caldav_url: Url,
    pub caldav_user: String,
    pub caldav_password: String,
    /// The calendar's id: the last segment of its URL.
    pub caldav_calendar: String,
    /// The addresses invitations reach the mailbox owner under, lower case.
    pub my_addresses: Vec<String>,
    /// The IMAP keyword marking a message as handled.
    pub keyword: String,
    /// Only messages delivered this many days back are looked at.
    pub lookback_days: u32,
    /// How often the mailbox is re-read when the server announces nothing.
    pub poll_interval: Duration,
    /// Messages larger than this are not downloaded.
    pub max_message_bytes: u32,
    /// Log what would be done, without touching calendar or mailbox.
    pub dry_run: bool,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let imap_url = url("IMAP_URL", "imaps")?;
        if !matches!(imap_url.scheme(), "imap" | "imaps") {
            bail!("IMAP_URL must start with imaps:// or imap://");
        }

        let caldav_url = url("CALDAV_URL", "https")?;
        if !matches!(caldav_url.scheme(), "http" | "https") {
            bail!("CALDAV_URL must start with https:// or http://");
        }

        let imap_user = required("IMAP_USER")?;
        let imap_password = secret("IMAP_PASSWORD")?
            .ok_or_else(|| anyhow!("IMAP_PASSWORD or IMAP_PASSWORD_FILE must be set"))?;

        let caldav_user = optional("CALDAV_USER").unwrap_or_else(|| imap_user.clone());
        let caldav_password = secret("CALDAV_PASSWORD")?.unwrap_or_else(|| imap_password.clone());

        let my_addresses: Vec<String> = optional("MY_ADDRESSES")
            .unwrap_or_else(|| imap_user.clone())
            .split(',')
            .map(normalize_address)
            .filter(|address| !address.is_empty())
            .collect();
        if my_addresses.iter().any(|address| !address.contains('@')) {
            bail!("MY_ADDRESSES must list mail addresses (IMAP_USER is not one, so set it)");
        }

        let keyword = optional("PROCESSED_KEYWORD").unwrap_or_else(|| "InviteSynced".to_owned());
        let atom = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'$' | b'_' | b'-');
        if keyword.is_empty() || !keyword.bytes().all(atom) {
            bail!("PROCESSED_KEYWORD may only hold letters, digits, $, _ and -");
        }

        Ok(Self {
            imap_url,
            imap_starttls: flag("IMAP_STARTTLS")?,
            imap_user,
            imap_password,
            imap_folder: optional("IMAP_FOLDER").unwrap_or_else(|| "INBOX".to_owned()),
            caldav_url,
            caldav_user,
            caldav_password,
            caldav_calendar: optional("CALDAV_CALENDAR").unwrap_or_else(|| "personal".to_owned()),
            my_addresses,
            keyword,
            lookback_days: number("LOOKBACK_DAYS", 3)?,
            poll_interval: Duration::from_secs(number("POLL_INTERVAL_SECS", 900)?.max(30)),
            max_message_bytes: number("MAX_MESSAGE_BYTES", 25 * 1024 * 1024)?,
            dry_run: flag("DRY_RUN")?,
        })
    }
}

fn optional(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn required(name: &str) -> Result<String> {
    optional(name).ok_or_else(|| anyhow!("{name} must be set"))
}

/// Reads a URL, taking a value without a scheme ("mail.example.org") as one
/// of the secure `scheme`.
fn url(name: &str, scheme: &str) -> Result<Url> {
    let value = required(name)?;
    let full = match value.contains("://") {
        true => value.clone(),
        false => format!("{scheme}://{value}"),
    };
    full.parse()
        .with_context(|| format!("{name} {value:?} is not a URL"))
}

/// Reads a secret from `NAME`, or from the file `NAME_FILE` points to.
fn secret(name: &str) -> Result<Option<String>> {
    // Not trimmed like other values: a password may start or end in a space.
    if let Ok(value) = env::var(name)
        && !value.is_empty()
    {
        return Ok(Some(value));
    }

    let Some(path) = optional(&format!("{name}_FILE")) else {
        return Ok(None);
    };
    let value = fs::read_to_string(&path).with_context(|| format!("cannot read {path}"))?;
    Ok(Some(value.trim_end_matches(['\r', '\n']).to_owned()))
}

fn flag(name: &str) -> Result<bool> {
    match optional(name)
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        None | Some("0" | "false" | "no" | "off") => Ok(false),
        Some("1" | "true" | "yes" | "on") => Ok(true),
        Some(other) => bail!("{name} must be true or false, not {other:?}"),
    }
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> Result<T> {
    match optional(name) {
        None => Ok(default),
        Some(value) => value
            .parse()
            .map_err(|_| anyhow!("{name} must be a number, not {value:?}")),
    }
}
