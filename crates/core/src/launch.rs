//! Finds launch option presets in a shortcut's `LaunchOptions` and adds or removes them.
//!
//! Steam replaces `%command%` with the game command. Without `%command%`, Steam appends
//! the options to the game command as arguments.

use std::path::Path;

use crate::plan::path_key;
use crate::shortcuts::{Shortcut, unquote};

/// The placeholder Steam replaces with the game command.
pub const COMMAND: &str = "%command%";

/// Controls where a preset is placed in the launch options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetKind {
    Environment,
    Wrapper,
    Arguments,
}

impl PresetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Wrapper => "wrapper",
            Self::Arguments => "arguments",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "environment" => Some(Self::Environment),
            "wrapper" => Some(Self::Wrapper),
            "arguments" => Some(Self::Arguments),
            _ => None,
        }
    }
}

/// Stores a preset's name, text and placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    pub text: String,
    pub kind: PresetKind,
}

impl Preset {
    /// Builds a preset and infers placement for config files without a kind.
    pub fn new(name: &str, text: &str) -> Self {
        let kind = if !option_words(text).is_empty()
            && option_words(text).into_iter().all(is_assignment)
        {
            PresetKind::Environment
        } else if starts_argument(text) {
            PresetKind::Arguments
        } else {
            PresetKind::Wrapper
        };
        Self {
            name: name.to_owned(),
            text: text.to_owned(),
            kind,
        }
    }

    pub fn is_env(&self) -> bool {
        self.kind == PresetKind::Environment
    }

    /// Returns why this preset cannot be enabled on this device.
    pub fn unavailable_reason(&self) -> Option<&'static str> {
        if !cfg!(target_os = "linux") && self.kind != PresetKind::Arguments {
            return Some("Wrapper and environment presets require Linux.");
        }
        if self.kind == PresetKind::Wrapper {
            let program = self.text.split_whitespace().next().unwrap_or_default();
            let reason = match program {
                "gamemoderun" => "gamemoderun was not found on PATH.",
                "mangohud" => "mangohud was not found on PATH.",
                _ => return None,
            };
            if !std::env::var_os("PATH").is_some_and(|paths| {
                std::env::split_paths(&paths).any(|dir| executable(&dir.join(program)))
            }) {
                return Some(reason);
            }
        }
        None
    }

    /// Returns an error when the text cannot be used with this placement.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.text.trim().is_empty() {
            return Err("Enter preset text.");
        }
        if self.text.contains(COMMAND) {
            return Err("Leave out %command%; it is added for you.");
        }
        if self.kind == PresetKind::Environment
            && !option_words(&self.text).into_iter().all(is_assignment)
        {
            return Err("Environment settings need NAME=value assignments.");
        }
        if self.kind == PresetKind::Wrapper && starts_argument(&self.text) {
            return Err("Choose Game arguments for text that starts with a flag.");
        }
        Ok(())
    }
}

// Keep quotes and spaces inside values when matching or removing preset text.
fn option_words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = None;
    let mut quote = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch.is_whitespace() && quote.is_none() {
            if let Some(start) = start.take() {
                words.push(&text[start..at]);
            }
            continue;
        }
        start.get_or_insert(at);
        if ch == '\\'
            && quote != Some('\'')
            && chars
                .peek()
                .is_some_and(|(_, next)| *next == '"' || *next == '\\' || *next == '\'')
        {
            chars.next();
        } else if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && (ch == '"' || ch == '\'') {
            quote = Some(ch);
        }
    }
    if let Some(start) = start {
        words.push(&text[start..]);
    }
    words
}

fn starts_argument(text: &str) -> bool {
    let first = text.split_whitespace().next().unwrap_or_default();
    first.starts_with('-')
        || (first.starts_with('/') && !first[1..].contains('/') && !first.contains('\\'))
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    path.is_file()
}

/// Returns the presets used when the config file has none.
pub fn default_presets() -> Vec<Preset> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    vec![
        Preset::new("gamemode", "gamemoderun"),
        Preset::new("MangoHud", "mangohud"),
    ]
}

/// Launch options split for display: the presets found and the remaining text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Split {
    /// Indices into the preset list, in the order found.
    pub presets: Vec<usize>,
    /// The options without the presets and any bare `%command%`.
    pub text: String,
}

/// Finds presets and returns the remaining launch options.
pub fn split(options: &str, presets: &[Preset]) -> Split {
    let parts = Parts::find(options, presets);
    let mut found = parts.prefix.clone();
    found.extend(parts.in_args.iter().map(|m| m.index));
    if found.is_empty() {
        return Split {
            presets: found,
            text: options.to_owned(),
        };
    }
    let args = remove_matches(parts.args, &parts.in_args);
    let before = parts.before.unwrap_or_default();
    let text = if before.is_empty() {
        args
    } else {
        format!("{before} {COMMAND} {args}").trim_end().to_owned()
    };
    Split {
        presets: found,
        text,
    }
}

/// Builds options with environment settings first, wrappers before the game,
/// and game arguments after it. Omits `%command%` when only game argument presets are selected.
/// Returns `text` unchanged when no presets are chosen.
pub fn join(chosen: &[usize], text: &str, presets: &[Preset]) -> String {
    let chosen: Vec<usize> = chosen
        .iter()
        .copied()
        .filter(|&i| i < presets.len())
        .collect();
    if chosen.is_empty() {
        return text.to_owned();
    }
    let (before, after) = match text.find(COMMAND) {
        Some(at) => (&text[..at], &text[at + COMMAND.len()..]),
        None => ("", text),
    };
    let (args, prefix): (Vec<usize>, Vec<usize>) = chosen
        .into_iter()
        .partition(|&i| presets[i].kind == PresetKind::Arguments);
    let args = with_arguments(&args, after, presets);
    assemble(&prefix, before, &args, presets)
}

/// Returns corrected options for argument presets left before `%command%` by older
/// versions, or argument presets after a bare `%command%`. Keeps the order of the game
/// arguments.
pub fn repair_preset_placement(options: &str, presets: &[Preset]) -> Option<String> {
    let parts = Parts::find(options, presets);
    let before = parts.before.as_deref()?;
    let (moved, prefix) = parts.split_prefix(presets);
    let bare = before.is_empty() && prefix.is_empty() && !parts.in_args.is_empty();
    if moved.is_empty() && !bare {
        return None;
    }
    let args = with_arguments(&moved, parts.args, presets);
    Some(assemble(&prefix, before, &args, presets))
}

/// Returns `options` with preset `index` turned on or off, or `options` unchanged when
/// the preset already has that state. Other text and game arguments keep their order.
/// Wrappers and environment settings are placed in list order. An argument preset is
/// inserted among the argument presets in list order, or else at the start of the game
/// arguments. Argument presets left before `%command%` move to the start of the game
/// arguments.
pub fn set_preset(options: &str, presets: &[Preset], index: usize, on: bool) -> String {
    let Some(preset) = presets.get(index) else {
        return options.to_owned();
    };
    let parts = Parts::find(options, presets);
    let in_args = parts.in_args.iter().find(|m| m.index == index);
    if on == (in_args.is_some() || parts.prefix.contains(&index)) {
        return options.to_owned();
    }
    let (mut moved, mut prefix) = parts.split_prefix(presets);
    let mut args = parts.args.trim().to_owned();
    match (preset.kind, in_args) {
        (PresetKind::Arguments, Some(found)) => {
            args = remove_matches(parts.args, std::slice::from_ref(found))
        }
        (PresetKind::Arguments, None) if on => {
            args = insert_argument(parts.args, &parts.in_args, presets, index)
        }
        (PresetKind::Arguments, None) => moved.retain(|&i| i != index),
        _ if on => {
            prefix.push(index);
            prefix.sort_unstable();
        }
        _ => prefix.retain(|&i| i != index),
    }
    let args = with_arguments(&moved, &args, presets);
    assemble(
        &prefix,
        parts.before.as_deref().unwrap_or_default(),
        &args,
        presets,
    )
}

/// A preset found in launch options, with byte and word positions.
struct Match {
    index: usize,
    start: usize,
    end: usize,
    first_word: usize,
    words: usize,
}

/// Launch options with the presets found in each part.
struct Parts<'a> {
    /// Presets found before `%command%`, in the order found.
    prefix: Vec<usize>,
    /// The text before `%command%` without those presets; `None` without `%command%`.
    before: Option<String>,
    /// The game arguments as stored: the text after `%command%`, or all the options.
    args: &'a str,
    /// Argument presets found in `args`.
    in_args: Vec<Match>,
}

impl<'a> Parts<'a> {
    /// Finds wrappers and environment settings anywhere before `%command%`, and argument
    /// presets there only in the run of presets that ends at `%command%`. Flags of a
    /// wrapper typed as text, as in `gamescope -w 3440 -h 1440 -- %command%`, stay text.
    fn find(options: &'a str, presets: &[Preset]) -> Self {
        let (before, args) = match options.find(COMMAND) {
            Some(at) => (Some(&options[..at]), &options[at + COMMAND.len()..]),
            None => (None, options),
        };
        let mut prefix = Vec::new();
        let before = before.map(|text| {
            let (found, words) = find_matches(text, presets, |_| true, &[]);
            let mut run_start = words;
            for m in found.iter().rev() {
                if m.first_word + m.words != run_start {
                    break;
                }
                run_start = m.first_word;
            }
            let found: Vec<Match> = found
                .into_iter()
                .filter(|m| {
                    presets[m.index].kind != PresetKind::Arguments || m.first_word >= run_start
                })
                .collect();
            prefix = found.iter().map(|m| m.index).collect();
            remove_matches(text, &found)
        });
        let (in_args, _) =
            find_matches(args, presets, |p| p.kind == PresetKind::Arguments, &prefix);
        Self {
            prefix,
            before,
            args,
            in_args,
        }
    }

    /// Returns the argument presets found before `%command%`, sorted by list index, and
    /// the other presets found there.
    fn split_prefix(&self, presets: &[Preset]) -> (Vec<usize>, Vec<usize>) {
        let (mut moved, prefix): (Vec<usize>, Vec<usize>) = self
            .prefix
            .iter()
            .partition(|&&i| presets[i].kind == PresetKind::Arguments);
        moved.sort_unstable();
        (moved, prefix)
    }
}

/// Returns the presets that `allow` accepts found in `text`, outside `skip`, each at most
/// once, and the number of words in `text`.
fn find_matches(
    text: &str,
    presets: &[Preset],
    allow: impl Fn(&Preset) -> bool,
    skip: &[usize],
) -> (Vec<Match>, usize) {
    let words = option_words(text);
    let offset = |word: &str| word.as_ptr() as usize - text.as_ptr() as usize;
    let mut found: Vec<Match> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let matched = presets.iter().enumerate().find_map(|(index, preset)| {
            let pattern = option_words(&preset.text);
            (allow(preset)
                && !pattern.is_empty()
                && !skip.contains(&index)
                && !found.iter().any(|m| m.index == index)
                && words[i..].starts_with(&pattern))
            .then_some((index, pattern.len()))
        });
        if let Some((index, len)) = matched {
            let last = words[i + len - 1];
            found.push(Match {
                index,
                start: offset(words[i]),
                end: offset(last) + last.len(),
                first_word: i,
                words: len,
            });
            i += len;
        } else {
            i += 1;
        }
    }
    (found, words.len())
}

/// Returns `text` without the matched spans, trimmed. `found` is in text order.
fn remove_matches(text: &str, found: &[Match]) -> String {
    let mut kept = String::new();
    let mut last = 0;
    for m in found {
        kept.push_str(&text[last..m.start]);
        last = text.len() - text[m.end..].trim_start().len();
    }
    kept.push_str(&text[last..]);
    kept.trim().to_owned()
}

/// Returns `args` with argument preset `index` inserted before the first found argument
/// preset with a higher list index, else after the last one, else at the start.
fn insert_argument(args: &str, found: &[Match], presets: &[Preset], index: usize) -> String {
    let at = found
        .iter()
        .find(|m| m.index > index)
        .map(|m| m.start)
        .or_else(|| found.last().map(|m| m.end))
        .unwrap_or(0);
    [
        args[..at].trim(),
        presets[index].text.trim(),
        args[at..].trim(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

/// Returns the texts of argument presets `chosen` followed by `args`.
fn with_arguments(chosen: &[usize], args: &str, presets: &[Preset]) -> String {
    chosen
        .iter()
        .map(|&i| presets[i].text.trim())
        .chain([args.trim()])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Builds options from environment and wrapper presets `prefix`, the other text before
/// `%command%`, and the game arguments. Omits `%command%` when nothing precedes the game.
fn assemble(prefix: &[usize], before: &str, args: &str, presets: &[Preset]) -> String {
    let texts = |kind| {
        prefix
            .iter()
            .map(|&i| &presets[i])
            .filter(move |p| p.kind == kind)
            .map(|p| p.text.trim())
    };
    let before = before.trim();
    let command = (!before.is_empty() || !prefix.is_empty()).then_some(COMMAND);
    texts(PresetKind::Environment)
        .chain([before])
        .chain(texts(PresetKind::Wrapper))
        .chain(command)
        .chain([args.trim()])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The subcommand of the SteamShelve GUI binary that syncs saves around a game.
pub const RUN: &str = "run";

/// Returns the arguments after `run` when `argv` (the full argument list, program first)
/// starts the wrapper. On Windows, Steam uses launch options that contain `%command%` as
/// the whole command line, so `run` is the first word; otherwise it follows the program.
pub fn run_command(argv: &[String]) -> Option<&[String]> {
    let at = argv.iter().take(2).position(|a| a == RUN)?;
    Some(&argv[at + 1..])
}

/// The save sync wrapper at the start of launch options:
/// `"<program>" run <sync-id> -- <rest>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncWrapper {
    /// The program path without quotes.
    pub program: String,
    pub sync_id: String,
}

/// Returns the save sync wrapper at the start of `options` and the options after it.
/// The program's file name must contain `steamshelve`, ignoring case.
pub fn sync_wrapper(options: &str) -> Option<(SyncWrapper, &str)> {
    let text = options.trim_start();
    let (program, rest) = match text.strip_prefix('"') {
        Some(quoted) => {
            let end = quoted.find('"')?;
            (&quoted[..end], &quoted[end + 1..])
        }
        None => text.split_at(text.find(char::is_whitespace)?),
    };
    let (sync_id, rest) = run_args(program, rest)?;
    let wrapper = SyncWrapper {
        program: program.to_owned(),
        sync_id: sync_id.to_owned(),
    };
    Some((wrapper, rest))
}

/// Returns the sync ID and the text after `--` of `run <sync-id> -- <rest>`, when
/// `program`'s file name contains `steamshelve`, ignoring case.
fn run_args<'a>(program: &str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let (sync_id, rest) = run_id(program, text)?;
    Some((sync_id, after_separator(rest)?))
}

/// Returns the sync ID and the text after it of `run <sync-id> <rest>`, when `program`'s
/// file name contains `steamshelve`, ignoring case.
fn run_id<'a>(program: &str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let file_name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    if !file_name.to_lowercase().contains("steamshelve") {
        return None;
    }
    let rest = text.trim_start().strip_prefix(RUN)?;
    let rest = rest.strip_prefix(char::is_whitespace)?.trim_start();
    let id_end = rest.find(char::is_whitespace)?;
    Some(rest.split_at(id_end))
}

/// Returns the text after a leading `--` word.
fn after_separator(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("--")?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    Some(rest.trim_start())
}

/// The `run` option that names the game exe in the Windows form (see [`stored_command`]).
pub const GAME: &str = "--game";

/// Returns the `exe` and `LaunchOptions` to store for a shortcut whose game command is
/// `exe` (quoted) with `options`. On Windows, Steam always starts `exe` and passes the
/// options, with `%command%` replaced by the quoted `exe`, as its command line. So a
/// shortcut with the save sync wrapper stores the wrapper program as `exe` and names the
/// game with [`GAME`]: `run <sync-id> --game "<game exe>" -- <before> %command% <after>`.
/// `run` puts the game in place of its own path (see [`insert_game`]). On other systems,
/// returns the values unchanged.
pub fn stored_command(exe: &str, options: &str) -> (String, String) {
    if cfg!(windows)
        && let Some(stored) = wrapper_as_exe(exe, options)
    {
        return stored;
    }
    (exe.to_owned(), options.to_owned())
}

/// Returns the wrapper program (quoted) as `exe` and the options with the game exe after
/// [`GAME`], when `options` start with the save sync wrapper.
fn wrapper_as_exe(exe: &str, options: &str) -> Option<(String, String)> {
    let (wrapper, rest) = sync_wrapper(options)?;
    let command = if rest.contains(COMMAND) {
        rest.trim().to_owned()
    } else {
        [COMMAND, rest.trim()].join(" ").trim_end().to_owned()
    };
    Some((
        format!("\"{}\"", wrapper.program),
        format!(
            "{RUN} {} {GAME} \"{}\" -- {command}",
            wrapper.sync_id,
            unquote(exe)
        ),
    ))
}

/// Returns the game exe (quoted as stored) and the options with the save sync wrapper and
/// `%command%`, for a shortcut stored with the wrapper program as `exe` (see
/// [`stored_command`]). Returns `None` for any other shortcut. Reads both forms on every
/// system, and the older Windows form without [`GAME`] (see [`older_game_command`]).
pub fn game_command<'a>(exe: &str, options: &'a str, start_dir: &str) -> Option<(&'a str, String)> {
    let program = exe.trim();
    let program = program
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(program);
    let (sync_id, rest) = run_id(program, options)?;
    let Some(rest) = rest.trim_start().strip_prefix(GAME) else {
        return older_game_command(program, options, start_dir);
    };
    let quoted = rest.strip_prefix(char::is_whitespace)?.trim_start();
    let game_len = quoted.strip_prefix('"')?.find('"')? + 2;
    let (game, rest) = quoted.split_at(game_len);
    let rest = after_separator(rest)?;
    Some((game, format!("\"{program}\" {RUN} {sync_id} -- {rest}")))
}

/// Reads the Windows form without [`GAME`]: `run <sync-id> -- <before> "<game exe>"
/// <after>`. The game exe is the first quoted word whose folder is `start_dir`, else the
/// first quoted word, else the first word that is not `NAME=value`. Saving the shortcut
/// rewrites it with [`GAME`].
fn older_game_command<'a>(
    program: &str,
    options: &'a str,
    start_dir: &str,
) -> Option<(&'a str, String)> {
    let (sync_id, rest) = run_args(program, options)?;
    let mut at = 0;
    let mut unquoted_game = None;
    let mut quoted_words = Vec::new();
    while at < rest.len() {
        let start = at;
        let mut quoted = false;
        for c in rest[start..].chars() {
            if c == '"' {
                quoted = !quoted;
            } else if c.is_whitespace() && !quoted {
                break;
            }
            at += c.len_utf8();
        }
        if quoted {
            return None;
        }
        let word = &rest[start..at];
        if word.starts_with('"') {
            quoted_words.push((start, at));
        } else if unquoted_game.is_none() && !is_assignment(word) {
            unquoted_game = Some((start, at));
        }
        at += rest[at..].len() - rest[at..].trim_start().len();
    }
    let start_dir = unquote(start_dir);
    let start_key = path_key(Path::new(start_dir));
    let (start, end) = quoted_words
        .iter()
        .find(|&&(start, end)| {
            !start_dir.is_empty()
                && Path::new(unquote(&rest[start..end]))
                    .parent()
                    .is_some_and(|dir| path_key(dir) == start_key)
        })
        .or(quoted_words.first())
        .copied()
        .or(unquoted_game)?;
    let game = &rest[start..end];
    let before = rest[..start].trim();
    let after = rest[end..].trim();
    let rest = [before, COMMAND, after]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Some((game, format!("\"{program}\" {RUN} {sync_id} -- {rest}")))
}

/// Returns the game exe of `shortcut`, quoted as stored: the exe in the options when the
/// shortcut stores the save sync wrapper as `exe` (see [`game_command`]), else `exe`.
pub fn game_exe<'a>(shortcut: &Shortcut<'a>) -> &'a str {
    game_command(shortcut.exe, shortcut.launch_options, shortcut.start_dir)
        .map_or(shortcut.exe, |(game, _)| game)
}

/// Returns `command` with `game` in place of the first word that is `%command%` or names
/// `program`. Steam on Windows puts the shortcut's quoted `exe`, the wrapper, in place of
/// `%command%`. Without such a word, puts `game` after the leading `NAME=value` words.
pub fn insert_game(command: &[String], game: &str, program: &str) -> Vec<String> {
    let program = path_key(Path::new(program));
    let mut command = command.to_vec();
    match command
        .iter()
        .position(|word| word == COMMAND || path_key(Path::new(word)) == program)
    {
        Some(at) => command[at] = game.to_owned(),
        None => {
            let at = command.iter().take_while(|w| is_assignment(w)).count();
            command.insert(at, game.to_owned());
        }
    }
    command
}

/// Returns the arguments Steam passes to the executable: the text after `%command%`, or
/// all of `options` when it has no `%command%`. Words are joined by single spaces.
pub fn game_args(options: &str) -> String {
    let args = match options.find(COMMAND) {
        Some(at) => &options[at + COMMAND.len()..],
        None => options,
    };
    args.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns `options` without the save sync wrapper and its leading `%command%`.
pub fn remove_sync(options: &str) -> String {
    match sync_wrapper(options) {
        Some((_, rest)) => match rest.trim_start().strip_prefix(COMMAND) {
            Some(args) if args.is_empty() || args.starts_with(char::is_whitespace) => {
                args.trim_start().to_owned()
            }
            _ => rest.to_owned(),
        },
        None => options.to_owned(),
    }
}

/// Returns `options` with the save sync wrapper for `sync_id` at the start, replacing any
/// wrapper there. Adds `%command%` when the options have none, so the game command
/// follows the wrapper.
pub fn add_sync(options: &str, program: &str, sync_id: &str) -> String {
    let rest = remove_sync(options);
    let rest = rest.trim();
    let rest = if rest.contains(COMMAND) {
        rest.to_owned()
    } else if rest.is_empty() {
        COMMAND.to_owned()
    } else {
        format!("{COMMAND} {rest}")
    };
    format!("\"{program}\" {RUN} {sync_id} -- {rest}")
}

/// Splits a command line into its leading `NAME=value` words and the command after
/// them, as a shell does.
pub fn split_env(args: &[String]) -> (Vec<(String, String)>, &[String]) {
    let count = args.iter().take_while(|a| is_assignment(a)).count();
    let env = args[..count]
        .iter()
        .filter_map(|a| a.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    (env, &args[count..])
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presets() -> Vec<Preset> {
        vec![
            Preset::new("gamemode", "gamemoderun"),
            Preset::new("MangoHud", "mangohud"),
            Preset::new("Wayland", "PROTON_ENABLE_WAYLAND=1"),
            Preset::new("Gamescope", "gamescope -W 1920 -H 1080 -f --"),
        ]
    }

    fn round_trip(options: &str) -> String {
        let presets = presets();
        let split = split(options, &presets);
        join(&split.presets, &split.text, &presets)
    }

    #[test]
    fn argument_presets_follow_the_game() {
        let presets = vec![
            Preset::new("gamemode", "gamemoderun"),
            Preset::new("Resolution", "-w 3440 -h 1440"),
            Preset::new("Ray tracing", "/WineDetectionEnabled:False"),
            Preset::new("Wayland", "PROTON_ENABLE_WAYLAND=1"),
        ];
        let options = join(&[0, 1, 2, 3], "-skipintro", &presets);
        assert_eq!(
            options,
            "PROTON_ENABLE_WAYLAND=1 gamemoderun %command% -w 3440 -h 1440 /WineDetectionEnabled:False -skipintro"
        );
        let split = split(&options, &presets);
        assert_eq!(split.presets, [3, 0, 1, 2]);
        assert_eq!(split.text, "-skipintro");
        assert_eq!(join(&split.presets, &split.text, &presets), options);
        assert_eq!(
            set_preset(&options, &presets, 1, false),
            "PROTON_ENABLE_WAYLAND=1 gamemoderun %command% /WineDetectionEnabled:False -skipintro"
        );
        assert_eq!(set_preset("", &presets, 1, true), "-w 3440 -h 1440");
        assert_eq!(
            set_preset("%command% -w 3440 -h 1440", &presets, 1, false),
            ""
        );
        assert_eq!(
            set_preset("-w 3440 -h 1440 -skipintro", &presets, 1, false),
            "-skipintro"
        );
    }

    #[test]
    fn wrapper_text_keeps_flags_that_match_argument_presets() {
        let presets = vec![
            Preset::new("gamemode", "gamemoderun"),
            Preset::new("Resolution", "-w 3440 -h 1440"),
            Preset::new("Fullscreen", "-f"),
        ];
        let options = "gamescope -w 3440 -h 1440 -f -- %command% -skipintro";
        let parts = split(options, &presets);
        assert!(parts.presets.is_empty());
        assert_eq!(parts.text, options);
        assert_eq!(repair_preset_placement(options, &presets), None);
        assert_eq!(
            set_preset(options, &presets, 0, true),
            "gamescope -w 3440 -h 1440 -f -- gamemoderun %command% -skipintro"
        );
        assert_eq!(
            set_preset(options, &presets, 2, true),
            "gamescope -w 3440 -h 1440 -f -- %command% -f -skipintro"
        );
    }

    #[test]
    fn toggles_keep_the_order_of_game_arguments() {
        let presets = vec![
            Preset::new("gamemode", "gamemoderun"),
            Preset::new("Resolution", "-w 3440 -h 1440"),
            Preset::new("Fullscreen", "-f"),
        ];
        let options = "+connect host -f -skipintro";
        assert_eq!(
            set_preset(options, &presets, 0, true),
            "gamemoderun %command% +connect host -f -skipintro"
        );
        assert_eq!(
            set_preset(options, &presets, 1, true),
            "+connect host -w 3440 -h 1440 -f -skipintro"
        );
        assert_eq!(set_preset("-skipintro", &presets, 2, true), "-f -skipintro");
        assert_eq!(
            set_preset("-x -w 3440 -h 1440 -y", &presets, 2, true),
            "-x -w 3440 -h 1440 -f -y"
        );
        assert_eq!(
            set_preset(options, &presets, 2, false),
            "+connect host -skipintro"
        );
        assert_eq!(set_preset(options, &presets, 2, true), options);
        let wrapped = "gamemoderun %command% +connect host -f";
        assert_eq!(set_preset(wrapped, &presets, 0, false), "+connect host -f");
        assert_eq!(
            repair_preset_placement("%command% +connect host -f", &presets),
            Some("+connect host -f".into())
        );
    }

    #[test]
    fn argument_only_options_stay_bare() {
        let presets = vec![
            Preset::new("Ray tracing", "/WineDetectionEnabled:False"),
            Preset::new("gamemode", "gamemoderun"),
        ];
        let flag = "/WineDetectionEnabled:False";
        assert_eq!(join(&[], flag, &presets), flag);
        assert_eq!(set_preset("", &presets, 0, true), flag);
        let wrapped = set_preset(flag, &presets, 1, true);
        assert_eq!(wrapped, "gamemoderun %command% /WineDetectionEnabled:False");
        assert_eq!(set_preset(&wrapped, &presets, 1, false), flag);
        assert_eq!(
            repair_preset_placement("%command% /WineDetectionEnabled:False", &presets),
            Some(flag.into())
        );
        assert_eq!(
            repair_preset_placement("/WineDetectionEnabled:False %command%", &presets),
            Some(flag.into())
        );
        let synced = add_sync(flag, "/apps/steamshelve", "game");
        assert_eq!(
            synced,
            "\"/apps/steamshelve\" run game -- %command% /WineDetectionEnabled:False"
        );
        assert_eq!(game_args(&synced), flag);
        assert_eq!(remove_sync(&synced), flag);
        assert_eq!(
            remove_sync(&format!("%command% {flag}")),
            format!("%command% {flag}")
        );
        assert_eq!(
            join(
                &split(&remove_sync(&synced), &presets).presets,
                "",
                &presets
            ),
            flag
        );
        assert_eq!(
            stored_command("\"/games/game.exe\"", flag),
            ("\"/games/game.exe\"".into(), flag.into())
        );
    }

    #[test]
    fn windows_sync_keeps_game_arguments_after_the_game() {
        let flag = "/WineDetectionEnabled:False";
        let game = r#""F:\Games\Game.exe""#;
        let program = r"C:\Tools\steamshelve.exe";
        let options = add_sync(flag, program, "game");
        let (exe, stored) = wrapper_as_exe(game, &options).unwrap();
        assert_eq!(exe, format!("\"{program}\""));
        assert_eq!(
            stored,
            format!("run game --game {game} -- %command% {flag}")
        );
        assert_eq!(game_command(&exe, &stored, "").unwrap(), (game, options));
        assert_eq!(
            insert_game(&[program.into(), flag.into()], unquote(game), program),
            vec![unquote(game).to_owned(), flag.to_owned()]
        );
    }

    #[test]
    fn removing_environment_presets_leaves_bare_arguments() {
        let presets = vec![
            Preset::new("Environment", "FOO=1"),
            Preset::new("Argument", "-x"),
        ];
        let options = join(&[0, 1], "", &presets);
        assert_eq!(options, "FOO=1 %command% -x");
        assert_eq!(set_preset(&options, &presets, 0, false), "-x");
        assert_eq!(
            join(&[1], "custom-wrapper %command% --other", &presets),
            "custom-wrapper %command% -x --other"
        );
    }

    #[test]
    fn default_presets_require_linux() {
        assert_eq!(default_presets().is_empty(), !cfg!(target_os = "linux"));
        assert!(
            Preset::new("Arguments", "-w 3440")
                .unavailable_reason()
                .is_none()
        );
        if !cfg!(target_os = "linux") {
            assert!(
                Preset::new("gamemode", "gamemoderun")
                    .unavailable_reason()
                    .is_some()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn wrapper_programs_require_execute_permission() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gamemoderun");
        assert!(!executable(&path));
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!executable(&path));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(executable(&path));
        assert!(!executable(dir.path()));
    }

    #[test]
    fn preset_edits_keep_quoted_arguments() {
        let presets = vec![
            Preset::new("gamemode", "gamemoderun"),
            Preset::new("Resolution", "-w 3440"),
        ];
        let options = r#"gamemoderun %command% --title "a  -w 3440  b" -w 3440 --path "C:\My  Games\game.exe""#;
        assert_eq!(
            set_preset(options, &presets, 1, false),
            r#"gamemoderun %command% --title "a  -w 3440  b" --path "C:\My  Games\game.exe""#
        );
        let env = Preset::new("Environment", r#"FOO="two words" BAR=1"#);
        assert_eq!(env.kind, PresetKind::Environment);
        assert!(env.validate().is_ok());
    }

    #[test]
    fn argument_presets_in_old_positions_move_on_edit() {
        let presets = vec![
            Preset::new("Resolution", "-w 3440 -h 1440"),
            Preset::new("gamemode", "gamemoderun"),
        ];
        let old = "gamemoderun -w 3440 -h 1440 %command% -skipintro";
        let fixed = repair_preset_placement(old, &presets).unwrap();
        assert_eq!(fixed, "gamemoderun %command% -w 3440 -h 1440 -skipintro");
        assert_eq!(repair_preset_placement(&fixed, &presets), None);
        assert_eq!(repair_preset_placement("-w 3440 -h 1440", &presets), None);
        let parts = split(old, &presets);
        assert_eq!(parts.presets, [1, 0]);
        assert_eq!(
            join(&parts.presets, &parts.text, &presets),
            "gamemoderun %command% -w 3440 -h 1440 -skipintro"
        );
        assert_eq!(
            set_preset(old, &presets, 0, false),
            "gamemoderun %command% -skipintro"
        );
    }

    #[test]
    fn preset_types_validate_text() {
        assert_eq!(
            Preset::new("Resolution", "-w 3440").kind,
            PresetKind::Arguments
        );
        assert_eq!(
            Preset::new("Ray tracing", "/WineDetectionEnabled:False").kind,
            PresetKind::Arguments
        );
        assert_eq!(
            Preset::new("Wrapper", "/usr/bin/gamemoderun").kind,
            PresetKind::Wrapper
        );
        let mut preset = Preset::new("Resolution", "-w 3440");
        preset.kind = PresetKind::Wrapper;
        assert!(preset.validate().is_err());
        preset.kind = PresetKind::Environment;
        assert!(preset.validate().is_err());
        preset.kind = PresetKind::Arguments;
        assert!(preset.validate().is_ok());
        preset.text = "%command% -w 3440".into();
        assert!(preset.validate().is_err());
    }

    #[test]
    fn game_args_skip_wrappers_before_command() {
        assert_eq!(game_args(" -a  -b "), "-a -b");
        assert_eq!(game_args("FOO=1 gamemoderun %command% -a"), "-a");
        assert_eq!(game_args("mangohud %command%"), "");
        assert_eq!(game_args(""), "");
    }

    #[test]
    fn options_without_presets_stay_as_they_are() {
        for options in [
            "",
            "-skipintro",
            "--no-gui --no-sandbox \"heroic://launch/legendary/Sugar\"",
            "WINEDLLOVERRIDES=\"winmm=n,b\" %command%",
            "  DXVK_HUD=fps   %command%  -x ",
            "mangohud",
        ] {
            let split = split(options, &presets());
            assert!(split.presets.is_empty(), "{options}");
            assert_eq!(split.text, options);
            assert_eq!(round_trip(options), options);
        }
    }

    #[test]
    fn written_options_round_trip() {
        for options in [
            "gamemoderun %command%",
            "gamemoderun mangohud %command% -skipintro",
            "mangohud gamemoderun %command%",
            "PROTON_ENABLE_WAYLAND=1 gamemoderun %command%",
            "DXVK_HUD=fps gamemoderun %command% -x",
            "gamescope -W 1920 -H 1080 -f -- %command%",
        ] {
            assert_eq!(round_trip(options), options);
        }
    }

    #[test]
    fn split_hides_a_bare_command() {
        let split = split("gamemoderun mangohud %command% -skipintro", &presets());
        assert_eq!(split.presets, [0, 1]);
        assert_eq!(split.text, "-skipintro");

        let split = super::split("DXVK_HUD=fps gamemoderun %command% -x", &presets());
        assert_eq!(split.presets, [0]);
        assert_eq!(split.text, "DXVK_HUD=fps %command% -x");
    }

    #[test]
    fn presets_after_command_are_text() {
        let split = split("%command% gamemoderun", &presets());
        assert!(split.presets.is_empty());
    }

    #[test]
    fn turning_on_places_env_first_and_wrappers_before_command() {
        let presets = presets();
        assert_eq!(set_preset("", &presets, 0, true), "gamemoderun %command%");
        assert_eq!(
            set_preset("-skipintro", &presets, 0, true),
            "gamemoderun %command% -skipintro"
        );
        assert_eq!(
            set_preset("DXVK_HUD=fps %command% -x", &presets, 1, true),
            "DXVK_HUD=fps mangohud %command% -x"
        );
        assert_eq!(
            set_preset("gamemoderun %command%", &presets, 2, true),
            "PROTON_ENABLE_WAYLAND=1 gamemoderun %command%"
        );
        assert_eq!(
            set_preset("mangohud %command%", &presets, 0, true),
            "gamemoderun mangohud %command%"
        );
    }

    #[test]
    fn turning_off_removes_only_that_preset() {
        let presets = presets();
        assert_eq!(
            set_preset("gamemoderun mangohud %command% -x", &presets, 0, false),
            "mangohud %command% -x"
        );
        assert_eq!(
            set_preset("gamemoderun %command% -skipintro", &presets, 0, false),
            "-skipintro"
        );
        assert_eq!(set_preset("gamemoderun %command%", &presets, 0, false), "");
        assert_eq!(
            set_preset("DXVK_HUD=fps gamemoderun %command%", &presets, 0, false),
            "DXVK_HUD=fps %command%"
        );
    }

    #[test]
    fn env_presets_are_recognised() {
        assert!(Preset::new("w", "PROTON_ENABLE_WAYLAND=1").is_env());
        assert!(Preset::new("w", "A=1 B_2=x").is_env());
        assert!(!Preset::new("g", "gamemoderun").is_env());
        assert!(!Preset::new("g", "1A=2").is_env());
        assert!(!Preset::new("g", "").is_env());
    }

    #[test]
    fn private_fixture_options_round_trip() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures-private/shortcuts.vdf");
        let Ok(bytes) = std::fs::read(path) else {
            eprintln!("skipped: fixtures-private/shortcuts.vdf not present");
            return;
        };
        let file = crate::shortcuts::ShortcutsFile::parse(&bytes).unwrap();
        for shortcut in file.shortcuts() {
            assert_eq!(round_trip(shortcut.launch_options), shortcut.launch_options);
        }
    }

    #[test]
    fn sync_wrapper_is_added_found_and_removed() {
        let program = "/home/me/Apps/SteamShelve-0.4.0-x86_64.AppImage";
        for (options, with) in [
            ("", format!("\"{program}\" run cuphead -- %command%")),
            (
                "gamemoderun %command% -x",
                format!("\"{program}\" run cuphead -- gamemoderun %command% -x"),
            ),
            (
                "-skipintro",
                format!("\"{program}\" run cuphead -- %command% -skipintro"),
            ),
        ] {
            let added = add_sync(options, program, "cuphead");
            assert_eq!(added, with);
            let (wrapper, _) = sync_wrapper(&added).unwrap();
            assert_eq!(wrapper.program, program);
            assert_eq!(wrapper.sync_id, "cuphead");
            assert_eq!(add_sync(&added, program, "cuphead"), added);
            let back = remove_sync(&added);
            assert_eq!(back, options);
        }
        let windows = r#""C:\Tools\steamshelve.exe" run hk -- %command%"#;
        assert_eq!(sync_wrapper(windows).unwrap().0.sync_id, "hk");
        assert!(sync_wrapper("\"/usr/bin/other\" run hk -- %command%").is_none());
        assert!(sync_wrapper("gamemoderun %command%").is_none());
        assert_eq!(remove_sync("mangohud %command%"), "mangohud %command%");
    }

    #[test]
    fn wrapper_moves_into_exe_and_back() {
        let program = r"C:\Tools\steamshelve.exe";
        let game = r#""F:\Games\Bloodborne\Bloodborne.exe""#;
        for rest in [
            "%command%",
            "mywrapper %command% -x",
            r#""C:\Program Files\Wrap\wrap.exe" %command%"#,
            "A=\"two words\" gamemoderun %command%",
            "DXVK_HUD=fps %command% -x  -y",
        ] {
            let options = format!("\"{program}\" run bb -- {rest}");
            let (exe, stored_options) = wrapper_as_exe(game, &options).unwrap();
            assert_eq!(exe, format!("\"{program}\""));
            assert_eq!(stored_options, format!("run bb --game {game} -- {rest}"));
            let (back_exe, back) = game_command(&exe, &stored_options, "").unwrap();
            assert_eq!(back_exe, game);
            assert_eq!(back, options);
        }
        let bare = wrapper_as_exe("/g/game", "\"/a/steamshelve\" run g -- -x").unwrap();
        assert_eq!(bare.1, "run g --game \"/g/game\" -- %command% -x");
        assert_eq!(game_command(&bare.0, &bare.1, "").unwrap().0, "\"/g/game\"");
    }

    #[test]
    fn stored_command_uses_the_windows_form_only_on_windows() {
        let game = r#""F:\Games\Game.exe""#;
        let options = r#""C:\Tools\steamshelve.exe" run g -- %command%"#;
        let expected = if cfg!(windows) {
            wrapper_as_exe(game, options).unwrap()
        } else {
            (game.to_owned(), options.to_owned())
        };
        assert_eq!(stored_command(game, options), expected);
    }

    #[test]
    fn run_puts_the_game_in_place_of_the_wrapper() {
        let words =
            |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_owned).collect() };
        let program = "/a/steamshelve";
        assert_eq!(
            insert_game(&words("A=1 wrap /a/steamshelve -x"), "/g/game", program),
            words("A=1 wrap /g/game -x")
        );
        assert_eq!(
            insert_game(&words("wrap %command%"), "/g/game", program),
            words("wrap /g/game")
        );
        assert_eq!(
            insert_game(&words("A=1 -x"), "/g/game", program),
            words("A=1 /g/game -x")
        );
    }

    #[test]
    fn run_is_found_as_the_first_or_second_word() {
        let words =
            |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_owned).collect() };
        let after = words("id --game C:\\g\\game.exe -- C:\\a\\steamshelve.exe");
        let steam_windows = words("run id --game C:\\g\\game.exe -- C:\\a\\steamshelve.exe");
        assert_eq!(run_command(&steam_windows), Some(after.as_slice()));
        let linux = words("/a/steamshelve run id -- %command%");
        assert_eq!(run_command(&linux), Some(&linux[2..]));
        assert_eq!(run_command(&words("/a/steamshelve")), None);
        assert_eq!(run_command(&words("/a/steamshelve file run")), None);
    }

    #[test]
    fn older_form_game_is_the_quoted_word_in_the_start_folder() {
        let exe = "\"C:/Tools/steamshelve.exe\"";
        let options = "run g -- \"C:/Program Files/Wrap/wrap.exe\" \"F:/Games/game.exe\" -x";
        let (game, back) = game_command(exe, options, "\"F:/Games\"").unwrap();
        assert_eq!(game, "\"F:/Games/game.exe\"");
        assert_eq!(
            back,
            "\"C:/Tools/steamshelve.exe\" run g -- \"C:/Program Files/Wrap/wrap.exe\" %command% -x"
        );
        let (game, _) = game_command(exe, options, "F:/Other").unwrap();
        assert_eq!(game, "\"C:/Program Files/Wrap/wrap.exe\"");
    }

    #[test]
    fn older_form_unquoted_game_paths_are_read() {
        let (game, options) = game_command(
            "\"C:\\Tools\\steamshelve.exe\"",
            "run g -- A=1 /g/game -x",
            "",
        )
        .unwrap();
        assert_eq!(game, "/g/game");
        assert!(options.ends_with("run g -- A=1 %command% -x"));
    }

    #[test]
    fn other_shortcuts_are_not_wrapper_exes() {
        let game = r#""F:\Games\game.exe""#;
        assert!(wrapper_as_exe(game, "-x").is_none());
        assert!(wrapper_as_exe(game, "gamemoderun %command%").is_none());
        assert!(game_command(game, "-x", "").is_none());
        assert!(game_command(game, "run bb -- \"C:\\g.exe\"", "").is_none());
        assert!(game_command("\"C:\\Tools\\steamshelve.exe\"", "run bb -- ", "").is_none());
        assert!(game_command("\"C:\\Tools\\steamshelve.exe\"", "run bb -- A=1", "").is_none());
        assert!(
            game_command(
                "\"C:\\Tools\\steamshelve.exe\"",
                "run bb --game x -- %command%",
                ""
            )
            .is_none()
        );
        assert_eq!(
            stored_command(game, "-x"),
            (game.to_owned(), "-x".to_owned())
        );
    }

    #[test]
    fn split_env_takes_leading_assignments() {
        let args: Vec<String> = ["A=1", "B=x=y", "game", "C=2"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let (env, rest) = split_env(&args);
        assert_eq!(env, [("A".into(), "1".into()), ("B".into(), "x=y".into())]);
        assert_eq!(rest, ["game", "C=2"]);
    }
}
