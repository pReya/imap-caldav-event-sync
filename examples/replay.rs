//! Replays saved mails (.eml files) through the invitation rules against an
//! empty, in-memory calendar and prints what would be stored. Touches no
//! server.
//!
//!     cargo run --example replay -- me@example.org first.eml second.eml

use std::{collections::BTreeMap, env, fs};

use imap_caldav_event_sync::{
    itip::{self, Outcome},
    mime,
};

fn main() -> anyhow::Result<()> {
    let mut args = env::args().skip(1);
    let me = vec![itip::normalize_address(&args.next().expect("address"))];

    let mut calendar: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for path in args {
        for part in mime::calendar_parts(&fs::read(&path)?) {
            for invite in itip::parse_invites(&part.data, part.method.as_deref())? {
                let stored = calendar.get(&invite.uid).map(Vec::as_slice);
                let outcome = itip::apply(stored, &invite, &me)?;
                let what = match &outcome {
                    Outcome::Put(_) if stored.is_some() => "update".to_owned(),
                    Outcome::Put(_) => "add".to_owned(),
                    Outcome::Delete => "remove".to_owned(),
                    Outcome::Skip(reason) => format!("ignore ({reason})"),
                };
                println!("{path}: {} -> {what}", invite.method);
                match outcome {
                    Outcome::Put(data) => drop(calendar.insert(invite.uid, data)),
                    Outcome::Delete => drop(calendar.remove(&invite.uid)),
                    Outcome::Skip(_) => {}
                }
            }
        }
    }

    for (uid, data) in &calendar {
        println!(
            "\n===== stored event {uid}\n{}",
            String::from_utf8_lossy(data)
        );
    }

    Ok(())
}
