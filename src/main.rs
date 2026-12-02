use std::{env, process::ExitCode, thread, time::Duration};

use imap_caldav_event_sync::{LoginRefused, config::Config, sync};
use log::{error, info};

/// How long to wait after a server refused the credentials.
const REFUSED_DELAY: Duration = Duration::from_secs(1800);

const USAGE: &str = "\
imap-caldav-event-sync: adds calendar invitations from an IMAP mailbox to a CalDAV calendar.

Usage: imap-caldav-event-sync [--once]

  --once   handle the mail waiting now, then exit

Configuration is read from the environment; see README.md.";

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args: Vec<String> = env::args().skip(1).collect();
    let once = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => false,
        ["--once"] => true,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            error!("configuration: {err:#}");
            return ExitCode::from(2);
        }
    };

    if config.dry_run {
        info!("dry run: nothing is written to the calendar or the mailbox");
    }

    if once {
        return match sync::check(&config).and_then(|()| sync::process_pending(&config)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                error!("{err:#}");
                ExitCode::FAILURE
            }
        };
    }

    // Connections fail for reasons that pass: wait, longer each time, and
    // start over. A run that held for a while starts from a short wait again.
    let mut delay = Duration::from_secs(5);
    loop {
        let started = std::time::Instant::now();
        let mut refused = false;
        if let Err(err) = sync::run(&config) {
            error!("{err:#}");
            refused = err.downcast_ref::<LoginRefused>().is_some();
        }
        if started.elapsed() > Duration::from_secs(600) {
            delay = Duration::from_secs(5);
        }
        // Repeating a refused login gets this address banned by servers
        // counting failures, so that is retried rarely.
        let wait = if refused { REFUSED_DELAY } else { delay };
        info!("starting over in {} s", wait.as_secs());
        thread::sleep(wait);
        delay = (delay * 2).min(Duration::from_secs(300));
    }
}
