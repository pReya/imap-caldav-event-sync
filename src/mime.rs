//! Finds the calendar payloads of a mail message.

use mail_parser::MessageParser;

/// One calendar payload of a message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CalendarPart {
    /// The iCalendar text, transfer-decoded and converted to UTF-8.
    pub data: Vec<u8>,
    /// The `method` parameter of the part's Content-Type, if any.
    pub method: Option<String>,
}

/// The message's `text/calendar` parts and `.ics` attachments, in order.
///
/// Senders usually include one invitation twice, as a body alternative and
/// as an attachment; identical payloads are returned once.
pub fn calendar_parts(raw: &[u8]) -> Vec<CalendarPart> {
    let Some(message) = MessageParser::new().parse(raw) else {
        return Vec::new();
    };

    let mut found: Vec<CalendarPart> = Vec::new();

    for part in message.parts() {
        let content_type = part.content_type();

        let by_type = content_type.is_some_and(|content_type| {
            let subtype = content_type.subtype().unwrap_or_default();
            let ctype = content_type.ctype();
            (ctype.eq_ignore_ascii_case("text") && subtype.eq_ignore_ascii_case("calendar"))
                || (ctype.eq_ignore_ascii_case("application")
                    && subtype.eq_ignore_ascii_case("ics"))
        });
        let by_name = part
            .attachment_name()
            .is_some_and(|name| name.to_ascii_lowercase().ends_with(".ics"));

        if !by_type && !by_name {
            continue;
        }

        let data = match part.text() {
            Some(text) => text.into_owned().into_bytes(),
            None => part.decoded().into_owned(),
        };
        let method = content_type
            .and_then(|content_type| content_type.attribute("method"))
            .map(str::to_owned);

        if found.iter().all(|other| other.data != data) {
            found.push(CalendarPart { data, method });
        }
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n";

    #[test]
    fn plain_message_has_no_calendar() {
        let raw = b"From: a@example.org\r\nSubject: Hi\r\n\r\nHello\r\n";
        assert!(calendar_parts(raw).is_empty());
    }

    #[test]
    fn alternative_and_attachment_are_found_once() {
        // "QkVHSU4..." is ICS in base64.
        let raw = concat!(
            "From: a@example.org\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=outer\r\n",
            "\r\n",
            "--outer\r\n",
            "Content-Type: multipart/alternative; boundary=inner\r\n",
            "\r\n",
            "--inner\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "You are invited.\r\n",
            "--inner\r\n",
            "Content-Type: text/calendar; charset=utf-8; method=REQUEST\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n",
            "\r\n",
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "METHOD:REQUEST\r\n",
            "END:VCALENDAR=0D=0A",
            "\r\n",
            "--inner--\r\n",
            "--outer\r\n",
            "Content-Type: application/ics; name=\"invite.ics\"\r\n",
            "Content-Disposition: attachment; filename=\"invite.ics\"\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "QkVHSU46VkNBTEVOREFSDQpWRVJTSU9OOjIuMA0KTUVUSE9EOlJFUVVFU1QNCkVORDpWQ0FMRU5E\r\n",
            "QVINCg==\r\n",
            "--outer--\r\n",
        );

        let parts = calendar_parts(raw.as_bytes());
        assert_eq!(parts.len(), 1, "{parts:?}");
        assert_eq!(parts[0].data, ICS.as_bytes());
        assert_eq!(parts[0].method.as_deref(), Some("REQUEST"));
    }

    #[test]
    fn attachment_is_found_by_file_name() {
        let raw = concat!(
            "From: a@example.org\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=outer\r\n",
            "\r\n",
            "--outer\r\n",
            "Content-Type: application/octet-stream\r\n",
            "Content-Disposition: attachment; filename=\"Meeting.ICS\"\r\n",
            "\r\n",
            "BEGIN:VCALENDAR\r\n",
            "END:VCALENDAR\r\n",
            "--outer--\r\n",
        );

        let parts = calendar_parts(raw.as_bytes());
        assert_eq!(parts.len(), 1);
        assert!(parts[0].data.starts_with(b"BEGIN:VCALENDAR"));
        assert_eq!(parts[0].method, None);
    }
}
