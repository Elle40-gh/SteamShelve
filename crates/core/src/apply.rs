//! Imports the new items of an [`ImportPlan`]: fetches art, writes `shortcuts.vdf`, and
//! moves the art into `grid/`.

use std::path::{Path, PathBuf};

use crate::art::{self, ArtOutcome, ArtReport, ArtSource};
use crate::plan::{Candidate, ImportPlan, PlanContext, Status, build_plan};
use crate::shortcuts::{self, NewShortcut, ShortcutsError, ShortcutsFile};
use crate::steam;

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("Steam is running; close it and try again")]
    SteamRunning,
    #[error("shortcuts.vdf changed during the import; nothing was imported. Import again")]
    Changed,
    #[error(transparent)]
    Shortcuts(#[from] ShortcutsError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    pub app_id: u32,
    pub name: String,
    pub exe: PathBuf,
    /// `None` when art was not requested.
    pub art: Option<ArtReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub added: Vec<Added>,
    /// New items that an import running at the same time added first.
    pub skipped: Vec<(PathBuf, Status)>,
    /// Backup of the previous `shortcuts.vdf`, if one existed.
    pub backup: Option<PathBuf>,
}

/// Progress events, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress<'a> {
    /// Fetching art for item `index` (0-based) of `total`.
    Art {
        index: usize,
        total: usize,
        name: &'a str,
    },
    Writing,
}

/// Adds the plan's new items to the `shortcuts.vdf` at `path`.
///
/// Reloads the file and skips items that became duplicates since the plan was built.
/// With `art`, downloads art into a staging folder first, then writes the file once
/// with each `icon` set, then moves the art into `grid/` next to `path`'s folder.
/// Writes nothing when there is nothing to add. Fails with
/// [`ApplyError::SteamRunning`] if Steam runs at the start or before the write.
pub fn apply(
    plan: &ImportPlan,
    path: &Path,
    art: Option<&dyn ArtSource>,
    progress: &mut dyn FnMut(Progress<'_>),
) -> Result<Report, ApplyError> {
    apply_with(plan, path, art, progress, &steam::is_steam_running)
}

fn apply_with(
    plan: &ImportPlan,
    path: &Path,
    art: Option<&dyn ArtSource>,
    progress: &mut dyn FnMut(Progress<'_>),
    steam_running: &dyn Fn() -> bool,
) -> Result<Report, ApplyError> {
    if steam_running() {
        return Err(ApplyError::SteamRunning);
    }
    let (mut file, loaded) = ShortcutsFile::load_with_bytes(path)?;

    let candidates: Vec<Candidate> = plan
        .new_items()
        .map(|item| Candidate {
            exe: item.exe.clone(),
            name: Some(item.name.clone()),
            search: Some(item.search.clone()),
            allow_steam_game: true,
            art: item.art.clone(),
        })
        .collect();
    let recheck = build_plan(
        &candidates,
        &PlanContext {
            existing: file.shortcuts(),
            ..Default::default()
        },
    );

    let mut report = Report::default();
    let mut to_add = Vec::new();
    for item in recheck.items {
        if item.status.is_new() {
            to_add.push(item);
        } else {
            report.skipped.push((item.exe, item.status));
        }
    }
    if to_add.is_empty() {
        return Ok(report);
    }

    let grid = path.parent().unwrap_or(Path::new(".")).join("grid");
    let mut staged = Vec::new();
    // Dropping `staging` deletes it with any file that was not moved into `grid`.
    let staging = art.map(|_| {
        std::fs::create_dir_all(&grid).and_then(|()| {
            tempfile::Builder::new()
                .prefix(".steamshelve-staging-")
                .tempdir_in(&grid)
        })
    });

    let total = to_add.len();
    for (index, item) in to_add.into_iter().enumerate() {
        let quoted_exe = shortcuts::quote(&item.exe);
        let app_id = shortcuts::shortcut_app_id(&quoted_exe, &item.name);
        let art_report = match (art, &staging) {
            (Some(source), Some(Ok(staging))) => {
                progress(Progress::Art {
                    index,
                    total,
                    name: &item.name,
                });
                let (art_report, files) = match &item.art {
                    Some(choice) => {
                        art::fetch_chosen(source, choice, app_id, &grid, staging.path())
                    }
                    None => art::fetch(source, &item.search, app_id, &grid, staging.path()),
                };
                staged.extend(files);
                Some(art_report)
            }
            (Some(_), Some(Err(err))) => Some(ArtReport {
                error: Some(format!("cannot create {}: {err}", grid.display())),
                ..Default::default()
            }),
            _ => None,
        };
        let added_id = file.add(&NewShortcut {
            name: item.name.clone(),
            exe: item.exe.clone(),
            start_dir: item.start_dir,
            icon: art_report
                .as_ref()
                .and_then(|a| a.icon())
                .map(Path::to_path_buf),
        });
        debug_assert_eq!(added_id, app_id);
        report.added.push(Added {
            app_id,
            name: item.name,
            exe: item.exe,
            art: art_report,
        });
    }

    if steam_running() {
        return Err(ApplyError::SteamRunning);
    }
    if shortcuts::read_bytes(path)? != loaded {
        return Err(ApplyError::Changed);
    }
    progress(Progress::Writing);
    report.backup = file.save(path)?;

    for (target, reason) in art::commit(&staged) {
        let outcome = report
            .added
            .iter_mut()
            .filter_map(|a| a.art.as_mut())
            .flat_map(|a| a.images.iter_mut())
            .find(|(_, o)| *o == ArtOutcome::Saved(target.clone()));
        if let Some((_, outcome)) = outcome {
            *outcome = ArtOutcome::Failed(reason);
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::art::tests::{FakeSource, game, image};
    use crate::art::{ArtChoice, ArtKind};

    fn run(
        plan: &ImportPlan,
        path: &Path,
        art: Option<&dyn ArtSource>,
        steam_running: bool,
    ) -> Result<Report, ApplyError> {
        apply_with(plan, path, art, &mut |_| {}, &|| steam_running)
    }

    fn setup() -> (tempfile::TempDir, PathBuf, ImportPlan) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Celeste/game.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"").unwrap();
        let plan = build_plan(
            &[Candidate {
                exe,
                ..Default::default()
            }],
            &PlanContext::default(),
        );
        let path = dir.path().join("config/shortcuts.vdf");
        (dir, path, plan)
    }

    #[test]
    fn apply_adds_new_items_and_writes_the_file() {
        let (_dir, path, plan) = setup();
        let report = run(&plan, &path, None, false).unwrap();
        assert_eq!(report.added.len(), 1);
        assert_eq!(report.added[0].name, "Celeste");
        assert_eq!(report.backup, None);
        let file = ShortcutsFile::load(&path).unwrap();
        assert_eq!(file.shortcuts()[0].app_id, report.added[0].app_id);
    }

    #[test]
    fn apply_refuses_while_steam_runs_and_writes_nothing() {
        let (_dir, path, plan) = setup();
        assert!(matches!(
            run(&plan, &path, None, true),
            Err(ApplyError::SteamRunning)
        ));
        assert!(!path.exists());
    }

    #[test]
    fn apply_twice_skips_the_second_time_without_writing() {
        let (_dir, path, plan) = setup();
        run(&plan, &path, None, false).unwrap();
        let before = fs::read(&path).unwrap();

        let report = run(&plan, &path, None, false).unwrap();
        assert!(report.added.is_empty());
        assert!(matches!(
            report.skipped[0].1,
            Status::AlreadyImported { .. }
        ));
        assert_eq!(report.backup, None);
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn apply_with_art_sets_icon_and_moves_files_into_grid() {
        let (_dir, path, plan) = setup();
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![ArtKind::Hero],
        };
        let mut events = Vec::new();
        let report = apply_with(
            &plan,
            &path,
            Some(&source),
            &mut |p| events.push(format!("{p:?}")),
            &|| false,
        )
        .unwrap();

        let added = &report.added[0];
        let grid = path.parent().unwrap().join("grid");
        let icon = grid.join(format!("{}_icon.ico", added.app_id));
        assert!(grid.join(format!("{}p.png", added.app_id)).exists());
        assert!(icon.exists());
        let file = ShortcutsFile::load(&path).unwrap();
        assert_eq!(file.shortcuts()[0].icon, icon.display().to_string());
        assert_eq!(events.len(), 2);
        let leftovers: Vec<_> = fs::read_dir(&grid)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".steamshelve-staging")
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn apply_downloads_the_chosen_art() {
        let (_dir, path, mut plan) = setup();
        plan.items[0].art = Some(ArtChoice {
            game: game(9, "Celeste Classic"),
            images: vec![(
                ArtKind::Portrait,
                image("https://cdn.example/portrait-2", Some("image/png")),
            )],
        });
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![],
        };
        let report = run(&plan, &path, Some(&source), false).unwrap();

        let added = &report.added[0];
        let art = added.art.as_ref().unwrap();
        assert_eq!(art.matched.as_deref(), Some("Celeste Classic"));
        assert_eq!(art.icon(), None);
        let grid = path.parent().unwrap().join("grid");
        assert_eq!(
            fs::read(grid.join(format!("{}p.png", added.app_id))).unwrap(),
            b"https://cdn.example/portrait-2"
        );
        assert_eq!(art::grid_files(&grid, added.app_id).len(), 1);
    }

    #[test]
    fn apply_refuses_if_steam_starts_during_art_download() {
        let (_dir, path, plan) = setup();
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![],
        };
        let calls = std::cell::Cell::new(0);
        let result = apply_with(&plan, &path, Some(&source), &mut |_| {}, &|| {
            calls.set(calls.get() + 1);
            calls.get() > 1
        });
        assert!(matches!(result, Err(ApplyError::SteamRunning)));
        assert!(!path.exists());
        let grid = path.parent().unwrap().join("grid");
        assert_eq!(fs::read_dir(grid).unwrap().count(), 0);
    }

    #[test]
    fn a_file_changed_during_the_import_is_not_overwritten() {
        let (_dir, path, plan) = setup();
        let other = ShortcutsFile::default();
        let calls = std::cell::Cell::new(0);
        let steam_running = || {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                other.save(&path).unwrap();
            }
            false
        };
        let result = apply_with(&plan, &path, None, &mut |_| {}, &steam_running);
        assert!(matches!(result, Err(ApplyError::Changed)));
        assert!(ShortcutsFile::load(&path).unwrap().shortcuts().is_empty());
    }
}
