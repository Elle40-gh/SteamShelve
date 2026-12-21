use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use steamshelve_core::apply::{self, ApplyError, Progress};
use steamshelve_core::art::{ArtOutcome, ArtReport, ArtSource, SteamGridDb};
use steamshelve_core::config;
use steamshelve_core::manage;
use steamshelve_core::plan::{self, Candidate, PlanContext, PlanItem, Status, Warning};
use steamshelve_core::scan;
use steamshelve_core::shortcuts::{self, ShortcutsFile};
use steamshelve_core::steam::{self, SteamRoot};
use steamshelve_core::sync::{self, Action, Outcome, SyncSetup};

#[derive(Parser)]
#[command(name = "steamshelve-cli", version = steamshelve_core::version(), about = "Add executables to Steam as non-Steam shortcuts")]
struct Cli {
    /// Steam install folder; detected when omitted.
    #[arg(long, global = true)]
    steam_dir: Option<PathBuf>,

    /// Steam user ID (the folder name under `userdata/`).
    #[arg(long, global = true)]
    user: Option<u32>,

    /// Print more detail.
    #[arg(long, short, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Import one or more executables.
    Add {
        #[arg(required = true)]
        exes: Vec<PathBuf>,

        /// Display name; only with a single executable.
        #[arg(long)]
        name: Option<String>,

        /// SteamGridDB search term; only with a single executable.
        #[arg(long)]
        search: Option<String>,

        /// Import even if the executable is inside a game Steam installed.
        #[arg(long)]
        allow_steam_game: bool,

        /// Skip SteamGridDB art.
        #[arg(long)]
        no_art: bool,

        /// Print the plan and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Scan folders for games and show what would be imported. Changes nothing.
    Scan {
        #[arg(required = true)]
        folders: Vec<PathBuf>,

        /// Show games Steam installed as importable.
        #[arg(long)]
        allow_steam_game: bool,
    },
    /// List existing shortcuts.
    List,
    /// Show the detected Steam install, users and libraries, and whether Steam is running.
    Status,
    /// Show the save sync state of every synced game, or sync the named games.
    Sync {
        /// Sync IDs of the games to sync.
        ids: Vec<String>,

        /// Print what would be synced and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Change settings.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Store the SteamGridDB API key.
    SetKey { key: String },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            match err.downcast_ref::<ApplyError>() {
                Some(ApplyError::SteamRunning) => ExitCode::from(2),
                _ => ExitCode::from(1),
            }
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Add {
            exes,
            name,
            search,
            allow_steam_game,
            no_art,
            dry_run,
        } => {
            if exes.len() > 1 && (name.is_some() || search.is_some()) {
                anyhow::bail!("--name and --search need a single executable");
            }
            let candidates: Vec<Candidate> = exes
                .into_iter()
                .map(|exe| Candidate {
                    exe,
                    name: name.clone(),
                    search: search.clone(),
                    allow_steam_game,
                    art: None,
                })
                .collect();
            add(
                cli.steam_dir.as_deref(),
                cli.user,
                &candidates,
                dry_run,
                no_art,
            )
        }
        Command::Scan {
            folders,
            allow_steam_game,
        } => scan(
            cli.steam_dir.as_deref(),
            cli.user,
            &folders,
            allow_steam_game,
            cli.verbose,
        ),
        Command::List => list(cli.steam_dir.as_deref(), cli.user),
        Command::Status => status(cli.steam_dir.as_deref()),
        Command::Sync { ids, dry_run } => sync_games(&ids, dry_run),
        Command::Config {
            command: ConfigCommand::SetKey { key },
        } => {
            let path = config::set_api_key(&key)?;
            println!("Saved the SteamGridDB API key to {}", path.display());
            Ok(())
        }
    }
}

fn status(steam_dir: Option<&Path>) -> anyhow::Result<()> {
    let root = SteamRoot::locate(steam_dir)?;
    let flatpak = if root.flatpak { " (Flatpak)" } else { "" };
    println!("Steam:     {}{flatpak}", root.path.display());
    println!(
        "Running:   {}",
        if steam::is_steam_running() {
            "yes"
        } else {
            "no"
        }
    );

    let users = root.users()?;
    if users.is_empty() {
        println!("Users:     none");
    }
    for (i, user) in users.iter().enumerate() {
        let label = if i == 0 { "Users:" } else { "" };
        let name = user.persona_name.as_deref().unwrap_or("?");
        let recent = if user.most_recent {
            "  (most recent)"
        } else {
            ""
        };
        println!("{label:<10} {}  {name}{recent}", user.account_id);
    }

    let libraries = root.libraries()?;
    for (i, library) in libraries.iter().enumerate() {
        let label = if i == 0 { "Libraries:" } else { "" };
        println!("{label:<10} {}", library.display());
    }
    println!(
        "Games:     {} installed by Steam",
        steam::installed_games(&libraries).len()
    );
    Ok(())
}

fn sync_games(ids: &[String], dry_run: bool) -> anyhow::Result<()> {
    let setup = SyncSetup::new(&config::load_settings()?.sync)?;
    let syncer = setup.syncer();

    let check_only = dry_run || ids.is_empty();
    let ids: Vec<String> = if ids.is_empty() {
        let games = syncer.local_games()?;
        if games.is_empty() {
            println!("No games are synced on this device.");
        }
        games.into_iter().map(|g| g.sync_id).collect()
    } else {
        ids.to_vec()
    };
    let results = sync::parallel_map(&ids, |id| {
        if check_only {
            syncer.check(id).map(|check| {
                let revision = check
                    .cloud
                    .map(|c| format!(" (cloud revision {})", c.revision));
                format!(
                    "{} {id}{}",
                    action_label(check.action),
                    revision.unwrap_or_default()
                )
            })
        } else {
            syncer.sync(id).map(|o| outcome_label(o, id))
        }
    });
    let mut failed = false;
    for (id, result) in ids.iter().zip(results) {
        match result {
            Ok(line) => println!("{line}"),
            Err(err) => {
                failed = true;
                println!("ERROR {id}: {err}");
            }
        }
    }
    if let Some(notice) = setup.store.notice() {
        eprintln!("rclone: {notice}");
    }
    if failed {
        anyhow::bail!("some games could not be synced");
    }
    Ok(())
}

fn action_label(action: Action) -> &'static str {
    match action {
        Action::NoSaves => "NO SAVES",
        Action::Synced => "SYNCED",
        Action::Upload => "UPLOAD",
        Action::Download => "DOWNLOAD",
        Action::Conflict => "CONFLICT",
    }
}

fn outcome_label(outcome: Outcome, id: &str) -> String {
    match outcome {
        Outcome::NoSaves => format!("NO SAVES {id}"),
        Outcome::Synced => format!("SYNCED {id}"),
        Outcome::Uploaded(r) => format!("UPLOADED {id} revision {r}"),
        Outcome::Downloaded(r) => format!("DOWNLOADED {id} revision {r}"),
        Outcome::Conflict => format!("CONFLICT {id}"),
    }
}

fn list(steam_dir: Option<&Path>, user: Option<u32>) -> anyhow::Result<()> {
    let root = SteamRoot::locate(steam_dir)?;
    let users = root.users()?;
    let user = steam::select_user(&users, user)?;
    let file = ShortcutsFile::load(&shortcuts::shortcuts_path(&root.path, user.account_id))?;
    for entry in manage::inspect(&file) {
        let state = match entry.state {
            manage::State::Ok => "OK",
            manage::State::Broken => "BROKEN",
            manage::State::Duplicate => "DUPLICATE",
        };
        println!(
            "{:>10}  {state:<9}  {}  {}",
            entry.app_id, entry.name, entry.exe
        );
    }
    Ok(())
}

fn add(
    steam_dir: Option<&Path>,
    user: Option<u32>,
    candidates: &[Candidate],
    dry_run: bool,
    no_art: bool,
) -> anyhow::Result<()> {
    let root = SteamRoot::locate(steam_dir)?;
    let users = root.users()?;
    let user = steam::select_user(&users, user)?;
    let path = shortcuts::shortcuts_path(&root.path, user.account_id);
    let file = ShortcutsFile::load(&path)?;
    let plan = plan::build_plan(
        candidates,
        &PlanContext {
            existing: file.shortcuts(),
            steam_games: steam::installed_games(&root.libraries()?),
            flatpak: root.flatpak,
        },
    );

    if dry_run {
        for item in &plan.items {
            print_item(&status_label(&item.status), item);
        }
        return Ok(());
    }
    for item in plan.items.iter().filter(|i| !i.status.is_new()) {
        print_item(&status_label(&item.status), item);
    }
    if plan.new_items().next().is_none() {
        return Ok(());
    }

    let source = if no_art {
        None
    } else {
        match config::api_key()? {
            Some(key) => Some(SteamGridDb::new(key)),
            None => {
                eprintln!(
                    "No SteamGridDB API key; adding shortcuts without art. Set {} or run `steamshelve-cli config set-key <KEY>`.",
                    config::API_KEY_ENV
                );
                None
            }
        }
    };
    let report = apply::apply(
        &plan,
        &path,
        source.as_ref().map(|s| s as &dyn ArtSource),
        &mut |p| {
            if let Progress::Art { index, total, name } = p {
                eprintln!("[{}/{total}] art for {name}", index + 1);
            }
        },
    )?;
    for (exe, status) in &report.skipped {
        println!("{}  {}", status_label(status), exe.display());
    }
    for added in &report.added {
        let item = plan
            .new_items()
            .find(|i| i.exe == added.exe)
            .expect("added items come from the plan");
        print_item(&format!("ADDED {}", added.app_id), item);
        if let Some(art) = &added.art {
            print_art(art);
        }
    }
    if let Some(backup) = &report.backup {
        println!("Backup: {}", backup.display());
    }
    if !report.added.is_empty() {
        println!("Start Steam to see the new shortcuts.");
    }
    Ok(())
}

fn status_label(status: &Status) -> String {
    match status {
        Status::New => "NEW".into(),
        Status::AlreadyImported { name } => format!("SKIP already imported as \"{name}\""),
        Status::DuplicateInBatch => "SKIP listed twice".into(),
        Status::SteamGame { name } => {
            format!("SKIP inside Steam game \"{name}\" (use --allow-steam-game)")
        }
        Status::NotAFile => "SKIP not a file".into(),
        Status::NoExecutable => "SKIP no executable found".into(),
    }
}

fn print_item(label: &str, item: &PlanItem) {
    if item.status.is_new() {
        println!("{label}  {}  {}", item.name, item.exe.display());
    } else {
        println!("{label}  {}", item.exe.display());
    }
    for warning in &item.warnings {
        let text = match warning {
            Warning::NameInUse { exe } => {
                format!("a shortcut with this name already points to {exe}")
            }
            Warning::SteamGame { name } => format!("inside the folder of Steam game \"{name}\""),
            Warning::FlatpakAccess { dir } => format!(
                "Flatpak Steam needs access: flatpak override --user --filesystem=\"{}\" com.valvesoftware.Steam",
                dir.display()
            ),
        };
        println!("      warning: {text}");
    }
}

fn print_art(art: &ArtReport) {
    if let Some(error) = &art.error {
        println!("      art: {error}");
        return;
    }
    let parts: Vec<String> = art
        .images
        .iter()
        .map(|(kind, outcome)| {
            let state = match outcome {
                ArtOutcome::Saved(_) => "saved".to_owned(),
                ArtOutcome::Exists(_) => "kept existing".to_owned(),
                ArtOutcome::NotFound => "none".to_owned(),
                ArtOutcome::Failed(reason) => format!("failed ({reason})"),
            };
            format!("{} {state}", kind.label())
        })
        .collect();
    println!(
        "      art: matched \"{}\": {}",
        art.matched.as_deref().unwrap_or("?"),
        parts.join(", ")
    );
}

fn scan(
    steam_dir: Option<&Path>,
    user: Option<u32>,
    folders: &[PathBuf],
    allow_steam_game: bool,
    verbose: bool,
) -> anyhow::Result<()> {
    let root = SteamRoot::locate(steam_dir)?;
    let users = root.users()?;
    let user = steam::select_user(&users, user)?;
    let file = ShortcutsFile::load(&shortcuts::shortcuts_path(&root.path, user.account_id))?;
    let games = scan::scan_folders(folders);
    let plan = plan::build_scan_plan(
        &games,
        allow_steam_game,
        &PlanContext {
            existing: file.shortcuts(),
            steam_games: steam::installed_games(&root.libraries()?),
            flatpak: root.flatpak,
        },
    );
    for (item, game) in plan.items.iter().zip(&games) {
        if matches!(&item.status, Status::SteamGame { name } if steam::is_steam_tool(name)) {
            continue;
        }
        if item.status == Status::NoExecutable {
            println!("{}  {}", status_label(&item.status), game.dir.display());
            continue;
        }
        print_item(&status_label(&item.status), item);
        if verbose {
            for other in game.exes.iter().filter(|e| **e != item.exe) {
                println!("      other: {}", other.display());
            }
        } else if game.exes.len() > 1 {
            println!(
                "      {} other executables (--verbose lists them)",
                game.exes.len() - 1
            );
        }
    }
    let games = plan
        .items
        .iter()
        .filter(|i| !matches!(&i.status, Status::SteamGame { name } if steam::is_steam_tool(name)))
        .count();
    let new = plan.new_items().count();
    println!("{games} games, {new} new");
    Ok(())
}
