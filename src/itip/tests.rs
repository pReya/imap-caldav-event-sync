//! The fixtures are written by hand in the shape common senders use; they
//! are not captures of real mail.

use super::*;

const ME: &str = "me@example.org";

fn me() -> Vec<String> {
    vec![ME.to_owned()]
}

fn lines(lines: &[&str]) -> Vec<u8> {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// A single-event scheduling message.
fn message(method: &str, sequence: u32, extra: &[&str]) -> Vec<u8> {
    let sequence = format!("SEQUENCE:{sequence}");
    let method = format!("METHOD:{method}");
    let mut body = vec![
        "BEGIN:VCALENDAR",
        "PRODID:-//Example//Sender//EN",
        "VERSION:2.0",
        &method,
        "BEGIN:VEVENT",
        "UID:event-1@sender.example",
        "DTSTAMP:20261201T100000Z",
        "DTSTART:20261210T140000Z",
        "DTEND:20261210T150000Z",
        "SUMMARY:Planning",
        "ORGANIZER;CN=Olga:mailto:olga@sender.example",
        "ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:Me@Example.org",
        &sequence,
    ];
    body.extend_from_slice(extra);
    body.extend_from_slice(&["END:VEVENT", "END:VCALENDAR"]);
    lines(&body)
}

fn one(ics: &[u8]) -> Invite {
    let mut invites = parse_invites(ics, None).unwrap();
    assert_eq!(invites.len(), 1);
    invites.remove(0)
}

fn put(outcome: Outcome) -> String {
    match outcome {
        Outcome::Put(bytes) => String::from_utf8(bytes).unwrap(),
        other => panic!("expected a write, got {other:?}"),
    }
}

fn skipped(outcome: Outcome) -> String {
    match outcome {
        Outcome::Skip(reason) => reason,
        other => panic!("expected a skip, got {other:?}"),
    }
}

#[test]
fn new_request_is_stored_without_method_and_unanswered() {
    let invite = one(&message("REQUEST", 0, &[]));
    assert_eq!(invite.method, Method::Request);
    assert_eq!(invite.uid, "event-1@sender.example");

    let stored = put(apply(None, &invite, &me()).unwrap());
    assert!(!stored.contains("METHOD"));
    assert!(stored.contains("PARTSTAT=NEEDS-ACTION"));
    assert!(stored.contains("SUMMARY:Planning"));
    assert!(stored.starts_with("BEGIN:VCALENDAR\r\n"));
    assert!(stored.ends_with("END:VCALENDAR\r\n"));
}

#[test]
fn method_falls_back_to_the_mime_parameter() {
    let ics = String::from_utf8(message("REQUEST", 0, &[])).unwrap();
    let ics = ics.replace("METHOD:REQUEST\r\n", "");
    let invites = parse_invites(ics.as_bytes(), Some("request")).unwrap();
    assert_eq!(invites[0].method, Method::Request);

    let invites = parse_invites(ics.as_bytes(), None).unwrap();
    assert_eq!(invites[0].method, Method::Other(String::new()));
}

#[test]
fn replies_are_not_handled() {
    let invite = one(&message("REPLY", 0, &[]));
    let reason = skipped(apply(None, &invite, &me()).unwrap());
    assert!(reason.contains("REPLY"), "{reason}");
}

#[test]
fn request_for_somebody_else_is_skipped() {
    let invite = one(&message("REQUEST", 0, &[]));
    let other = vec!["somebody@example.org".to_owned()];
    let reason = skipped(apply(None, &invite, &other).unwrap());
    assert!(reason.contains("not among the attendees"), "{reason}");
}

#[test]
fn own_event_is_skipped() {
    let invite = one(&message("REQUEST", 0, &[]));
    let organizer = vec!["olga@sender.example".to_owned()];
    let reason = skipped(apply(None, &invite, &organizer).unwrap());
    assert!(reason.contains("organizer"), "{reason}");
}

#[test]
fn same_request_twice_changes_nothing() {
    let invite = one(&message("REQUEST", 0, &[]));
    let stored = put(apply(None, &invite, &me()).unwrap());
    let reason = skipped(apply(Some(stored.as_bytes()), &invite, &me()).unwrap());
    assert!(reason.contains("up to date"), "{reason}");
}

#[test]
fn newer_request_replaces_the_event_and_asks_again() {
    let stored = put(apply(None, &one(&message("REQUEST", 0, &[])), &me()).unwrap());
    let stored = stored.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=ACCEPTED");

    let update = String::from_utf8(message("REQUEST", 1, &[])).unwrap();
    let update = update.replace("DTSTART:20261210T140000Z", "DTSTART:20261211T140000Z");
    let invite = one(update.as_bytes());

    let stored = put(apply(Some(stored.as_bytes()), &invite, &me()).unwrap());
    assert!(stored.contains("DTSTART:20261211T140000Z"));
    assert!(stored.contains("SEQUENCE:1"));
    assert!(stored.contains("PARTSTAT=NEEDS-ACTION"));
    assert_eq!(stored.matches("BEGIN:VEVENT").count(), 1);
}

#[test]
fn update_without_new_sequence_keeps_the_answer_and_reminders() {
    let stored = put(apply(None, &one(&message("REQUEST", 0, &[])), &me()).unwrap());
    let stored = stored
        .replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=ACCEPTED")
        .replace(
            "END:VEVENT\r\n",
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n",
        );

    let update = String::from_utf8(message("REQUEST", 0, &[])).unwrap();
    let update = update.replace("SUMMARY:Planning", "SUMMARY:Planning (room 2)");
    let invite = one(update.as_bytes());

    let stored = put(apply(Some(stored.as_bytes()), &invite, &me()).unwrap());
    assert!(stored.contains("SUMMARY:Planning (room 2)"));
    assert!(stored.contains("PARTSTAT=ACCEPTED"));
    assert!(!stored.contains("NEEDS-ACTION"));
    assert!(stored.contains("TRIGGER:-PT15M"));
}

#[test]
fn older_request_is_ignored() {
    let stored = put(apply(None, &one(&message("REQUEST", 3, &[])), &me()).unwrap());
    let invite = one(&message("REQUEST", 2, &[]));
    let reason = skipped(apply(Some(stored.as_bytes()), &invite, &me()).unwrap());
    assert!(reason.contains("newer"), "{reason}");
}

#[test]
fn request_from_another_organizer_cannot_overwrite() {
    let stored = put(apply(None, &one(&message("REQUEST", 0, &[])), &me()).unwrap());

    let forged = String::from_utf8(message("REQUEST", 5, &[])).unwrap();
    let forged = forged.replace("olga@sender.example", "mallory@evil.example");
    let invite = one(forged.as_bytes());

    let reason = skipped(apply(Some(stored.as_bytes()), &invite, &me()).unwrap());
    assert!(reason.contains("does not match"), "{reason}");
}

#[test]
fn own_event_with_the_same_uid_is_never_touched() {
    let own = lines(&[
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "BEGIN:VEVENT",
        "UID:event-1@sender.example",
        "DTSTART:20261210T140000Z",
        "SUMMARY:Mine",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);

    let request = one(&message("REQUEST", 1, &[]));
    let reason = skipped(apply(Some(&own), &request, &me()).unwrap());
    assert!(reason.contains("no organizer"), "{reason}");

    let cancel = one(&message("CANCEL", 1, &[]));
    let reason = skipped(apply(Some(&own), &cancel, &me()).unwrap());
    assert!(reason.contains("no organizer"), "{reason}");
}

#[test]
fn cancel_deletes_the_event() {
    let stored = put(apply(None, &one(&message("REQUEST", 0, &[])), &me()).unwrap());
    let cancel = one(&message("CANCEL", 1, &["STATUS:CANCELLED"]));
    assert_eq!(cancel.method, Method::Cancel);
    assert_eq!(
        apply(Some(stored.as_bytes()), &cancel, &me()).unwrap(),
        Outcome::Delete
    );
}

#[test]
fn cancel_of_an_unknown_event_is_skipped() {
    let cancel = one(&message("CANCEL", 1, &[]));
    let reason = skipped(apply(None, &cancel, &me()).unwrap());
    assert!(reason.contains("not in the calendar"), "{reason}");
}

#[test]
fn stale_cancel_is_ignored() {
    let stored = put(apply(None, &one(&message("REQUEST", 4, &[])), &me()).unwrap());
    let cancel = one(&message("CANCEL", 2, &[]));
    let reason = skipped(apply(Some(stored.as_bytes()), &cancel, &me()).unwrap());
    assert!(reason.contains("newer"), "{reason}");
}

#[test]
fn cancel_from_another_organizer_is_refused() {
    let stored = put(apply(None, &one(&message("REQUEST", 0, &[])), &me()).unwrap());

    let forged = String::from_utf8(message("CANCEL", 9, &[])).unwrap();
    let forged = forged.replace("olga@sender.example", "mallory@evil.example");
    let cancel = one(forged.as_bytes());

    let reason = skipped(apply(Some(stored.as_bytes()), &cancel, &me()).unwrap());
    assert!(reason.contains("does not match"), "{reason}");
}

/// A weekly series in a named time zone, as Outlook and Apple send them.
fn series(method: &str) -> Vec<u8> {
    let method = format!("METHOD:{method}");
    lines(&[
        "BEGIN:VCALENDAR",
        "PRODID:-//Example//Sender//EN",
        "VERSION:2.0",
        &method,
        "BEGIN:VTIMEZONE",
        "TZID:Europe/Berlin",
        "BEGIN:STANDARD",
        "DTSTART:19701025T030000",
        "TZOFFSETFROM:+0200",
        "TZOFFSETTO:+0100",
        "RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU",
        "END:STANDARD",
        "BEGIN:DAYLIGHT",
        "DTSTART:19700329T020000",
        "TZOFFSETFROM:+0100",
        "TZOFFSETTO:+0200",
        "RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU",
        "END:DAYLIGHT",
        "END:VTIMEZONE",
        "BEGIN:VEVENT",
        "UID:series-1@sender.example",
        "DTSTAMP:20261201T100000Z",
        "DTSTART;TZID=Europe/Berlin:20261207T100000",
        "DTEND;TZID=Europe/Berlin:20261207T103000",
        "RRULE:FREQ=WEEKLY;COUNT=10",
        "SUMMARY:Weekly",
        "ORGANIZER:mailto:olga@sender.example",
        "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org",
        "SEQUENCE:0",
        "END:VEVENT",
        "END:VCALENDAR",
    ])
}

/// A message about the series' occurrence of 14 December only.
fn occurrence(method: &str, sequence: u32, start: &str) -> Vec<u8> {
    let method = format!("METHOD:{method}");
    let sequence = format!("SEQUENCE:{sequence}");
    let start = format!("DTSTART;TZID=Europe/Berlin:{start}");
    lines(&[
        "BEGIN:VCALENDAR",
        "PRODID:-//Example//Sender//EN",
        "VERSION:2.0",
        &method,
        "BEGIN:VEVENT",
        "UID:series-1@sender.example",
        "DTSTAMP:20261202T100000Z",
        "RECURRENCE-ID;TZID=Europe/Berlin:20261214T100000",
        &start,
        "SUMMARY:Weekly (moved)",
        "ORGANIZER:mailto:olga@sender.example",
        "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org",
        &sequence,
        "END:VEVENT",
        "END:VCALENDAR",
    ])
}

#[test]
fn series_is_stored_with_its_time_zone() {
    let stored = put(apply(None, &one(&series("REQUEST")), &me()).unwrap());
    assert!(stored.contains("BEGIN:VTIMEZONE"));
    assert!(stored.contains("RRULE:FREQ=WEEKLY;COUNT=10"));
}

#[test]
fn moved_occurrence_is_merged_into_the_series() {
    let stored = put(apply(None, &one(&series("REQUEST")), &me()).unwrap());

    let moved = one(&occurrence("REQUEST", 1, "20261214T150000"));
    let stored = put(apply(Some(stored.as_bytes()), &moved, &me()).unwrap());
    assert_eq!(stored.matches("BEGIN:VEVENT").count(), 2);
    assert!(stored.contains("RRULE:FREQ=WEEKLY;COUNT=10"));
    assert!(stored.contains("DTSTART;TZID=Europe/Berlin:20261214T150000"));
    assert_eq!(stored.matches("BEGIN:VTIMEZONE").count(), 1);

    // Moving it again replaces the override instead of adding a second one.
    let again = one(&occurrence("REQUEST", 2, "20261214T160000"));
    let stored = put(apply(Some(stored.as_bytes()), &again, &me()).unwrap());
    assert_eq!(stored.matches("BEGIN:VEVENT").count(), 2);
    assert!(stored.contains("DTSTART;TZID=Europe/Berlin:20261214T160000"));
    assert!(!stored.contains("20261214T150000"));

    // The stored calendar still parses with the series first.
    assert_eq!(event_uids(stored.as_bytes()).len(), 2);
}

#[test]
fn cancelled_occurrence_is_excluded_from_the_series() {
    let stored = put(apply(None, &one(&series("REQUEST")), &me()).unwrap());
    let moved = one(&occurrence("REQUEST", 1, "20261214T150000"));
    let stored = put(apply(Some(stored.as_bytes()), &moved, &me()).unwrap());

    let cancel = one(&occurrence("CANCEL", 2, "20261214T150000"));
    let stored = put(apply(Some(stored.as_bytes()), &cancel, &me()).unwrap());

    assert_eq!(stored.matches("BEGIN:VEVENT").count(), 1);
    assert!(stored.contains("EXDATE;TZID=Europe/Berlin:20261214T100000\r\n"));
    assert!(stored.contains("RRULE:FREQ=WEEKLY;COUNT=10"));

    // The same cancellation again finds nothing left to do.
    let reason = skipped(apply(Some(stored.as_bytes()), &cancel, &me()).unwrap());
    assert!(reason.contains("changes nothing"), "{reason}");
}

#[test]
fn cancelling_the_only_stored_occurrence_deletes_the_event() {
    // Invited to one occurrence of somebody's series, never to the series.
    let single = one(&occurrence("REQUEST", 0, "20261214T100000"));
    let stored = put(apply(None, &single, &me()).unwrap());

    let cancel = one(&occurrence("CANCEL", 1, "20261214T100000"));
    assert_eq!(
        apply(Some(stored.as_bytes()), &cancel, &me()).unwrap(),
        Outcome::Delete
    );
}

#[test]
fn cancelling_this_and_following_is_left_alone() {
    let stored = put(apply(None, &one(&series("REQUEST")), &me()).unwrap());

    let cancel = String::from_utf8(occurrence("CANCEL", 1, "20261214T100000")).unwrap();
    let cancel = cancel.replace(
        "RECURRENCE-ID;TZID=Europe/Berlin",
        "RECURRENCE-ID;RANGE=THISANDFUTURE;TZID=Europe/Berlin",
    );
    let cancel = one(cancel.as_bytes());

    let reason = skipped(apply(Some(stored.as_bytes()), &cancel, &me()).unwrap());
    assert!(reason.contains("not supported"), "{reason}");
}

#[test]
fn message_with_two_events_is_split_by_uid() {
    let first = String::from_utf8(message("REQUEST", 0, &[])).unwrap();
    let second = first.replace("event-1@", "event-2@");
    let event = |ics: &str| {
        let start = ics.find("BEGIN:VEVENT").unwrap();
        let end = ics.find("END:VCALENDAR").unwrap();
        ics[start..end].to_owned()
    };
    let both = first.replace(
        "END:VCALENDAR\r\n",
        &format!("{}END:VCALENDAR\r\n", event(&second)),
    );

    let invites = parse_invites(both.as_bytes(), None).unwrap();
    assert_eq!(invites.len(), 2);
    for invite in &invites {
        let stored = put(apply(None, invite, &me()).unwrap());
        assert_eq!(stored.matches("BEGIN:VEVENT").count(), 1);
        assert!(stored.contains(&invite.uid));
    }
}

#[test]
fn folded_lines_and_bare_newlines_are_read() {
    let ics = String::from_utf8(message("REQUEST", 0, &[])).unwrap();
    let ics = ics
        .replace(
            "ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:Me@Example.org",
            "ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:Me@Exam\r\n ple.org",
        )
        .replace("\r\n", "\n");
    let invite = one(ics.as_bytes());
    assert!(matches!(
        apply(None, &invite, &me()).unwrap(),
        Outcome::Put(_)
    ));
}

#[test]
fn garbage_is_an_error() {
    assert!(parse_invites(b"hello", None).is_err());
}

#[test]
fn addresses_are_normalized() {
    assert_eq!(
        normalize_address(" MAILTO:Me@Example.ORG "),
        "me@example.org"
    );
    assert_eq!(normalize_address("me@example.org"), "me@example.org");
}
