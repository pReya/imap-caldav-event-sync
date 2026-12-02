//! The IMAP mailbox invitations arrive in.

use std::{num::NonZeroU32, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{Days, Utc};
use io_imap::{
    client::{
        ImapClient, ImapClientStd, ImapClientStdConnectOptions, ImapMailboxWatchStream,
        ImapMailboxWatchStreamOptions,
    },
    rfc3501::{
        fetch::ImapMessageFetchOptions, search::ImapMessageSearchOptions,
        store::ImapMessageStoreOptions,
    },
    types::{
        core::{Atom, Vec1},
        datetime::NaiveDate,
        fetch::{MacroOrMessageDataItemNames, MessageDataItem, MessageDataItemName},
        flag::{Flag, FlagPerm, StoreType},
        mailbox::Mailbox as MailboxName,
        response::Capability,
        search::SearchKey,
        sequence::SequenceSet,
    },
};
use io_sasl::{mechanism::Sasl, rfc4616::plain::SaslPlainCreds};
use log::{debug, warn};

use crate::{LoginRefused, config::Config};

/// A message waiting to be looked at.
#[derive(Clone, Copy, Debug)]
pub struct Pending {
    pub uid: NonZeroU32,
    pub size: u32,
}

/// An authenticated connection with the configured folder selected.
pub struct Mailbox {
    client: ImapClientStd,
    keyword: Atom<'static>,
}

fn connect(config: &Config) -> Result<(ImapClientStd, Vec<Capability<'static>>)> {
    let mut opts = ImapClientStdConnectOptions {
        sasl: Some(Sasl::Plain(SaslPlainCreds {
            authzid: None,
            authcid: config.imap_user.clone(),
            passwd: config.imap_password.clone().into(),
        })),
        ..Default::default()
    };
    opts.session.starttls = config.imap_starttls;

    ImapClientStd::connect(&config.imap_url, opts).map_err(|err| {
        // A NO or BAD while opening the session is the server's answer to
        // the credentials; anything else is the connection.
        let err = match err.status() {
            Some(_) => anyhow::Error::new(LoginRefused(err.to_string())),
            None => anyhow::Error::new(err),
        };
        err.context("cannot log in to the IMAP server")
    })
}

fn folder(config: &Config) -> Result<MailboxName<'static>> {
    MailboxName::try_from(config.imap_folder.clone())
        .map_err(|err| anyhow!("IMAP_FOLDER {:?} is not usable: {err}", config.imap_folder))
}

impl Mailbox {
    pub fn open(config: &Config) -> Result<Self> {
        let (mut client, _) = connect(config)?;

        let selected = client
            .select(folder(config)?, Default::default())
            .with_context(|| format!("cannot open folder {:?}", config.imap_folder))?
            .data;

        let keyword = Atom::try_from(config.keyword.clone())
            .map_err(|err| anyhow!("PROCESSED_KEYWORD is not usable: {err}"))?;

        // Without room for its own keyword the service would look at every
        // message again and again.
        if let Some(permanent) = &selected.permanent_flags {
            let allowed = permanent.iter().any(|flag| match flag {
                FlagPerm::Asterisk => true,
                FlagPerm::Flag(Flag::Keyword(known)) => {
                    known.as_ref().eq_ignore_ascii_case(keyword.as_ref())
                }
                FlagPerm::Flag(_) => false,
            });
            if !allowed {
                bail!(
                    "folder {:?} does not let clients store the keyword {:?}",
                    config.imap_folder,
                    config.keyword
                );
            }
        }

        Ok(Self { client, keyword })
    }

    /// The messages of the last `days` days not yet marked as handled,
    /// oldest first.
    pub fn pending(&mut self, days: u32) -> Result<Vec<Pending>> {
        let since = Utc::now()
            .date_naive()
            .checked_sub_days(Days::new(u64::from(days)))
            .ok_or_else(|| anyhow!("LOOKBACK_DAYS is too large"))?;

        let criteria = vec![
            SearchKey::Undeleted,
            SearchKey::Unkeyword(self.keyword.clone()),
            SearchKey::Since(NaiveDate::try_from(since).map_err(|err| anyhow!("{err}"))?),
        ];
        let criteria = Vec1::try_from(criteria).map_err(|err| anyhow!("{err}"))?;

        let opts = ImapMessageSearchOptions { uid: true };

        let mut uids = self
            .client
            .search(criteria, opts)
            .context("cannot search the folder")?
            .data;
        uids.sort_unstable();
        uids.dedup();

        if uids.is_empty() {
            return Ok(Vec::new());
        }

        let opts = ImapMessageFetchOptions {
            uid: true,
            ..Default::default()
        };

        let items = MacroOrMessageDataItemNames::MessageDataItemNames(vec![
            MessageDataItemName::Uid,
            MessageDataItemName::Rfc822Size,
        ]);
        let fetched = self
            .client
            .fetch(sequence_set(&uids)?, items, opts)
            .context("cannot read message sizes")?
            .data;

        let mut pending = Vec::with_capacity(uids.len());
        for items in fetched.values() {
            let mut uid = None;
            let mut size = None;
            for item in items.as_ref() {
                match item {
                    MessageDataItem::Uid(value) => uid = Some(*value),
                    MessageDataItem::Rfc822Size(value) => size = Some(*value),
                    _ => {}
                }
            }
            if let (Some(uid), Some(size)) = (uid, size)
                && uids.binary_search(&uid).is_ok()
            {
                pending.push(Pending { uid, size });
            }
        }
        pending.sort_unstable_by_key(|message| message.uid);

        Ok(pending)
    }

    /// The whole message, read without marking it as seen.
    pub fn fetch(&mut self, uid: NonZeroU32) -> Result<Vec<u8>> {
        let mut raw = Vec::new();
        self.client
            .fetch_body_stream(uid, true, &mut raw)
            .with_context(|| format!("cannot read message {uid}"))?;
        Ok(raw)
    }

    /// Marks a message as handled.
    pub fn mark(&mut self, uid: NonZeroU32) -> Result<()> {
        let opts = ImapMessageStoreOptions { uid: true };

        self.client
            .store(
                sequence_set(&[uid])?,
                StoreType::Add,
                vec![Flag::Keyword(self.keyword.clone())],
                opts,
            )
            .with_context(|| format!("cannot mark message {uid} as handled"))?;
        Ok(())
    }

    pub fn close(mut self) {
        if let Err(err) = self.client.logout() {
            debug!("logout failed: {err}");
        }
    }
}

fn sequence_set(uids: &[NonZeroU32]) -> Result<SequenceSet> {
    let list: Vec<String> = uids.iter().map(ToString::to_string).collect();
    SequenceSet::try_from(list.join(",").as_str()).map_err(|err| anyhow!("{err}"))
}

/// A second connection that waits for the server to announce new mail.
pub struct Watch {
    stream: ImapMailboxWatchStream,
}

/// What a [`Watch`] saw while waiting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Seen {
    NewMail,
    Nothing,
}

impl Watch {
    pub fn open(config: &Config) -> Result<Self> {
        let (client, capabilities) = connect(config)?;

        let stream = client
            .watch_mailbox(
                folder(config)?,
                &capabilities,
                ImapMailboxWatchStreamOptions::default(),
            )
            .context("cannot watch the folder")?;

        if stream.wait_opened(Duration::from_secs(60)).is_err() {
            // The reason, when the server gave one, is the stream's first item.
            match stream.try_recv() {
                Ok(Err(err)) => return Err(err).context("cannot watch the folder"),
                _ => bail!("the IMAP server did not open the folder for watching"),
            }
        }

        Ok(Self { stream })
    }

    /// Waits up to `timeout` for new mail. Fails when the connection is gone.
    pub fn wait(&self, timeout: Duration) -> Result<Seen> {
        use io_imap::watch::ImapMailboxWatchEvent::EnvelopeAdded;
        use std::sync::mpsc::RecvTimeoutError;

        match self.stream.recv_timeout(timeout) {
            Ok(Ok(EnvelopeAdded { .. })) => Ok(Seen::NewMail),
            Ok(Ok(_)) => Ok(Seen::Nothing),
            Ok(Err(err)) => Err(err).context("watching the folder failed"),
            Err(RecvTimeoutError::Timeout) => Ok(Seen::Nothing),
            Err(RecvTimeoutError::Disconnected) => bail!("the watching connection closed"),
        }
    }

    pub fn close(self) {
        if let Err(err) = self.stream.close() {
            warn!("closing the watching connection failed: {err}");
        }
    }
}
