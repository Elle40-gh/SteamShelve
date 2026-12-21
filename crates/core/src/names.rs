//! Builds readable game names from folder names and the product names games store.

use std::fs;
use std::path::Path;

use crate::plan::normalize_name;

/// Product names that belong to an engine or launcher, compared after
/// [`normalize_name`].
const ENGINE_NAMES: &[&str] = &[
    "bootstrappackagedgame",
    "unrealengine",
    "unrealgame",
    "unity",
    "unityplayer",
    "godotengine",
    "microsoftwindowsoperatingsystem",
];

/// Returns the display name for a game whose folder (or chosen ancestor) is
/// `folder_name`. Uses the product name stored with `exe` when it has the same letters
/// and digits as the folder name, which fixes spacing and case (`artofrally` →
/// `art of rally`). Otherwise returns [`split_joined`] of the folder name.
pub fn display_name(folder_name: &str, exe: Option<&Path>) -> String {
    if let Some(product) = exe.and_then(product_name)
        && normalize_name(&product) == normalize_name(folder_name)
    {
        return product;
    }
    split_joined(folder_name)
}

/// Returns the product name stored with `exe`: Unity's `<exe stem>_Data/app.info`, else
/// the `ProductName` of a Windows executable's version info. Engine names are ignored.
pub fn product_name(exe: &Path) -> Option<String> {
    unity_product_name(exe)
        .or_else(|| pe_product_name(exe))
        .map(|name| clean(&name))
        .filter(|name| {
            let key = normalize_name(name);
            !key.is_empty() && name.chars().count() <= 80 && !ENGINE_NAMES.contains(&key.as_str())
        })
}

/// Reads the second line of `<exe stem>_Data/app.info`; Unity writes the company on the
/// first line and the product on the second.
fn unity_product_name(exe: &Path) -> Option<String> {
    let stem = exe.file_stem()?.to_str()?;
    let info = exe.parent()?.join(format!("{stem}_Data")).join("app.info");
    let text = fs::read_to_string(info).ok()?;
    text.lines().nth(1).map(str::to_owned)
}

fn pe_product_name(exe: &Path) -> Option<String> {
    let is_exe = exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return None;
    }
    let map = pelite::FileMap::open(exe).ok()?;
    let pe = pelite::PeFile::from_bytes(&map).ok()?;
    let info = pe.resources().ok()?.version_info().ok()?;
    info.translation()
        .iter()
        .find_map(|&lang| info.value(lang, "ProductName"))
}

/// Removes trademark signs and NUL padding, and collapses whitespace.
fn clean(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '™' | '®' | '©' | '\0'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns `name` with underscores as spaces when it has no spaces
/// (`Into_The_Breach` → `Into The Breach`). Other names are returned unchanged.
pub fn split_joined(name: &str) -> String {
    if name.contains(' ') {
        return name.to_owned();
    }
    name.split('_')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns the SteamGridDB search terms for `name`, in order: the name, then its words
/// split at case changes when that differs (`HyperLightDrifter` →
/// `Hyper Light Drifter`). Display names keep camel case, which is common in game
/// names (`RimWorld`).
pub fn search_variants(name: &str) -> Vec<String> {
    let mut variants = vec![name.to_owned()];
    let split = split_case(name);
    if split != name {
        variants.push(split);
    }
    variants
}

/// Inserts a space before each capital that follows a lowercase letter or starts a word
/// after an acronym, and before a digit that follows a lowercase letter.
fn split_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let lower_to_upper = prev.is_lowercase() && c.is_uppercase();
            let acronym_end =
                prev.is_uppercase() && c.is_uppercase() && next.is_some_and(char::is_lowercase);
            let lower_to_digit = prev.is_lowercase() && c.is_ascii_digit();
            if lower_to_upper || acronym_end || lower_to_digit {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_joined_turns_underscores_into_spaces_only() {
        assert_eq!(split_joined("Into_The_Breach"), "Into The Breach");
        assert_eq!(split_joined("RimWorld"), "RimWorld");
        assert_eq!(split_joined("Half-Life"), "Half-Life");
        assert_eq!(split_joined("Super_Woden - x"), "Super_Woden - x");
    }

    #[test]
    fn search_variants_add_a_case_split_when_it_differs() {
        assert_eq!(
            search_variants("HyperLightDrifter"),
            ["HyperLightDrifter", "Hyper Light Drifter"]
        );
        assert_eq!(search_variants("DOOMEternal")[1], "DOOM Eternal");
        assert_eq!(search_variants("Doom3")[1], "Doom 3");
        assert_eq!(search_variants("XCOM"), ["XCOM"]);
        assert_eq!(search_variants("Hollow Knight"), ["Hollow Knight"]);
    }

    #[test]
    fn unity_product_name_fixes_spacing_of_a_joined_folder_name() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("artofrally");
        fs::create_dir_all(game.join("artofrally_Data")).unwrap();
        fs::write(game.join("artofrally.exe"), b"").unwrap();
        fs::write(
            game.join("artofrally_Data/app.info"),
            "Funselektor Labs\nart of rally™",
        )
        .unwrap();
        let exe = game.join("artofrally.exe");
        assert_eq!(product_name(&exe).as_deref(), Some("art of rally"));
        assert_eq!(display_name("artofrally", Some(&exe)), "art of rally");
    }

    #[test]
    fn product_name_with_different_letters_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("Bloodborne");
        fs::create_dir_all(game.join("emu_Data")).unwrap();
        fs::write(game.join("emu_Data/app.info"), "Someone\nshadPS4").unwrap();
        let exe = game.join("emu.exe");
        assert_eq!(display_name("Bloodborne", Some(&exe)), "Bloodborne");
    }

    #[test]
    fn engine_product_names_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("g_Data")).unwrap();
        fs::write(dir.path().join("g_Data/app.info"), "Co\nUnity Player").unwrap();
        assert_eq!(product_name(&dir.path().join("g.exe")), None);
    }

    #[test]
    fn non_pe_files_have_no_product_name() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        fs::write(&exe, b"not a PE file").unwrap();
        assert_eq!(product_name(&exe), None);
    }
}
