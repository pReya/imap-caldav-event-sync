//! Ties mailbox and calendar together.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use log::{debug, info, warn};

use crate::{
    calendar::{Calendar, Conflict},
    config::Config,
    itip::{self, Invite, Method, Outcome},
    mailbox::{Mailbox, Seen, Watch},
    mime,
};

/// Checks that the configured calendar can be reached.
///
/// The calendar is otherwise only looked up when an invitation arrives, so
/// a wrong setting would go unnoticed until then.
pub fn check(config: &Config) -> Result<()> {
    let calendar = Calendar::connect(config)?;
    info!("writing to calendar {:?}", calendar.id());
    Ok(())
}

/// Watches the mailbox until a connection fails.
pub fn run(config: &Config) -> Result<()> {
    check(config)?;

    // Watching starts before the first pass, so mail arriving during the
    // pass is announced after it instead of being missed.
    let watch = Watch::open(config)?;
    info!("watching {:?} for invitations", config.imap_folder);

    let result = watch_loop(config, &watch);
    watch.close();
    result
}

fn watch_loop(config: &Config, watch: &Watch) -> Result<()> {
    loop {
        process_pending(config)?;

        // Wait for new mail, re-reading the mailbox now and then in case an
        // announcement got lost.
        let deadline = Instant::now() + config.poll_interval;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if watch.wait(left)? == Seen::NewMail {
                // Mail tends to arrive in bursts: let the burst finish.
                let quiet = Duration::from_secs(2);
                while watch.wait(quiet)? == Seen::NewMail {}
                break;
            }
        }
    }
}

/// Handles every message not yet marked, oldest first.
///
/// Stops at the first message that fails for a reason that may pass, such
/// as an unreachable calendar: handling a later cancellation before the
/// invitation it cancels would leave the event in the calendar.
pub fn process_pending(config: &Config) -> Result<()> {
    let mut mailbox = Mailbox::open(config)?;
    let result = process(config, &mut mailbox);
    mailbox.close();
    result
}

fn process(config: &Config, mailbox: &mut Mailbox) -> Result<()> {
    let pending = mailbox.pending(config.lookback_days)?;
    debug!("{} message(s) to look at", pending.len());

    let mut calendar: Option<Calendar> = None;

    for message in pending {
        let uid = message.uid;

        if message.size > config.max_message_bytes {
            info!(
                "message {uid}: skipped, {} bytes is too large",
                message.size
            );
        } else {
            let raw = mailbox.fetch(uid)?;
            for part in mime::calendar_parts(&raw) {
                let invites = match itip::parse_invites(&part.data, part.method.as_deref()) {
                    Ok(invites) => invites,
                    Err(err) => {
                        warn!("message {uid}: unreadable calendar attachment: {err:#}");
                        continue;
                    }
                };
                for invite in invites {
                    info!("message {uid}: {} for event {}", invite.method, invite.uid);
                    handle(config, &mut calendar, &invite)
                        .with_context(|| format!("message {uid}, event {}", invite.uid))?;
                }
            }
        }

        if !config.dry_run {
            mailbox.mark(uid)?;
        }
    }

    Ok(())
}

fn handle(config: &Config, calendar: &mut Option<Calendar>, invite: &Invite) -> Result<()> {
    let uid = &invite.uid;

    if let Method::Other(_) = invite.method {
        debug!("event {uid}: ignored, method {}", invite.method);
        return Ok(());
    }

    let calendar = match calendar {
        Some(calendar) => calendar,
        None => calendar.insert(Calendar::connect(config)?),
    };

    // A write loses against a concurrent change of the same event (the
    // owner answering in the web interface, say): read again and redo.
    let mut attempts = 0;
    loop {
        attempts += 1;

        let stored = calendar.find(uid)?;
        let outcome = itip::apply(
            stored.as_ref().map(|stored| stored.data.as_slice()),
            invite,
            &config.my_addresses,
        )?;

        let dry = if config.dry_run { " (dry run)" } else { "" };
        match (&outcome, &stored) {
            (Outcome::Skip(reason), _) => {
                info!("event {uid}: {} ignored, {reason}", invite.method);
                return Ok(());
            }
            (Outcome::Put(_), None) => info!("event {uid}: adding to the calendar{dry}"),
            (Outcome::Put(_), Some(_)) => info!("event {uid}: updating{dry}"),
            (Outcome::Delete, _) => info!("event {uid}: removing, it was cancelled{dry}"),
        }

        if config.dry_run {
            return Ok(());
        }

        let written = match (outcome, &stored) {
            (Outcome::Put(data), None) => calendar.create(uid, data),
            (Outcome::Put(data), Some(stored)) => calendar.update(stored, data),
            (Outcome::Delete, Some(stored)) => calendar.delete(stored),
            (Outcome::Delete, None) | (Outcome::Skip(_), _) => Ok(()),
        };

        match written {
            Err(err) if err.is::<Conflict>() && attempts < 3 => {
                debug!("event {uid}: {err}, trying again");
            }
            other => return other,
        }
    }
}
