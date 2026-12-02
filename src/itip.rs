//! Invitation handling: turns an incoming scheduling message (iTIP,
//! RFC 5546) and the event currently stored in the calendar, if any, into
//! the change to make. Pure: no network, no clock.

use std::fmt;

use anyhow::{Result, anyhow, bail};
use ical::tree::{
    cst::{IcalCst, IcalItem},
    leaf::IcalLeaf,
    line::IcalLine,
    param::node::IcalParamNode,
};

type Cal = IcalCst<'static>;

/// The scheduling methods this service distinguishes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Method {
    Request,
    Cancel,
    /// REPLY, COUNTER, PUBLISH, ... or none at all: never acted on.
    Other(String),
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request => f.write_str("REQUEST"),
            Self::Cancel => f.write_str("CANCEL"),
            Self::Other(method) if method.is_empty() => f.write_str("(none)"),
            Self::Other(method) => f.write_str(method),
        }
    }
}

/// The part of a scheduling message that concerns one event: every
/// component sharing one UID, with the time zones they may refer to.
#[derive(Clone, Debug)]
pub struct Invite {
    pub method: Method,
    pub uid: String,
    /// A VCALENDAR without METHOD holding the VTIMEZONEs and this UID's
    /// VEVENTs: what gets stored when the event is new.
    cal: Cal,
}

/// What to do with the calendar for one [`Invite`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Store these bytes as the event, replacing what is there.
    Put(Vec<u8>),
    /// Remove the stored event.
    Delete,
    /// Leave the calendar alone, for the reason given.
    Skip(String),
}

/// Splits a calendar payload into one [`Invite`] per event UID.
///
/// `mime_method` is the `method` parameter of the MIME part, used when the
/// calendar itself carries no METHOD.
pub fn parse_invites(ics: &[u8], mime_method: Option<&str>) -> Result<Vec<Invite>> {
    let root = parse_calendar(ics)?;

    let method = prop(&root, "METHOD")
        .map(value)
        .or_else(|| mime_method.map(str::to_owned))
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    let method = match method.as_str() {
        "REQUEST" => Method::Request,
        "CANCEL" => Method::Cancel,
        _ => Method::Other(method),
    };

    let mut uids: Vec<String> = Vec::new();
    for event in events(&root) {
        let uid = uid_of(event).ok_or_else(|| anyhow!("VEVENT without UID"))?;
        if !uids.contains(&uid) {
            uids.push(uid);
        }
    }

    let invites = uids
        .into_iter()
        .map(|uid| {
            let mut cal = root.clone();
            cal.items.retain(|item| match item {
                IcalItem::Prop(line) => !is_named(line, "METHOD"),
                IcalItem::Component(child) if is_kind(child, "VTIMEZONE") => true,
                IcalItem::Component(child) if is_kind(child, "VEVENT") => {
                    uid_of(child).as_deref() == Some(&uid)
                }
                IcalItem::Component(_) => false,
                IcalItem::Opaque(_) => false,
            });
            Invite {
                method: method.clone(),
                uid,
                cal,
            }
        })
        .collect();

    Ok(invites)
}

/// The UIDs of the events in a stored calendar object.
pub fn event_uids(ics: &[u8]) -> Vec<String> {
    match parse_calendar(ics) {
        Ok(root) => events(&root).filter_map(uid_of).collect(),
        Err(_) => Vec::new(),
    }
}

/// Decides what an invite does to the calendar.
///
/// `existing` is the stored calendar object carrying the invite's UID, when
/// there is one. `me` lists the mailbox owner's addresses, lower case.
pub fn apply(existing: Option<&[u8]>, invite: &Invite, me: &[String]) -> Result<Outcome> {
    match invite.method {
        Method::Request => apply_request(existing, invite, me),
        Method::Cancel => apply_cancel(existing, invite),
        Method::Other(_) => Ok(skip(format!("method {} is not handled", invite.method))),
    }
}

fn apply_request(existing: Option<&[u8]>, invite: &Invite, me: &[String]) -> Result<Outcome> {
    let incoming: Vec<&Cal> = events(&invite.cal).collect();

    let organizer = incoming.iter().find_map(|event| organizer_of(event));
    let Some(organizer) = organizer else {
        return Ok(skip("invitation names no organizer"));
    };
    if me.contains(&organizer) {
        return Ok(skip("mailbox owner is the organizer"));
    }

    let invited = incoming
        .iter()
        .any(|event| attendees(event).any(|line| me.contains(&address(line))));
    if !invited {
        return Ok(skip("mailbox owner is not among the attendees"));
    }

    let Some(existing) = existing else {
        return Ok(Outcome::Put(invite.cal.to_bytes()));
    };

    let mut stored = parse_calendar(existing)?;
    if let Some(reason) = organizer_mismatch(&stored, &organizer) {
        return Ok(skip(reason));
    }

    let mut changed = false;

    for event in incoming {
        let rid = recurrence_id(event);
        let position = stored.items.iter().position(|item| match item {
            IcalItem::Component(child) => is_kind(child, "VEVENT") && recurrence_id(child) == rid,
            _ => false,
        });

        let mut event = event.clone();

        match position {
            Some(position) => {
                let IcalItem::Component(old) = &stored.items[position] else {
                    unreachable!("position only matches components");
                };
                if sequence(&event) < sequence(old) {
                    continue;
                }
                if sequence(&event) == sequence(old) {
                    keep_participation(&mut event, old, me);
                }
                keep_alarms(&mut event, old);
                stored.items[position] = IcalItem::Component(Box::new(event));
            }
            None => {
                stored.push_component(event);
            }
        }

        changed = true;
    }

    if !changed {
        return Ok(skip("stored event is newer than the invitation"));
    }

    add_missing_timezones(&mut stored, &invite.cal);

    let bytes = stored.to_bytes();
    if bytes == existing {
        return Ok(skip("stored event is already up to date"));
    }

    Ok(Outcome::Put(bytes))
}

fn apply_cancel(existing: Option<&[u8]>, invite: &Invite) -> Result<Outcome> {
    let Some(existing) = existing else {
        return Ok(skip("cancelled event is not in the calendar"));
    };

    let mut stored = parse_calendar(existing)?;

    let organizer = events(&invite.cal).find_map(organizer_of);
    let Some(organizer) = organizer else {
        return Ok(skip("cancellation names no organizer"));
    };
    if let Some(reason) = organizer_mismatch(&stored, &organizer) {
        return Ok(skip(reason));
    }

    let mut changed = false;

    for cancel in events(&invite.cal) {
        let Some(rid_line) = prop(cancel, "RECURRENCE-ID") else {
            // The whole event is cancelled.
            let newest = events(&stored).map(sequence).max().unwrap_or(0);
            if sequence(cancel) < newest {
                return Ok(skip("stored event is newer than the cancellation"));
            }
            return Ok(Outcome::Delete);
        };

        if has_param(rid_line, "RANGE") {
            return Ok(skip(
                "cancelling this and all following occurrences is not supported",
            ));
        }

        let rid = Some(value(rid_line));

        let stale = events(&stored)
            .any(|event| recurrence_id(event) == rid && sequence(cancel) < sequence(event));
        if stale {
            continue;
        }

        // Drop the occurrence's own component, then exclude the occurrence
        // from the series so it does not reappear at its original time.
        let before = stored.items.len();
        stored.items.retain(|item| match item {
            IcalItem::Component(child) => {
                !(is_kind(child, "VEVENT") && recurrence_id(child) == rid)
            }
            _ => true,
        });
        changed |= stored.items.len() != before;

        if let Some(master) = master_mut(&mut stored) {
            changed |= exclude_occurrence(master, rid_line)?;
        }
    }

    if !changed {
        return Ok(skip("cancellation changes nothing"));
    }
    if events(&stored).next().is_none() {
        return Ok(Outcome::Delete);
    }

    Ok(Outcome::Put(stored.to_bytes()))
}

/// Why an invite from `organizer` may not touch `stored`, if it may not.
///
/// A message can only change an event its organizer already owns: without
/// this, anyone knowing an event's UID could rewrite or cancel it.
fn organizer_mismatch(stored: &Cal, organizer: &str) -> Option<String> {
    match events(stored).find_map(organizer_of) {
        None => Some("stored event has no organizer, so it is not an invitation".to_owned()),
        Some(stored) if stored != organizer => Some(format!(
            "organizer {organizer} does not match the stored event's organizer {stored}"
        )),
        Some(_) => None,
    }
}

/// Carries the owner's answer (PARTSTAT) over from `old`: an update that
/// does not raise SEQUENCE is not a reason to ask again (RFC 5546 §3.2.2.1).
fn keep_participation(event: &mut Cal, old: &Cal, me: &[String]) {
    for item in &mut event.items {
        let IcalItem::Prop(line) = item else { continue };
        if !is_named(line, "ATTENDEE") || !me.contains(&address(line)) {
            continue;
        }

        let who = address(line);
        let answer = attendees(old)
            .find(|old| address(old) == who)
            .and_then(|old| param(old, "PARTSTAT"));
        let Some(answer) = answer else { continue };

        match line
            .params
            .iter_mut()
            .find(|param| param.name.get().eq_ignore_ascii_case("PARTSTAT"))
        {
            Some(param) => param.values = vec![IcalLeaf(answer.into())],
            None => line.params.push(IcalParamNode {
                name: IcalLeaf("PARTSTAT".into()),
                values: vec![IcalLeaf(answer.into())],
                escaper: Default::default(),
            }),
        }
        // The line changed length, so its recorded folding no longer fits.
        line.wire = Default::default();
    }
}

/// Carries reminders the owner set on `old` over to its replacement, when
/// the replacement brings none of its own.
fn keep_alarms(event: &mut Cal, old: &Cal) {
    let has_alarm = |cal: &Cal| {
        cal.items
            .iter()
            .any(|item| matches!(item, IcalItem::Component(child) if is_kind(child, "VALARM")))
    };
    if has_alarm(event) {
        return;
    }
    for item in &old.items {
        if let IcalItem::Component(child) = item
            && is_kind(child, "VALARM")
        {
            event.push_component((**child).clone());
        }
    }
}

fn add_missing_timezones(stored: &mut Cal, incoming: &Cal) {
    let tzid = |cal: &Cal| prop(cal, "TZID").map(value);
    let known: Vec<String> = timezones(stored).filter_map(tzid).collect();

    let mut at = stored
        .items
        .iter()
        .position(|item| matches!(item, IcalItem::Component(_)))
        .unwrap_or(stored.items.len());

    for zone in timezones(incoming) {
        if tzid(zone).is_some_and(|tzid| !known.contains(&tzid)) {
            stored
                .items
                .insert(at, IcalItem::Component(Box::new(zone.clone())));
            at += 1;
        }
    }
}

/// Adds an EXDATE for the occurrence `rid_line` names to `master`. Returns
/// whether it was missing.
fn exclude_occurrence(master: &mut Cal, rid_line: &IcalLine<'_>) -> Result<bool> {
    let occurrence = value(rid_line);

    let excluded = master.items.iter().any(|item| match item {
        IcalItem::Prop(line) if is_named(line, "EXDATE") => {
            value(line).split(',').any(|date| date == occurrence)
        }
        _ => false,
    });
    if excluded {
        return Ok(false);
    }

    // An EXDATE is written like the RECURRENCE-ID it excludes: same value
    // type and time zone.
    let mut line = String::from("EXDATE");
    for param in &rid_line.params {
        line.push(';');
        line.push_str(param.name.get());
        if !param.values.is_empty() {
            let values: Vec<&str> = param.values.iter().map(IcalLeaf::get).collect();
            line.push('=');
            line.push_str(&values.join(","));
        }
    }
    line.push(':');
    line.push_str(&occurrence);

    master
        .push_raw(&line)
        .map_err(|err| anyhow!("cannot write {line}: {err}"))?;

    Ok(true)
}

fn parse_calendar(ics: &[u8]) -> Result<Cal> {
    let root = match IcalCst::parse(ics) {
        Ok(root) => root.into_static(),
        Err(strict) => {
            // Real exporters produce calendars a strict reading refuses;
            // keep what can be structured.
            let mut recovery = IcalCst::parse_recovering(ics);
            if recovery.calendars.is_empty() {
                bail!("not an iCalendar object: {strict}");
            }
            recovery.calendars.swap_remove(0).into_static()
        }
    };

    if !is_kind(&root, "VCALENDAR") {
        bail!("not an iCalendar object: no VCALENDAR");
    }

    Ok(root)
}

fn skip(reason: impl Into<String>) -> Outcome {
    Outcome::Skip(reason.into())
}

fn is_kind(cal: &Cal, kind: &str) -> bool {
    cal.begin
        .as_ref()
        .is_some_and(|begin| begin.raw_value_str().trim().eq_ignore_ascii_case(kind))
}

fn is_named(line: &IcalLine<'_>, name: &str) -> bool {
    // A name may carry a group prefix ("X.SUMMARY"), which never matters here.
    let own = line.name.get();
    let own = own.rsplit_once('.').map_or(own, |(_, name)| name);
    own.eq_ignore_ascii_case(name)
}

fn children<'a>(cal: &'a Cal, kind: &'static str) -> impl Iterator<Item = &'a Cal> {
    cal.items.iter().filter_map(move |item| match item {
        IcalItem::Component(child) if is_kind(child, kind) => Some(&**child),
        _ => None,
    })
}

fn events(cal: &Cal) -> impl Iterator<Item = &Cal> {
    children(cal, "VEVENT")
}

fn timezones(cal: &Cal) -> impl Iterator<Item = &Cal> {
    children(cal, "VTIMEZONE")
}

fn master_mut(cal: &mut Cal) -> Option<&mut Cal> {
    cal.items.iter_mut().find_map(|item| match item {
        IcalItem::Component(child)
            if is_kind(child, "VEVENT") && prop(child, "RECURRENCE-ID").is_none() =>
        {
            Some(&mut **child)
        }
        _ => None,
    })
}

fn prop<'a>(cal: &'a Cal, name: &str) -> Option<&'a IcalLine<'static>> {
    cal.items.iter().find_map(|item| match item {
        IcalItem::Prop(line) if is_named(line, name) => Some(line),
        _ => None,
    })
}

fn value(line: &IcalLine<'_>) -> String {
    line.raw_value_str().trim().to_owned()
}

fn param(line: &IcalLine<'_>, name: &str) -> Option<String> {
    line.params
        .iter()
        .find(|param| param.name.get().eq_ignore_ascii_case(name))
        .and_then(|param| param.values.first())
        .map(|leaf| leaf.get().trim_matches('"').to_owned())
}

fn has_param(line: &IcalLine<'_>, name: &str) -> bool {
    line.params
        .iter()
        .any(|param| param.name.get().eq_ignore_ascii_case(name))
}

fn uid_of(event: &Cal) -> Option<String> {
    prop(event, "UID").map(value).filter(|uid| !uid.is_empty())
}

fn sequence(event: &Cal) -> u64 {
    prop(event, "SEQUENCE")
        .and_then(|line| value(line).parse().ok())
        .unwrap_or(0)
}

/// The occurrence a component overrides, `None` for the series itself.
fn recurrence_id(event: &Cal) -> Option<String> {
    prop(event, "RECURRENCE-ID").map(value)
}

fn attendees(event: &Cal) -> impl Iterator<Item = &IcalLine<'static>> {
    event.items.iter().filter_map(|item| match item {
        IcalItem::Prop(line) if is_named(line, "ATTENDEE") => Some(line),
        _ => None,
    })
}

fn organizer_of(event: &Cal) -> Option<String> {
    prop(event, "ORGANIZER")
        .map(address)
        .filter(|address| !address.is_empty())
}

/// The mail address of an ATTENDEE or ORGANIZER line, lower case.
fn address(line: &IcalLine<'_>) -> String {
    normalize_address(&value(line))
}

/// Lower-cases a mail address and drops a `mailto:` prefix.
pub fn normalize_address(address: &str) -> String {
    let address = address.trim();
    let address = match address.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("mailto:") => &address[7..],
        _ => address,
    };
    address.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests;
