# imap-caldav-event-sync

Adds the calendar invitations arriving in an IMAP mailbox to a CalDAV
calendar. Written for [mailcow](https://mailcow.email/), where SOGo only adds
an invitation from outside once you open the mail in its web interface, so
invitations never show up in phone or desktop calendars on their own.

It runs next to the mail server as a small service, watches one mailbox and
writes to one calendar.

## What it does

| Mail contains | Calendar |
|---|---|
| A new invitation | The event is added, unanswered. Nothing is sent to the organizer. |
| An updated invitation | The event is replaced. If only details changed, your answer is kept; if it was rescheduled, it is unanswered again. Reminders you set are kept. |
| A change to one occurrence of a series | Merged into the series. |
| A cancellation | The event is removed. A cancelled single occurrence is excluded from its series. |
| A reply, a counter-proposal, a plain `.ics` file without a method | Nothing. |

An invitation is only acted on when:

- one of your addresses is among its attendees, and you are not its organizer;
- for updates and cancellations, its organizer is the one of the stored
  event. Events you created yourself are never touched.

The mail itself is left alone: it stays unread and where it is. Handled
messages get the IMAP keyword `InviteSynced`, which is how the service knows
what it has seen; it keeps no state of its own. Only the watched folder is
read, so invitations your spam filter moves to Junk are not added.

## Setup

1. In the mailcow interface, create an app password for the mailbox with the
   IMAP and DAV protocols enabled.
2. Copy `.env.example` to `.env` and fill it in.
3. Try it without changing anything:

   ```sh
   docker compose run --rm -e DRY_RUN=true imap-caldav-event-sync --once
   ```

   This logs what would be added, updated or removed for the mail of the
   last three days.
4. Start it:

   ```sh
   docker compose up -d --build
   ```

The first run handles the invitations of the last `LOOKBACK_DAYS` days;
older mail is never looked at.

## Settings

All settings are environment variables.

| Variable | Default | Meaning |
|---|---|---|
| `IMAP_URL` | required | `imaps://host[:port]` (TLS) or `imap://host[:port]`. A bare host name means `imaps://`. |
| `IMAP_STARTTLS` | `false` | Upgrade an `imap://` connection with STARTTLS |
| `IMAP_USER` | required | Mailbox login |
| `IMAP_PASSWORD` | required | Or `IMAP_PASSWORD_FILE`, a file holding it |
| `IMAP_FOLDER` | `INBOX` | Folder to watch |
| `CALDAV_URL` | required | CalDAV server, for mailcow `https://host/SOGo/dav/`. Without a scheme, `https://` is assumed. |
| `CALDAV_USER` | `IMAP_USER` | CalDAV login |
| `CALDAV_PASSWORD` | `IMAP_PASSWORD` | Or `CALDAV_PASSWORD_FILE` |
| `CALDAV_CALENDAR` | `personal` | The calendar's id (the last part of its URL) or its name as shown in SOGo. If it does not exist, the error lists the ones that do. |
| `MY_ADDRESSES` | `IMAP_USER` | Your addresses, comma-separated. Add aliases invitations are sent to. |
| `PROCESSED_KEYWORD` | `InviteSynced` | IMAP keyword marking handled mail |
| `LOOKBACK_DAYS` | `3` | How far back unhandled mail is looked at, which is also how long an outage may last without missing invitations |
| `POLL_INTERVAL_SECS` | `900` | How often the folder is re-read in case the server's announcement of new mail was lost |
| `MAX_MESSAGE_BYTES` | `26214400` | Larger messages are not downloaded |
| `DRY_RUN` | `false` | Log decisions without writing to calendar or mailbox |
| `RUST_LOG` | `info` | Log level; `debug` shows protocol activity |

## Behaviour worth knowing

- At startup the service checks that it can reach the configured calendar,
  so a wrong setting shows up immediately and not with the first invitation.
- New mail is noticed through IMAP IDLE, usually within a few seconds.
- If the calendar is unreachable, the mail is left unmarked and tried again;
  the service waits between attempts, up to five minutes.
- If a server refuses the login, the next attempt is 30 minutes later, so a
  wrong password does not get the host banned by mailcow's fail2ban.
- A message whose calendar attachment cannot be read is logged and skipped.
- Cancelling "this and all following occurrences" of a series is not
  supported; the event is left as it is and the reason is logged.

## Development

```sh
cargo test                              # unit tests
docker compose -f dev/compose.yaml up -d
cargo build && python3 dev/e2e.py       # end-to-end against Dovecot and Radicale
docker compose -f dev/compose.yaml down
```

The end-to-end check delivers invitation mails to a local Dovecot, runs the
service and inspects a local Radicale calendar.

Built on the [Pimalaya](https://pimalaya.org/) libraries `io-imap`,
`io-webdav` and `ical-rs`, and on `mail-parser`. The Pimalaya crates are
young and pinned to exact versions.
