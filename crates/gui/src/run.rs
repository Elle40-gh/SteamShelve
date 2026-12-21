//! The `run` wrapper Steam starts from a synced shortcut's launch options:
//! `steamshelve run <sync-id> [--game <exe>] -- <game command>`. Downloads the cloud
//! saves, runs the game, waits for it to exit, then uploads. The game always starts, also when the cloud cannot
//! be reached. Every result goes to the sync log; the status window shows it too.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use steamshelve_core::cloud;
use steamshelve_core::config::{self, StatusWindow};
use steamshelve_core::launch;
use steamshelve_core::sync::{self, Outcome, Side, SyncSetup};
use steamshelve_core::sync_log::{self, Level};

use crate::status::{self, Status};
use crate::sync_ui::{outcome_text, short_time};

/// Seconds to wait before each new upload attempt after the game.
const RETRY_DELAYS: [u64; 2] = [10, 30];

/// How long the check before the game may take before the game can start without it.
const CHECK_LIMIT: Duration = Duration::from_secs(30);

/// Returns the wrapper path, using the installed AppImage when present.
/// Updates the AppImage link; returns this executable for other launches.
pub fn program() -> String {
    let appimage = steamshelve_core::appimage::path();
    let exe = std::env::current_exe()
        .map(|p| dunce::canonicalize(&p).unwrap_or(p))
        .unwrap_or_else(|_| PathBuf::from("steamshelve"));
    steamshelve_core::program::stable_path(appimage.as_deref(), &exe, sync::data_dir().as_deref())
        .display()
        .to_string()
}

/// Runs the wrapper for `args` (the arguments after `run`) and returns the game's exit
/// code. Must run on the main thread.
pub fn main(args: &[String]) -> i32 {
    let Some(split) = args.iter().position(|a| a == "--") else {
        log(
            Level::Error,
            None,
            "run: expected `run <sync-id> -- <command>`",
        );
        return 2;
    };
    let (id, command) = match &args[..split] {
        [id] => (id.as_str(), args[split + 1..].to_vec()),
        [id, game_flag, game] if game_flag == launch::GAME => (
            id.as_str(),
            launch::insert_game(&args[split + 1..], game, &program()),
        ),
        [] => {
            log(Level::Error, None, "run: no sync ID");
            return 2;
        }
        _ => {
            log(
                Level::Error,
                None,
                "run: expected `run <sync-id> [--game <exe>] -- <command>`",
            );
            return 2;
        }
    };
    let command = command.as_slice();

    let settings = config::load_settings();
    let show = settings
        .as_ref()
        .map_or(StatusWindow::Problems, |s| s.sync.status_window())
        == StatusWindow::Always;
    let setup = match settings
        .map_err(|e| e.to_string())
        .and_then(|s| SyncSetup::new(&s.sync).map_err(|e| e.to_string()))
    {
        Ok(setup) => setup,
        Err(err) => {
            log(
                Level::Error,
                Some(id),
                &format!("save sync is not set up: {err}"),
            );
            let play = status::run(id, id, show, |status| {
                status.ask(
                    &format!("Save sync is not set up: {err}"),
                    "The saves are not synced for this launch.",
                    &["Play without syncing", "Don't play"],
                    0,
                ) == 0
            });
            if !play {
                log(Level::Info, Some(id), "did not play");
                return 0;
            }
            return start(command);
        }
    };

    let name = setup
        .syncer()
        .local_game(id)
        .map(|g| g.name)
        .unwrap_or_else(|_| id.to_owned());
    let before = status::run(id, &name, show, |status| {
        before_game(&setup, id, &name, status)
    });
    if !before.start {
        return 0;
    }

    let code = std::thread::scope(|scope| {
        let session = before
            .upload
            .then(|| scope.spawn(|| setup.syncer().open_session(id)));
        let guard = setup.syncer().mark_playing(id).ok();
        let code = start(command);
        drop(guard);
        // The session must be written before the upload removes it.
        if let Some(Ok(Err(err))) = session.map(|s| s.join()) {
            log(
                Level::Info,
                Some(id),
                &format!("cannot mark the game as played in the cloud: {err}"),
            );
        }
        code
    });

    if before.upload {
        status::run(id, &name, show, |status| after_game(&setup, id, status));
    }
    if let Some(notice) = setup.store.notice() {
        log(Level::Info, None, &format!("rclone: {notice}"));
    }
    code
}

struct Before {
    /// False when the user chose not to play.
    start: bool,
    /// False when nothing may be uploaded after the game.
    upload: bool,
}

/// Syncs before the game starts, warns when another device has not uploaded its saves,
/// and asks about a conflict.
fn before_game(setup: &SyncSetup, id: &str, name: &str, status: &Status) -> Before {
    status.checking("Checking the cloud saves…");
    let syncer = setup.syncer();
    let (synced, other, stopped) = std::thread::scope(|scope| {
        let other = scope.spawn(|| setup.syncer().other_session(id));
        let synced = scope.spawn(|| syncer.sync_checked(id));
        let started = Instant::now();
        let mut stopped = None;
        while !(synced.is_finished() && other.is_finished()) {
            if status.skipped() {
                stopped = Some(Stopped::Skipped);
            } else if started.elapsed() >= CHECK_LIMIT {
                stopped = Some(Stopped::TimedOut);
            }
            if stopped.is_some() {
                // Stops rclone. Joining below waits until no save file is being written.
                setup.store.set_canceled(true);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let synced = synced.join().expect("sync thread panicked");
        let other = other.join().unwrap_or(Ok(None));
        setup.store.set_canceled(false);
        (synced, other, stopped)
    });

    if let (Some(stopped), Err(_)) = (stopped, &synced) {
        return stopped_check(id, stopped, status);
    }

    if let Ok(Some(session)) = other {
        let when = short_time(&session.time);
        log(
            Level::Warning,
            Some(id),
            &format!(
                "started on {} at {when} and its saves are not uploaded",
                session.device
            ),
        );
        let pick = status.ask(
            &format!(
                "{name} was started on {} ({when}) and its saves are not in the cloud yet.",
                session.device
            ),
            "If you play here, you start from the last uploaded saves. The two copies \
             conflict later and you pick one.",
            &["Play anyway", "Quit"],
            0,
        );
        if pick == 1 {
            log(Level::Info, Some(id), "quit before playing");
            return Before {
                start: false,
                upload: false,
            };
        }
    }

    match synced {
        Ok((Outcome::Conflict, check)) => {
            let cloud = check
                .cloud
                .map(|c| {
                    format!(
                        "Cloud: revision {} from {}, {}. ",
                        c.revision,
                        c.device,
                        short_time(&c.time)
                    )
                })
                .unwrap_or_default();
            log(Level::Warning, Some(id), "conflict before the game");
            let pick = status.ask(
                "The saves changed on this device and in the cloud since the last sync.",
                &format!("{cloud}The copy you do not keep is backed up."),
                &[
                    "Keep this device's saves",
                    "Use the cloud saves",
                    "Play without syncing",
                ],
                2,
            );
            let side = match pick {
                0 => Side::Local,
                1 => Side::Cloud,
                _ => {
                    log(Level::Warning, Some(id), "playing without syncing");
                    return Before {
                        start: true,
                        upload: false,
                    };
                }
            };
            status.working("Resolving the conflict…");
            match syncer.resolve(id, side) {
                Ok(outcome) => {
                    let text = outcome_text(outcome);
                    log(Level::Info, Some(id), &format!("conflict resolved: {text}"));
                    status.done(capitalize(&text), false);
                    Before {
                        start: true,
                        upload: true,
                    }
                }
                Err(err) => {
                    log(Level::Error, Some(id), &format!("resolving failed: {err}"));
                    let play = status.ask(
                        &format!("Resolving the conflict failed: {err}"),
                        "Nothing is uploaded after the game until the conflict is resolved in \
                         SteamShelve's Saves panel.",
                        &["Play without syncing", "Don't play"],
                        0,
                    ) == 0;
                    if !play {
                        log(Level::Info, Some(id), "did not play");
                    }
                    Before {
                        start: play,
                        upload: false,
                    }
                }
            }
        }
        Ok((outcome, _)) => {
            let text = outcome_text(outcome);
            log(Level::Info, Some(id), &format!("before the game: {text}"));
            status.done(capitalize(&text), false);
            Before {
                start: true,
                upload: true,
            }
        }
        Err(err) => {
            log(
                Level::Warning,
                Some(id),
                &format!("cannot sync before the game: {err}"),
            );
            let play = status.ask(
                &format!("Cannot sync the saves: {}", cloud::brief(&err.to_string())),
                "The game uses the saves on this device, which may be older than the cloud's.",
                &["Play with this device's saves", "Don't play"],
                0,
            ) == 0;
            log(
                Level::Info,
                Some(id),
                if play {
                    "started with the saves on this device"
                } else {
                    "did not play"
                },
            );
            Before {
                start: play,
                upload: play && err.is_transient(),
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Stopped {
    Skipped,
    TimedOut,
}

/// Handles a check before the game that the user skipped or that took too long. The game
/// starts with this device's saves; the upload after it runs as usual and reports a
/// conflict when the cloud changed.
fn stopped_check(id: &str, stopped: Stopped, status: &Status) -> Before {
    let play = match stopped {
        Stopped::Skipped => {
            log(Level::Warning, Some(id), "skipped the cloud check");
            true
        }
        Stopped::TimedOut => {
            log(
                Level::Warning,
                Some(id),
                &format!("the cloud check took over {} s", CHECK_LIMIT.as_secs()),
            );
            status.ask(
                &format!(
                    "The cloud did not answer within {} s.",
                    CHECK_LIMIT.as_secs()
                ),
                "The game uses the saves on this device, which may be older than the cloud's.",
                &["Play with this device's saves", "Don't play"],
                0,
            ) == 0
        }
    };
    if !play {
        log(Level::Info, Some(id), "did not play");
    }
    Before {
        start: play,
        upload: play,
    }
}

/// Uploads after the game, trying again after each of [`RETRY_DELAYS`]. When every try
/// fails, asks whether to try again or leave the upload queued.
fn after_game(setup: &SyncSetup, id: &str, status: &Status) {
    let syncer = setup.syncer();
    let mut delays = RETRY_DELAYS.iter();
    loop {
        status.working("Uploading the saves…");
        match syncer.sync_checked(id) {
            Ok((Outcome::Conflict, _)) => {
                log(Level::Warning, Some(id), "conflict after the game");
                status.done(
                    "The saves changed here and in the cloud. Resolve the conflict in \
                     SteamShelve's Saves panel.",
                    true,
                );
                return;
            }
            Ok((outcome, _)) => {
                let text = outcome_text(outcome);
                log(Level::Info, Some(id), &format!("after the game: {text}"));
                status.done(capitalize(&text), false);
                return;
            }
            Err(err) if !err.is_transient() => {
                log(Level::Error, Some(id), &format!("cannot upload: {err}"));
                status.done(
                    format!(
                        "The saves were not uploaded: {}",
                        cloud::brief(&err.to_string())
                    ),
                    true,
                );
                return;
            }
            Err(err) => {
                let brief = cloud::brief(&err.to_string()).to_owned();
                if let Some(&delay) = delays.next() {
                    for left in (1..=delay).rev() {
                        status
                            .working(format!("Upload failed: {brief}\nTrying again in {left} s…"));
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    continue;
                }
                log(
                    Level::Error,
                    Some(id),
                    &format!("upload failed, queued: {err}"),
                );
                let pick = status.ask(
                    "The saves were not uploaded.",
                    &format!(
                        "{brief}\nThey stay queued and upload on the next launch, on Sync now, \
                         or when SteamShelve opens."
                    ),
                    &["Try again", "Leave queued"],
                    1,
                );
                if pick == 1 {
                    return;
                }
            }
        }
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Starts `command`, with its leading `NAME=value` words as environment variables, and
/// waits for it. Returns its exit code, or 1 when it cannot start.
fn start(command: &[String]) -> i32 {
    let (env, command) = launch::split_env(command);
    let Some((program, args)) = command.split_first() else {
        log(Level::Error, None, "run: no game command");
        return 2;
    };
    match Command::new(program).args(args).envs(env).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            log(
                Level::Error,
                None,
                &format!("cannot start {program}: {err}"),
            );
            1
        }
    }
}

/// Appends an entry to the sync log.
pub fn log(level: Level, sync_id: Option<&str>, message: &str) {
    if let Some(dir) = sync::data_dir() {
        sync_log::append(&dir, level, sync_id, message);
    }
}
