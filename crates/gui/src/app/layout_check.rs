//! Renders the window offscreen at several sizes and writes PNGs for a layout review.
//! Run with `XDG_CONFIG_HOME` pointing at a config whose Steam folder is a temp copy:
//! `STEAMSHELVE_LAYOUT_OUT=<dir> cargo test -p steamshelve-gui -- --ignored layout`.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::{SteamShelveApp, Tab};

const WIDTHS: [f32; 3] = [700.0, 900.0, 1280.0];

#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_screenshots() {
    let Some(out) = std::env::var_os("STEAMSHELVE_LAYOUT_OUT").map(PathBuf::from) else {
        eprintln!("skipped: STEAMSHELVE_LAYOUT_OUT not set");
        return;
    };
    std::fs::create_dir_all(&out).unwrap();
    for width in WIDTHS {
        for (tab, tab_name) in [(Tab::Import, "import"), (Tab::Shortcuts, "shortcuts")] {
            for panel in [false, true] {
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(width, 700.0))
                    .allow_missing_glyphs()
                    .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
                harness.state_mut().tab = tab;
                settle(&mut harness);
                if panel {
                    let label = if tab == Tab::Import { "auto" } else { "/5" };
                    if let Some(node) = harness.query_all_by_label_contains(label).next() {
                        node.click();
                    }
                    settle(&mut harness);
                }
                let name = format!(
                    "{tab_name}-{width}{}.png",
                    if panel { "-panel" } else { "" }
                );
                harness.render().unwrap().save(out.join(name)).unwrap();
            }
        }
    }
}

/// Renders the Shortcuts tab with presets turned on through the ⏷ menu of the first row,
/// with the menu open.
#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_presets() {
    let Some(out) = std::env::var_os("STEAMSHELVE_LAYOUT_OUT").map(PathBuf::from) else {
        eprintln!("skipped: STEAMSHELVE_LAYOUT_OUT not set");
        return;
    };
    std::fs::create_dir_all(&out).unwrap();
    for width in WIDTHS {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(width, 700.0))
            .allow_missing_glyphs()
            .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
        harness.state_mut().tab = Tab::Shortcuts;
        settle(&mut harness);
        for preset in harness.state().settings.presets() {
            if preset.unavailable_reason().is_some() {
                continue;
            }
            harness.query_all_by_label("⏷").next().unwrap().click();
            settle(&mut harness);
            harness.get_by_label(&preset.name).click();
            settle(&mut harness);
            harness.key_press(egui::Key::Escape);
            settle(&mut harness);
        }
        harness.query_all_by_label("⏷").next().unwrap().click();
        settle(&mut harness);
        harness
            .render()
            .unwrap()
            .save(out.join(format!("presets-{width}.png")))
            .unwrap();
        harness.key_press(egui::Key::Escape);
        settle(&mut harness);
        for (button, name) in [
            ("Apply a preset to shown shortcuts…", "apply"),
            ("Edit presets…", "editor"),
        ] {
            harness.get_by_label("Presets").click();
            settle(&mut harness);
            harness.get_by_label(button).click();
            settle(&mut harness);
            let file = format!("presets-{name}-{width}.png");
            harness.render().unwrap().save(out.join(file)).unwrap();
            harness.get_by_label("Cancel").click();
            settle(&mut harness);
        }
    }
}

/// Renders the Shortcuts tab with the Saves panel of the first shortcut open, at each
/// width, and the conflict window of the `run` wrapper. With `STEAMSHELVE_LAYOUT_SYNCED`
/// set to a synced shortcut's name, also renders its Saves panel.
#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_saves() {
    let Some(out) = std::env::var_os("STEAMSHELVE_LAYOUT_OUT").map(PathBuf::from) else {
        eprintln!("skipped: STEAMSHELVE_LAYOUT_OUT not set");
        return;
    };
    std::fs::create_dir_all(&out).unwrap();
    for width in WIDTHS {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(width, 700.0))
            .allow_missing_glyphs()
            .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
        harness.state_mut().tab = Tab::Shortcuts;
        harness.state_mut().info = None;
        settle(&mut harness);
        harness
            .render()
            .unwrap()
            .save(out.join(format!("saves-list-{width}.png")))
            .unwrap();
        let state = ["Synced", "Queued", "Launch once", "Conflict", "Off"]
            .into_iter()
            .find_map(|label| harness.query_all_by_label(label).next().map(|_| label))
            .unwrap();
        harness.query_all_by_label(state).next().unwrap().click();
        settle(&mut harness);
        harness
            .render()
            .unwrap()
            .save(out.join(format!("saves-panel-{width}.png")))
            .unwrap();
        if let Ok(name) = std::env::var("STEAMSHELVE_LAYOUT_SYNCED") {
            harness
                .query_all_by_role(egui::accesskit::Role::TextInput)
                .next()
                .unwrap()
                .click();
            harness.step();
            harness
                .query_all_by_role(egui::accesskit::Role::TextInput)
                .next()
                .unwrap()
                .type_text(&name);
            settle(&mut harness);
            if let Some(cell) = ["Synced", "Queued", "Launch once", "Conflict", "Not checked"]
                .into_iter()
                .find_map(|label| harness.query_all_by_label(label).next())
            {
                cell.click();
            }
            settle(&mut harness);
            harness
                .render()
                .unwrap()
                .save(out.join(format!("saves-synced-{width}.png")))
                .unwrap();
        }
    }

    use crate::status::{StatusWindow, View};
    let views = [
        (
            "status-working",
            View::Checking("Checking the cloud saves…".into()),
        ),
        (
            "status-done",
            View::Done {
                text: "Downloaded revision 3".into(),
                problem: false,
            },
        ),
        (
            "status-retry",
            View::Working(
                "Upload failed: rclone cat failed: couldn't connect\nTrying again in 8 s…".into(),
            ),
        ),
        (
            "status-session",
            View::Ask {
                text: "Cuphead was started on deck (2026-10-31 12:34) and its saves are not \
                       in the cloud yet."
                    .into(),
                detail: "If you play here, you start from the last uploaded saves. The two \
                         copies conflict later and you pick one."
                    .into(),
                choices: vec!["Play anyway".into(), "Quit".into()],
            },
        ),
        (
            "saves-conflict",
            View::Ask {
                text: "The saves changed on this device and in the cloud since the last sync."
                    .into(),
                detail: "Cloud: revision 10 from Deck, 2026-10-28 23:51. The copy you do not \
                         keep is backed up."
                    .into(),
                choices: vec![
                    "Keep this device's saves".into(),
                    "Use the cloud saves".into(),
                    "Play without syncing".into(),
                ],
            },
        ),
        (
            "status-cannot-sync",
            View::Ask {
                text: "Cannot sync the saves: Sign-in expired. Sign in again in Settings → \
                       Save sync → Account."
                    .into(),
                detail: "The game uses the saves on this device, which may be older than the \
                         cloud's."
                    .into(),
                choices: vec!["Play with this device's saves".into(), "Don't play".into()],
            },
        ),
        (
            "status-failed",
            View::Ask {
                text: "The saves were not uploaded.".into(),
                detail: "rclone copyto failed: couldn't connect\nThey stay queued and upload \
                         on the next launch, on Sync now, or when SteamShelve opens."
                    .into(),
                choices: vec!["Try again".into(), "Leave queued".into()],
            },
        ),
    ];
    for (file, view) in views {
        let app = StatusWindow::preview("Cuphead", view);
        let mut harness = Harness::builder()
            .with_size(egui::vec2(520.0, 240.0))
            .allow_missing_glyphs()
            .build_eframe(|_| app);
        harness.step();
        harness
            .render()
            .unwrap()
            .save(out.join(format!("{file}.png")))
            .unwrap();
    }
}

/// Renders the Settings window at each width.
#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_settings() {
    let Some(out) = std::env::var_os("STEAMSHELVE_LAYOUT_OUT").map(PathBuf::from) else {
        eprintln!("skipped: STEAMSHELVE_LAYOUT_OUT not set");
        return;
    };
    std::fs::create_dir_all(&out).unwrap();
    for width in WIDTHS {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(width, 700.0))
            .allow_missing_glyphs()
            .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
        harness.state_mut().info = None;
        settle(&mut harness);
        harness.get_by_label("Settings").click();
        settle(&mut harness);
        harness
            .render()
            .unwrap()
            .save(out.join(format!("settings-{width}.png")))
            .unwrap();
    }
}

/// Renders the header and the Sync log window. Needs save sync set up and a `run.log`
/// with a warning or error in the data folder.
#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_sync_log() {
    let Some(out) = std::env::var_os("STEAMSHELVE_LAYOUT_OUT").map(PathBuf::from) else {
        eprintln!("skipped: STEAMSHELVE_LAYOUT_OUT not set");
        return;
    };
    std::fs::create_dir_all(&out).unwrap();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(900.0, 600.0))
        .allow_missing_glyphs()
        .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
    harness.state_mut().info = None;
    settle(&mut harness);
    harness
        .render()
        .unwrap()
        .save(out.join("sync-log-header.png"))
        .unwrap();
    harness.state_mut().sync_view.log.show();
    settle(&mut harness);
    harness
        .render()
        .unwrap()
        .save(out.join("sync-log-window.png"))
        .unwrap();
}

/// Steps the app until background work (Steam load, folder scans) has reported back.
fn settle(harness: &mut Harness<'_, SteamShelveApp>) {
    for _ in 0..40 {
        harness.step();
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_import_exclusions() {
    let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
    let folder = out.join("games");
    for name in ["Alpha", "Zulu"] {
        let dir = folder.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.exe")), "").unwrap();
    }
    let alternate = folder.join("Zulu/alternate.exe");
    std::fs::write(&alternate, "").unwrap();
    let games = steamshelve_core::scan::scan_folders(std::slice::from_ref(&folder));
    for width in WIDTHS {
        for grid in [false, true] {
            let mut harness = Harness::builder()
                .with_size(egui::vec2(width, 700.0))
                .allow_missing_glyphs()
                .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
            settle(&mut harness);
            {
                let app = harness.state_mut();
                app.rows.clear();
                app.settings.excluded_exes.clear();
                app.merge_scan(&folder, games.clone());
                app.grid_view = grid;
                app.show_excluded = true;
                app.group_by = super::GroupBy::None;
                let row = app.rows.iter_mut().find(|r| r.name == "Zulu").unwrap();
                row.exe = alternate.clone();
                app.refresh_statuses();
            }
            settle(&mut harness);
            let target_label = harness
                .state()
                .rows
                .iter()
                .find(|r| r.name == "Zulu")
                .unwrap()
                .exclusion_label();
            harness.get_by_label(&target_label).click();
            settle(&mut harness);
            assert!(
                steamshelve_core::config::load_settings()
                    .unwrap()
                    .is_excluded(&alternate)
            );
            {
                let app = harness.state_mut();
                app.settings = steamshelve_core::config::load_settings().unwrap();
                app.rows.clear();
                app.merge_scan(&folder, games.clone());
                let i = app.rows.iter().position(|r| r.name == "Zulu").unwrap();
                assert_ne!(app.rows[i].exe, alternate);
                assert!(app.rows[i].excluded);
                assert!(!app.rows[i].will_import());
                app.show_excluded = false;
                assert!(!app.groups().iter().any(|g| g.rows.contains(&i)));
                let other = app.rows.iter().position(|r| r.name == "Alpha").unwrap();
                app.toggle_excluded(other);
                let exes = app.rows[i].exes.clone();
                app.settings.set_excluded_exes(&exes, true);
                app.refresh_statuses();
                app.show_excluded = true;
            }
            settle(&mut harness);
            let view = if grid { "grid" } else { "list" };
            harness
                .render()
                .unwrap()
                .save(out.join(format!("exclude-{view}-{width}.png")))
                .unwrap();
            let target_label = harness
                .state()
                .rows
                .iter()
                .find(|r| r.name == "Zulu")
                .unwrap()
                .exclusion_label();
            harness.get_by_label(&target_label).click();
            settle(&mut harness);
            let app = harness.state();
            let row = app.rows.iter().find(|r| r.name == "Zulu").unwrap();
            assert!(!app.settings.exclusions().contains_any(&row.exes));
            assert!(!row.excluded);
            assert!(
                app.rows
                    .iter()
                    .find(|r| r.name == "Alpha")
                    .unwrap()
                    .excluded
            );
            let app = harness.state_mut();
            let other = app.rows.iter().position(|r| r.name == "Alpha").unwrap();
            let picked = app.rows.remove(other).exe;
            app.show_excluded = false;
            app.handle(super::Msg::PickedFiles(vec![picked.clone()]));
            assert!(app.show_excluded);
            let i = app.rows.iter().position(|r| r.exe == picked).unwrap();
            assert!(app.rows[i].excluded);
            assert!(app.groups().iter().any(|g| g.rows.contains(&i)));
        }
    }
}

/// Renders the Save sync steps in each setup state, with a shell script standing in for
/// rclone. Its behaviour is read from a `mode` file next to it.
#[cfg(unix)]
#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_setup_steps() {
    use super::SyncDraft;
    use std::os::unix::fs::PermissionsExt;
    use steamshelve_core::cloud::StoreKind;
    use steamshelve_core::config::SyncSettings;

    let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
    let bin = out.join("fake-rclone");
    std::fs::create_dir_all(bin.join("root")).unwrap();
    let rclone = bin.join("rclone");
    std::fs::write(
        &rclone,
        r#"#!/bin/sh
dir=$(dirname "$0"); mode=$(cat "$dir/mode")
path() { echo "$dir/root/$(echo "$1" | tr ':' '/')"; }
case "$1" in
  version) echo "rclone v1.76.0" ;;
  listremotes) [ "$mode" = new ] || printf 'gdrive:   drive\nbox:      dropbox\n' ;;
  config) [ "$mode" = shared ] && printf '[gdrive]\ntype = drive\n' \
            || printf '[gdrive]\ntype = drive\nclient_id = 123.apps\n' ;;
  *) if [ "$mode" = expired ]; then
       echo "2026/11/10 12:00:00 CRITICAL: couldn't fetch token: unauthorized_client" >&2; exit 1
     fi
     [ "$mode" = slow ] && sleep 5
     case "$1" in
       copyto) mkdir -p "$(dirname "$(path "$3")")"; cp "$2" "$(path "$3")" ;;
       cat) cat "$(path "$2")" ;;
       deletefile) rm -f "$(path "$2")" ;;
       lsjson) echo "[]" ;;
     esac ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&rclone, std::fs::Permissions::from_mode(0o755)).unwrap();
    for name in ["off", "missing", "shared", "new", "expired", "done", "slow"] {
        let mode = if name == "missing" || name == "done" {
            "ok"
        } else {
            name
        };
        std::fs::write(bin.join("mode"), mode).unwrap();
        let settings = match name {
            "off" => SyncSettings::default(),
            _ => SyncSettings {
                store: Some(StoreKind::Rclone),
                rclone: Some(if name == "missing" {
                    bin.join("missing")
                } else {
                    rclone.clone()
                }),
                remote: (name != "new").then(|| "gdrive".to_owned()),
                ..SyncSettings::default()
            },
        };
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 900.0))
            .allow_missing_glyphs()
            .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
        harness.state_mut().info = None;
        settle(&mut harness);
        harness.state_mut().open_settings();
        harness.state_mut().settings_draft.as_mut().unwrap().sync = SyncDraft::new(&settings);
        settle(&mut harness);
        harness
            .render()
            .unwrap()
            .save(out.join(format!("setup-{name}.png")))
            .unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs fresh temp config/data, APPIMAGE, APPDIR and STEAMSHELVE_LAYOUT_OUT"]
fn layout_appimage_startup() {
    let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
    let installation = steamshelve_core::appimage::Installation::current().unwrap();
    let temp = std::env::temp_dir();
    for path in [
        installation.source.clone(),
        installation.image.clone(),
        steamshelve_core::config::config_path().unwrap(),
    ] {
        assert!(
            path.starts_with(&temp),
            "test paths must be in the temp folder"
        );
    }
    let mut harness = Harness::builder()
        .with_size(egui::vec2(700.0, 700.0))
        .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
    settle(&mut harness);
    assert!(harness.state().install_dialog.is_some());
    harness
        .render()
        .unwrap()
        .save(out.join("appimage-startup.png"))
        .unwrap();
    harness.get_by_label("Skip").click();
    harness.run_steps(2);
    assert!(harness.state().install_dialog.is_none());
    assert!(!installation.image.exists());
    assert!(
        steamshelve_core::config::load_settings()
            .unwrap()
            .appimage_install_dismissed
    );
    drop(harness);
    let mut harness = Harness::builder()
        .with_size(egui::vec2(700.0, 700.0))
        .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
    settle(&mut harness);
    assert!(harness.state().install_dialog.is_none());
    harness.state_mut().open_settings();
    settle(&mut harness);
    harness.get_by_label("Install…").click();
    harness.run_steps(2);
    harness.get_by_label("Install for this user").click();
    settle(&mut harness);
    assert!(harness.state().install_dialog.is_none());
    assert!(harness.state().appimage.as_ref().unwrap().installed());
    let link = PathBuf::from(&harness.state().program);
    assert_eq!(std::fs::read_link(&link).unwrap(), installation.image);
    assert!(installation.source.is_file());
    let data_home = std::env::var_os("XDG_DATA_HOME").unwrap();
    let desktop = PathBuf::from(data_home).join("applications/steamshelve.desktop");
    assert!(
        std::process::Command::new("desktop-file-validate")
            .arg(desktop)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(PathBuf::from(crate::run::program()), link);
    assert_eq!(std::fs::read_link(link).unwrap(), installation.image);
}

#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_touch() {
    layout_touch_at(&[egui::vec2(800.0, 560.0), egui::vec2(1280.0, 800.0)]);
    let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
    touch_sync_question(&out);
}

#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and a temp Steam copy"]
fn layout_touch_steam() {
    layout_touch_at(&[egui::vec2(960.0, 540.0)]);
}

fn layout_touch_at(sizes: &[egui::Vec2]) {
    use steamshelve_core::shortcuts::{NewShortcut, ShortcutsFile};
    use steamshelve_core::{cloud::StoreKind, config::SyncSettings, sync};

    let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
    let games = out.join("touch-games");
    for name in ["A Short Hike", "Celeste", "Hollow Knight", "Tunic"] {
        let folder = games.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{name}.exe")), b"exe").unwrap();
    }
    let found = steamshelve_core::scan::scan_folders(std::slice::from_ref(&games));
    for &size in sizes {
        let mut harness = Harness::builder()
            .with_size(size)
            .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
        if size.y == 540.0 {
            harness.input_mut().safe_area_insets =
                Some(egui::SafeAreaInsets(egui::epaint::MarginF32 {
                    top: 36.0,
                    bottom: 36.0,
                    ..Default::default()
                }));
        }
        settle(&mut harness);
        let long = games.join("a-very-long-folder-name".repeat(8));
        {
            let app = harness.state_mut();
            app.settings.touch_layout = true;
            app.settings.scan_folders = vec![long.clone()];
            app.rows.clear();
        }
        settle(&mut harness);
        harness.get_by_label("Add games…").click();
        settle(&mut harness);
        let remove = harness
            .get_by_role_and_label(egui::accesskit::Role::Button, &long.display().to_string())
            .rect();
        harness
            .render()
            .unwrap()
            .save(out.join(format!("touch-add-long-{}.png", size.x as usize)))
            .unwrap();
        let edge = harness.get_by_label("Done").rect().right();
        assert!(
            remove.right() <= edge + 0.5,
            "Remove ends at {}",
            remove.right()
        );
        harness.get_by_label("Done").click();
        let mut file = ShortcutsFile::default();
        for game in &found {
            file.add(&NewShortcut {
                name: game.name.clone(),
                exe: game.exes[0].clone(),
                start_dir: game.dir.clone(),
                icon: None,
            });
        }
        let celeste = file
            .shortcuts()
            .into_iter()
            .find(|s| s.name == "Celeste")
            .unwrap();
        let key = celeste.key.to_owned();
        let options = format!("\"{}\" run celeste -- %command%", crate::run::program());
        let (exe, options) = steamshelve_core::launch::stored_command(celeste.exe, &options);
        file.set_field(&key, "exe", &exe);
        file.set_field(&key, "LaunchOptions", &options);
        let save_folder = games.join("Celeste/Saves");
        std::fs::create_dir_all(&save_folder).unwrap();
        let sync_settings = SyncSettings {
            store: Some(StoreKind::Folder),
            folder: Some(out.join("cloud")),
            ..Default::default()
        };
        {
            let app = harness.state_mut();
            app.info = None;
            app.settings.touch_layout = true;
            app.settings.scan_folders = vec![games.clone()];
            app.rows.clear();
            app.merge_scan(&games, found.clone());
            let steam = app.steam.as_mut().unwrap();
            steam.shortcuts = file.clone();
            steam.bytes = file.to_bytes();
            app.reload_manager();
            app.settings.sync = sync_settings.clone();
            app.sync_setup = Some(std::sync::Arc::new(
                sync::SyncSetup::new(&sync_settings).unwrap(),
            ));
        }
        settle(&mut harness);
        let width = size.x as usize;
        harness
            .render()
            .unwrap()
            .save(out.join(format!("touch-import-{width}.png")))
            .unwrap();
        let shot = |harness: &mut Harness<'_, SteamShelveApp>, name: &str| {
            settle(harness);
            harness
                .render()
                .unwrap()
                .save(out.join(format!("touch-{name}-{width}.png")))
                .unwrap();
        };
        if size.y == 540.0 {
            let row = harness.get_by_label("Hollow Knight").rect();
            assert!(row.bottom() < 440.0);
            assert!(harness.get_by_label("Settings").rect().top() >= 36.0);
            harness.get_by_label("⊞ Grid").click();
            shot(&mut harness, "import-grid");
            harness.state_mut().tab = Tab::Shortcuts;
            shot(&mut harness, "shortcuts");
            assert!(harness.get_by_label("Hollow Knight").rect().bottom() < 440.0);
            harness.get_by_label("⊞ Grid").click();
            shot(&mut harness, "shortcuts-grid");
            continue;
        }
        harness.get_by_label("View · All").click();
        shot(&mut harness, "view");
        harness.get_by_label("Done").click();
        harness.get_by_label("Add games…").click();
        shot(&mut harness, "add");
        harness.get_by_label("Done").click();
        harness.get_by_label("⊞ Grid").click();
        shot(&mut harness, "import-grid");
        harness.get_by_label("☰ List").click();
        settle(&mut harness);
        harness.get_by_label("A Short Hike").click();
        shot(&mut harness, "import-page");
        harness.get_by_label("Art").click();
        shot(&mut harness, "art");
        harness.get_by_label("‹ Import").click();
        settle(&mut harness);
        assert!(harness.state().game_page.is_none());
        let shortcut = file
            .shortcuts()
            .into_iter()
            .find(|s| s.name == "Celeste")
            .unwrap();
        {
            let app = harness.state_mut();
            app.sync_view.local.insert(
                "celeste".into(),
                sync::LocalGame {
                    sync_id: "celeste".into(),
                    name: "Celeste".into(),
                    save_paths: vec![save_folder.clone()],
                    synced: None,
                    app_id: Some(shortcut.app_id),
                    session_open: false,
                },
            );
            app.sync_view.checks.insert(
                "celeste".into(),
                Ok(sync::Check {
                    action: sync::Action::Synced,
                    local: Default::default(),
                    cloud: None,
                }),
            );
        }
        harness.state_mut().tab = super::Tab::Shortcuts;
        shot(&mut harness, "shortcuts");
        harness.get_by_label("Tools").click();
        shot(&mut harness, "tools");
        harness.get_by_label("Done").click();
        settle(&mut harness);
        harness.get_by_label("Celeste").click();
        shot(&mut harness, "shortcut-page");
        harness.get_by_label("Saves").click();
        shot(&mut harness, "saves");
        harness.get_by_label("‹ Shortcuts").click();
        settle(&mut harness);
        harness.state_mut().open_settings();
        settle(&mut harness);
        harness
            .render()
            .unwrap()
            .save(out.join(format!("touch-settings-{width}.png")))
            .unwrap();
        harness.get_by_label("Save sync").click();
        settle(&mut harness);
        harness
            .render()
            .unwrap()
            .save(out.join(format!("touch-setup-{width}.png")))
            .unwrap();
        harness.get_by_label("Transfer setup").click();
        settle(&mut harness);
        harness.get_by_label("Export");
        harness.get_by_label("Import");
        harness
            .render()
            .unwrap()
            .save(out.join(format!("touch-transfer-{width}.png")))
            .unwrap();
        harness.get_by_label("General").click();
        settle(&mut harness);
        harness.get_by_label("Touch layout").click();
        harness.get_by_label("Cancel").click();
        settle(&mut harness);
        assert!(harness.state().settings.touch_layout);
        harness.state_mut().open_settings();
        settle(&mut harness);
        harness.get_by_label("Touch layout").click();
        harness.get_by_label("Save").click();
        settle(&mut harness);
        assert!(!harness.state().settings.touch_layout);
        assert!(
            !steamshelve_core::config::load_settings()
                .unwrap()
                .touch_layout
        );
        assert!(harness.state().settings_draft.is_none());
        harness.state_mut().open_settings();
        settle(&mut harness);
        harness.get_by_label("Enabled").click();
        harness.get_by_label("Save").click();
        settle(&mut harness);
        assert!(harness.state().settings.touch_layout);
        assert!(
            steamshelve_core::config::load_settings()
                .unwrap()
                .touch_layout
        );
    }
}

fn touch_sync_question(out: &std::path::Path) {
    let mut settings = steamshelve_core::config::load_settings().unwrap();
    settings.touch_layout = false;
    steamshelve_core::config::save_settings(&settings).unwrap();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(720.0, 420.0))
        .build_eframe(|_| {
            let mut window = crate::status::StatusWindow::preview(
                "Celeste",
                crate::status::View::Ask {
                    text: "The saves changed on this device and in the cloud.".into(),
                    detail: "Cloud: revision 10 from Handheld. The other copy is backed up.".into(),
                    choices: vec![
                        "Keep this device's saves".into(),
                        "Use the cloud saves".into(),
                        "Play without syncing".into(),
                    ],
                },
            );
            window.touch_layout = true;
            window
        });
    harness.run();
    harness
        .render()
        .unwrap()
        .save(out.join("touch-sync-question.png"))
        .unwrap();
}

/// Renders the README screenshots. Run with `XDG_CONFIG_HOME` and `XDG_DATA_HOME` set to
/// the `config` and `data` folders that `docs/images/make_demo.py` writes.
#[test]
#[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT and the demo folders"]
fn layout_readme() {
    let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
    std::fs::create_dir_all(&out).unwrap();
    let size = egui::vec2(1280.0, 690.0);
    let shots = [
        ("shortcuts-grid", Tab::Shortcuts, "⊞ Grid"),
        ("shortcuts-list", Tab::Shortcuts, "☰ List"),
    ];
    for (name, tab, click) in shots {
        let mut harness = Harness::builder()
            .with_size(size)
            .build_eframe(|cc| SteamShelveApp::new(cc.egui_ctx.clone()));
        harness.state_mut().tab = tab;
        settle(&mut harness);
        harness.get_by_label(click).click();
        settle(&mut harness);
        settle(&mut harness);
        harness.hover_at(egui::pos2(-10.0, -10.0));
        harness.state_mut().steam_running = Some(false);
        harness.step();
        harness
            .render()
            .unwrap()
            .save(out.join(format!("{name}.png")))
            .unwrap();
    }
}
