#!/usr/bin/env python3
"""End-to-end check against the test servers of dev/compose.yaml.

    docker compose -f dev/compose.yaml up -d
    cargo build && python3 dev/e2e.py

Delivers invitation mails to the test IMAP server, runs the service and
checks what ends up in the test CalDAV calendar. Needs only the standard
library. Wipes the test mailbox and calendar on every run.
"""

import base64
import imaplib
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request
from email.message import EmailMessage

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BINARY = os.path.join(ROOT, "target", "debug", "imap-caldav-event-sync")

USER = "me@example.org"
PASSWORD = "password"
IMAP = ("127.0.0.1", 31143)
DAV = "http://127.0.0.1:35232"
CALENDAR = f"{DAV}/{USER}/personal/"
KEYWORD = "InviteSynced"

ENV = {
    **os.environ,
    "IMAP_URL": f"imap://{IMAP[0]}:{IMAP[1]}",
    "IMAP_USER": USER,
    "IMAP_PASSWORD": PASSWORD,
    "CALDAV_URL": DAV + "/",
    "POLL_INTERVAL_SECS": "3600",
    "RUST_LOG": os.environ.get("RUST_LOG", "info"),
}


def dav(method, url, body=None, headers=None, ok=(200, 201, 204, 207)):
    request = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    token = base64.b64encode(f"{USER}:{PASSWORD}".encode()).decode()
    request.add_header("Authorization", f"Basic {token}")
    try:
        with urllib.request.urlopen(request) as response:
            return response.status, response.read().decode()
    except urllib.error.HTTPError as err:
        if err.code in ok:
            return err.code, err.read().decode()
        raise


def reset_calendar():
    dav("PROPFIND", f"{DAV}/{USER}/", headers={"Depth": "0"})
    dav("DELETE", CALENDAR, ok=(200, 204, 404))
    dav("MKCALENDAR", CALENDAR)


def event(name):
    """The stored event, or None."""
    status, body = dav("GET", CALENDAR + name, ok=(200, 404))
    return body if status == 200 else None


def events():
    """Every stored event's text."""
    query = (
        '<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">'
        "<D:prop><C:calendar-data/></D:prop>"
        '<C:filter><C:comp-filter name="VCALENDAR"/></C:filter>'
        "</C:calendar-query>"
    )
    _, body = dav("REPORT", CALENDAR, query.encode(), {"Depth": "1", "Content-Type": "application/xml"})
    return body.count("BEGIN:VEVENT"), body


def imap():
    """A connection with INBOX selected, and its message count."""
    connection = imaplib.IMAP4(*IMAP)
    connection.login(USER, PASSWORD)
    _, data = connection.select("INBOX")
    return connection, int(data[0])


def reset_mailbox():
    connection, count = imap()
    if count:
        connection.store("1:*", "+FLAGS", "\\Deleted")
        connection.expunge()
    connection.logout()


def ics(method, uid, sequence, start="20261210T140000Z", summary="Planning"):
    return "\r\n".join(
        [
            "BEGIN:VCALENDAR",
            "PRODID:-//Example//Sender//EN",
            "VERSION:2.0",
            f"METHOD:{method}",
            "BEGIN:VEVENT",
            f"UID:{uid}",
            "DTSTAMP:20261201T100000Z",
            f"DTSTART:{start}",
            "DURATION:PT1H",
            f"SUMMARY:{summary}",
            "ORGANIZER;CN=Olga:mailto:olga@sender.example",
            f"ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{USER}",
            f"SEQUENCE:{sequence}",
            "END:VEVENT",
            "END:VCALENDAR",
            "",
        ]
    )


def deliver(calendar=None, method=None, subject="Invitation"):
    message = EmailMessage()
    message["From"] = "Olga <olga@sender.example>"
    message["To"] = USER
    message["Subject"] = subject
    message.set_content("See the invitation.")
    if calendar:
        message.add_alternative(calendar, subtype="calendar", params={"method": method})
        message.add_attachment(
            calendar.encode(), maintype="application", subtype="ics", filename="invite.ics"
        )
    connection, _ = imap()
    connection.append("INBOX", None, imaplib.Time2Internaldate(time.time()), message.as_bytes())
    connection.logout()


def flags():
    """The flags of every message, in order."""
    connection, count = imap()
    data = connection.fetch("1:*", "(FLAGS)")[1] if count else []
    connection.logout()
    return [line.decode() for line in data if line]


def once():
    result = subprocess.run([BINARY, "--once"], env=ENV, capture_output=True, text=True)
    sys.stderr.write(result.stderr)
    if result.returncode != 0:
        fail(f"imap-caldav-event-sync --once exited with {result.returncode}")


def fail(message):
    print(f"FAIL: {message}")
    sys.exit(1)


def check(condition, message):
    if not condition:
        fail(message)
    print(f"ok: {message}")


def main():
    if not os.path.exists(BINARY):
        fail(f"{BINARY} is missing: run cargo build first")

    reset_calendar()
    reset_mailbox()

    # A new invitation, next to mail that is none.
    deliver(subject="Just a note")
    deliver(ics("REQUEST", "e2e-1@sender.example", 0), "REQUEST")
    once()
    stored = event("e2e-1@sender.example.ics")
    check(stored is not None, "new invitation is added to the calendar")
    check("METHOD" not in stored, "stored event carries no METHOD")
    check("PARTSTAT=NEEDS-ACTION" in stored, "stored event is left unanswered")
    seen = flags()
    check(len(seen) == 2 and all(KEYWORD in line for line in seen), "both mails are marked as handled")
    check(all("\\Seen" not in line for line in seen), "mails stay unread")

    # The owner accepts; a rescheduled invitation asks again.
    dav(
        "PUT",
        CALENDAR + "e2e-1@sender.example.ics",
        stored.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=ACCEPTED").encode(),
        {"Content-Type": "text/calendar"},
    )
    deliver(ics("REQUEST", "e2e-1@sender.example", 1, start="20261211T090000Z"), "REQUEST")
    once()
    stored = event("e2e-1@sender.example.ics")
    check("DTSTART:20261211T090000Z" in stored, "rescheduled invitation updates the event")
    check("PARTSTAT=NEEDS-ACTION" in stored, "rescheduled invitation asks again")
    check(events()[0] == 1, "the update did not add a second event")

    # An invitation the owner added by hand, under a name of its own.
    dav(
        "PUT",
        CALENDAR + "added-by-hand.ics",
        ics("REQUEST", "e2e-2@sender.example", 0).replace("METHOD:REQUEST\r\n", "").encode(),
        {"Content-Type": "text/calendar"},
    )
    deliver(ics("REQUEST", "e2e-2@sender.example", 1, summary="Renamed"), "REQUEST")
    once()
    check("SUMMARY:Renamed" in event("added-by-hand.ics"), "event stored under another name is found by UID")
    check(events()[0] == 2, "no duplicate of that event was created")

    # A cancellation.
    deliver(ics("CANCEL", "e2e-1@sender.example", 2), "CANCEL")
    once()
    check(event("e2e-1@sender.example.ics") is None, "cancelled event is removed")
    check(events()[0] == 1, "the other event is still there")

    # Running again over handled mail does nothing.
    before = events()[1]
    once()
    check(events()[1] == before, "a second run changes nothing")

    # The long-running service picks up new mail on its own.
    service = subprocess.Popen([BINARY], env=ENV)
    try:
        time.sleep(3)
        deliver(ics("REQUEST", "e2e-3@sender.example", 0), "REQUEST")
        deadline = time.time() + 20
        while time.time() < deadline and event("e2e-3@sender.example.ics") is None:
            time.sleep(0.5)
        check(event("e2e-3@sender.example.ics") is not None, "running service adds new mail's invitation")
        check(service.poll() is None, "service is still running")
    finally:
        service.terminate()
        service.wait(timeout=10)

    print("all checks passed")


if __name__ == "__main__":
    main()
