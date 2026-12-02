//! The CalDAV calendar events are written to.

use std::{error::Error, fmt};

use anyhow::{Context, Result, bail};
use io_http::rfc7617::basic::HttpAuthBasic;
use io_webdav::{
    client::{WebdavClientStd, WebdavClientStdError},
    rfc4918::{WebdavAuth, send::WebdavSendError},
};
use log::{debug, warn};

use crate::{LoginRefused, config::Config, itip::event_uids};

/// The stored event changed between reading and writing it: read it again.
#[derive(Debug)]
pub struct Conflict;

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the event changed on the server in the meantime")
    }
}

impl Error for Conflict {}

/// A calendar object as the server holds it.
#[derive(Clone, Debug)]
pub struct Stored {
    /// The resource name inside the calendar.
    pub id: String,
    pub etag: Option<String>,
    pub data: Vec<u8>,
}

pub struct Calendar {
    client: WebdavClientStd,
    id: String,
    /// Whether the server answered a search by UID usefully so far.
    uid_search: bool,
}

impl Calendar {
    pub fn connect(config: &Config) -> Result<Self> {
        let auth = WebdavAuth::Basic(HttpAuthBasic::new(
            config.caldav_user.clone(),
            config.caldav_password.clone(),
        ));

        let mut client = WebdavClientStd::connect(&config.caldav_url, auth, Default::default())
            .context("cannot connect to the CalDAV server")?;
        client.user_agent =
            concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")).to_owned();

        let home = client.calendar_home_set().map_err(|err| {
            let err = match status(&err) {
                Some(401) => anyhow::Error::new(LoginRefused(err.to_string())),
                _ => anyhow::Error::new(err),
            };
            err.context("cannot find the calendars on the CalDAV server")
        })?;
        let calendars = client.list_calendars().context("cannot list calendars")?;

        // Servers such as SOGo give calendars ids nobody would type, so the
        // name shown in the interface is accepted as well.
        let wanted = &config.caldav_calendar;
        let by_name: Vec<&str> = calendars
            .iter()
            .filter(|cal| cal.display_name.as_deref() == Some(wanted.as_str()))
            .map(|cal| cal.id.as_str())
            .collect();

        let id = if calendars.iter().any(|cal| &cal.id == wanted) {
            wanted.clone()
        } else if let [id] = by_name[..] {
            id.to_owned()
        } else {
            let known: Vec<String> = calendars
                .iter()
                .map(|cal| match &cal.display_name {
                    Some(name) => format!("{} ({name})", cal.id),
                    None => cal.id.clone(),
                })
                .collect();
            let problem = match by_name.len() {
                0 => "no calendar",
                _ => "more than one calendar named",
            };
            bail!(
                "{problem} {wanted:?} under {home}; there are: {}",
                known.join(", ")
            );
        };
        Ok(Self {
            client,
            id,
            uid_search: true,
        })
    }

    /// The id of the calendar written to.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The stored calendar object holding the event `uid`, if any.
    pub fn find(&mut self, uid: &str) -> Result<Option<Stored>> {
        // Events this service created are named after their UID.
        let id = resource_id(uid);
        match self.client.read_item(&self.id, &id) {
            Ok(item) if event_uids(&item.data).iter().any(|other| other == uid) => {
                return Ok(Some(Stored {
                    id,
                    etag: item.etag,
                    data: item.data,
                }));
            }
            Ok(_) => {}
            Err(err) if status(&err) == Some(404) => {}
            Err(err) => return Err(err).context("cannot read the event"),
        }

        // Anything else, such as an event the owner already added by hand,
        // can have any name: ask the server for the UID.
        if self.uid_search {
            let filter = format!(
                "<C:comp-filter name=\"VEVENT\"><C:prop-filter name=\"UID\">\
                 <C:text-match collation=\"i;octet\">{}</C:text-match>\
                 </C:prop-filter></C:comp-filter>",
                xml_escape(uid)
            );
            match self.client.list_items(&self.id, &filter) {
                Ok(list) => return Ok(pick(list.items, uid)),
                Err(err) => {
                    warn!("calendar cannot be searched by UID, reading it whole instead: {err}");
                    self.uid_search = false;
                }
            }
        }

        self.scan(uid)
    }

    /// Looks for `uid` by reading every event of the calendar.
    fn scan(&mut self, uid: &str) -> Result<Option<Stored>> {
        let list = self
            .client
            .list_items(&self.id, "<C:comp-filter name=\"VEVENT\"/>")
            .context("cannot list the calendar's events")?;
        if list.truncated {
            warn!("the server listed only part of the calendar");
        }
        Ok(pick(list.items, uid))
    }

    /// Stores a new event. Fails with [`Conflict`] when it exists by now.
    pub fn create(&mut self, uid: &str, data: Vec<u8>) -> Result<()> {
        let id = resource_id(uid);
        debug!("creating {id}");
        match self.client.create_item(&self.id, &id, data) {
            Ok(_) => Ok(()),
            Err(err) if err.is_duplicate_uid() || status(&err) == Some(412) => {
                // The UID exists under a name the search did not turn up.
                self.uid_search = false;
                Err(Conflict.into())
            }
            Err(err) => Err(err).context("cannot create the event"),
        }
    }

    /// Replaces a stored event, unless it changed since it was read.
    pub fn update(&mut self, stored: &Stored, data: Vec<u8>) -> Result<()> {
        debug!("updating {}", stored.id);
        match self
            .client
            .update_item(&self.id, &stored.id, data, stored.etag.as_deref())
        {
            Ok(_) => Ok(()),
            Err(err) if status(&err) == Some(412) => Err(Conflict.into()),
            Err(err) => Err(err).context("cannot update the event"),
        }
    }

    /// Removes a stored event, unless it changed since it was read.
    pub fn delete(&mut self, stored: &Stored) -> Result<()> {
        debug!("deleting {}", stored.id);
        match self
            .client
            .delete_item(&self.id, &stored.id, stored.etag.as_deref())
        {
            Ok(()) => Ok(()),
            Err(err) if status(&err) == Some(404) => Ok(()),
            Err(err) if status(&err) == Some(412) => Err(Conflict.into()),
            Err(err) => Err(err).context("cannot delete the event"),
        }
    }
}

/// The entry holding exactly `uid`: a text match also finds longer UIDs,
/// and a server not knowing the filter may answer with everything.
fn pick<I>(items: I, uid: &str) -> Option<Stored>
where
    I: IntoIterator<Item = io_webdav::rfc4791::item::CaldavItemEntry>,
{
    items
        .into_iter()
        .find(|item| event_uids(&item.data).iter().any(|other| other == uid))
        .map(|item| Stored {
            id: item.id,
            etag: item.etag,
            data: item.data,
        })
}

fn status(err: &WebdavClientStdError) -> Option<u16> {
    match err {
        WebdavClientStdError::Send(WebdavSendError::HttpStatus { status, .. }) => Some(*status),
        _ => None,
    }
}

/// The resource name a new event is stored under.
pub fn resource_id(uid: &str) -> String {
    let mut name: String = uid
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c,
            '.' | '_' | '-' | '@' => c,
            _ => '_',
        })
        .take(150)
        .collect();

    // A UID that had to be changed could now collide with another one.
    if name != uid {
        let hash = uid.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        name.push_str(&format!("-{hash:016x}"));
    }

    let name = name.trim_start_matches('.');
    format!("{name}.ics")
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_uid_names_its_resource() {
        assert_eq!(resource_id("abc-123@google.com"), "abc-123@google.com.ics");
    }

    #[test]
    fn unsafe_uid_is_cleaned_and_stays_distinct() {
        let a = resource_id("../a b");
        let b = resource_id("../a_b");
        assert!(!a.contains('/') && !a.contains(' ') && !a.starts_with('.'));
        assert_ne!(a, b);
        assert!(resource_id(&"x".repeat(500)).len() < 200);
    }

    #[test]
    fn uid_is_escaped_for_xml() {
        assert_eq!(xml_escape("a<b>&\"c"), "a&lt;b&gt;&amp;&quot;c");
    }
}
